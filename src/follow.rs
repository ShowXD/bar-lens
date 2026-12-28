//! Finds the YouTube video in the user's browser and keeps the one in BarLens in step with it.
//! Addresses and titles are private: use them only here and never log them.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationSelectionItemPattern,
    IUIAutomationValuePattern, PropertyConditionFlags_MatchSubstring, TreeScope_Descendants,
    UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_SelectionItemPatternId,
    UIA_TabItemControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowTextW, IsWindowVisible,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, BSTR, Error, Result};

use crate::media::{MediaControl, MediaSession, MediaState};
use crate::taskbar::ComApartment;
use crate::youtube;

/// Smaller differences are not worth the interruption of a jump.
const ALLOWED_DRIFT_SECONDS: f64 = 2.0;
/// An advertisement has another length than the video, so its position means nothing.
const SAME_LENGTH_SECONDS: f64 = 2.0;
const SEEK_INTERVAL: Duration = Duration::from_secs(3);
const TAB_SEARCH_INTERVAL: Duration = Duration::from_secs(1);
/// A tab has no title for a moment while it loads another page.
const CLOSED_AFTER: Duration = Duration::from_secs(3);
/// After BarLens' own page went to another video, for example at the end of a live stream.
const GO_BACK_AFTER: Duration = Duration::from_secs(10);
const ADDRESS_DELAY: Duration = Duration::from_millis(500);

struct ActiveTab {
    title: String,
    address: String,
}

/// The windows of the user's browsers with their titles.
fn browser_windows() -> Result<Vec<(HWND, String)>> {
    unsafe extern "system" fn visit(window: HWND, windows: LPARAM) -> BOOL {
        // SAFETY: `windows` points to the vector below, which outlives EnumWindows.
        let windows = unsafe { &mut *(windows.0 as *mut Vec<(HWND, String)>) };
        let mut class = [0u16; 64];
        let mut title = [0u16; 512];
        // SAFETY: Both output buffers are valid. For other processes GetWindowTextW reads a stored
        // copy and does not wait for them.
        let (class_length, title_length, style, is_visible) = unsafe {
            (
                GetClassNameW(window, &mut class),
                GetWindowTextW(window, &mut title),
                GetWindowLongPtrW(window, GWL_EXSTYLE) as u32,
                IsWindowVisible(window).as_bool(),
            )
        };
        let class = String::from_utf16_lossy(&class[..class_length.max(0) as usize]);
        // BarLens turns its own browser window into a tool window.
        if is_visible && class == "Chrome_WidgetWin_1" && style & WS_EX_TOOLWINDOW.0 == 0 {
            let title = String::from_utf16_lossy(&title[..title_length.max(0) as usize]);
            windows.push((window, title));
        }
        true.into()
    }
    let mut windows: Vec<(HWND, String)> = Vec::new();
    // SAFETY: The callback only uses `windows` during this call.
    unsafe { EnumWindows(Some(visit), LPARAM(&raw mut windows as isize)) }?;
    Ok(windows)
}

/// The text in the address bar. Windows of other programs have none, which is an error here.
fn address(automation: &IUIAutomation, window: HWND) -> Result<String> {
    // SAFETY: `automation` belongs to this thread. A stale window makes the call fail.
    unsafe {
        let is_address_bar = automation.CreatePropertyConditionEx(
            UIA_ClassNamePropertyId,
            &VARIANT::from(BSTR::from("OmniboxView")),
            PropertyConditionFlags_MatchSubstring,
        )?;
        let address = automation
            .ElementFromHandle(window)?
            .FindFirst(TreeScope_Descendants, &is_address_bar)?
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
            .CurrentValue()?;
        Ok(String::from_utf16_lossy(&address))
    }
}

/// The active tab of every browser window. Other tabs do not show their address anywhere.
fn active_tabs(automation: &IUIAutomation) -> Result<Vec<ActiveTab>> {
    let mut tabs = Vec::new();
    for (window, title) in browser_windows()? {
        if let Ok(address) = address(automation, window) {
            tabs.push(ActiveTab { title, address });
        }
    }
    Ok(tabs)
}

/// The class names of the tabs in Chrome, Edge and Brave. Pages contain other tabs.
const TAB_CLASSES: [&str; 3] = ["Tab", "EdgeTab", "BraveTab"];

/// Identifies a tab as long as it stays in its window.
pub type TabId = Vec<i32>;

struct Tab {
    window: HWND,
    element: IUIAutomationElement,
}

impl Tab {
    /// Also contains what the browser says about the tab, such as its memory usage.
    fn name(&self) -> Result<String> {
        // SAFETY: The element belongs to this thread. It reports an error once the tab is gone.
        unsafe { self.element.CurrentName() }.map(|name| String::from_utf16_lossy(&name))
    }

    fn id(&self) -> Result<TabId> {
        // SAFETY: Windows returns an array of 32-bit integers with one dimension, which is locked
        // while it is read and destroyed once.
        unsafe {
            let array = self.element.GetRuntimeId()?;
            let mut numbers = std::ptr::null_mut();
            let id = SafeArrayGetUBound(array, 1).and_then(|last| {
                SafeArrayAccessData(array, &mut numbers)?;
                let id = std::slice::from_raw_parts(numbers.cast::<i32>(), last as usize + 1);
                let id = id.to_vec();
                SafeArrayUnaccessData(array)?;
                Ok(id)
            });
            SafeArrayDestroy(array)?;
            id
        }
    }

    fn selection(&self) -> Result<IUIAutomationSelectionItemPattern> {
        // SAFETY: As above.
        unsafe { self.element.GetCurrentPatternAs(UIA_SelectionItemPatternId) }
    }

    fn is_active(&self) -> bool {
        // SAFETY: As above.
        self.selection()
            .and_then(|selection| unsafe { selection.CurrentIsSelected() })
            .is_ok_and(|is_selected| is_selected.as_bool())
    }

    /// The video in the tab. `None` while the tab is in the background.
    fn video(&self, automation: &IUIAutomation) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        let address = address(automation, self.window).ok()?;
        youtube::video_id(&address).map(Into::into)
    }
}

fn tabs(automation: &IUIAutomation) -> Result<Vec<Tab>> {
    // SAFETY: `automation` belongs to this thread.
    let is_tab = unsafe {
        automation.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TabItemControlTypeId.0),
        )
    }?;
    let mut tabs = Vec::new();
    for (window, _) in browser_windows()? {
        // SAFETY: As above. A window that closes meanwhile makes the calls fail.
        let found = unsafe {
            automation
                .ElementFromHandle(window)
                .and_then(|root| root.FindAll(TreeScope_Descendants, &is_tab))
        };
        let Ok(found) = found else { continue };
        // SAFETY: As above.
        unsafe {
            for index in 0..found.Length()? {
                let element = found.GetElement(index)?;
                let class = element.CurrentClassName().unwrap_or_default();
                let class = String::from_utf16_lossy(&class);
                if TAB_CLASSES.contains(&&*class) {
                    tabs.push(Tab { window, element });
                }
            }
        }
    }
    Ok(tabs)
}

/// The YouTube tabs of the user's browsers with the titles of their videos. Blocks, so the UI
/// thread must not call it.
pub fn youtube_tabs() -> Result<Vec<(TabId, String)>> {
    let _apartment = ComApartment::enter()?;
    // SAFETY: COM is initialized; the interfaces are dropped before `_apartment`.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }?;
    let found = tabs(&automation)?.into_iter().filter_map(|tab| {
        let title = youtube::video_title(&tab.name().ok()?)?.to_owned();
        Some((tab.id().ok()?, title))
    });
    Ok(found.collect())
}

/// Window titles have repeated spaces collapsed as HTML requires, but media titles do not.
fn collapse_whitespace(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The video whose title is `title`, if its tab is the active one of its window.
fn find_video(automation: &IUIAutomation, title: &str) -> Result<Option<String>> {
    let title = collapse_whitespace(title);
    if title.is_empty() {
        return Ok(None);
    }
    Ok(active_tabs(automation)?
        .iter()
        .filter(|tab| collapse_whitespace(&tab.title).contains(&title))
        .find_map(|tab| youtube::video_id(&tab.address).map(Into::into)))
}

/// What the user's browser was playing when BarLens looked.
pub struct Original {
    pub video: String,
    pub position: f64,
}

pub fn find_original(automation: &IUIAutomation, media: &MediaControl) -> Result<Original> {
    let session = media
        .user_session()?
        .ok_or_else(|| Error::new(E_FAIL, "瀏覽器沒有正在播放的影片。"))?;
    let title = session.title()?;
    let video = find_video(automation, &title)?.ok_or_else(|| {
        Error::new(
            E_FAIL,
            "找不到播放中的 YouTube 分頁。請先切換到影片所在的分頁。",
        )
    })?;
    Ok(Original {
        video,
        position: session.state()?.position,
    })
}

/// Continues the user's video in BarLens and pauses it in the browser.
#[derive(Default)]
pub struct Takeover {
    paused: Option<MediaState>,
}

impl Takeover {
    /// Returns whether everything is done.
    pub fn step(&mut self, media: &MediaControl) -> Result<bool> {
        let Some(own) = media.own_session()? else {
            return Ok(false);
        };
        let original = match self.paused {
            Some(state) => state,
            None => {
                let Some(session) = media.user_session()? else {
                    return Ok(true);
                };
                let state = session.state()?;
                if state.is_playing {
                    session.set_playing(false)?;
                }
                *self.paused.insert(state)
            }
        };
        // An advertisement may come first. The position is set once the video itself plays.
        if !is_same_length(&own.state()?, &original) {
            return Ok(false);
        }
        if !original.is_live() {
            own.seek(original.position)?;
        }
        Ok(true)
    }
}

pub enum Change {
    None,
    /// The user opened another video.
    Video {
        video: String,
        position: f64,
    },
    /// The user closed the video. `position` is `None` if it was paused.
    Closed {
        position: Option<f64>,
    },
}

/// What the followed tab shows.
enum Shown {
    /// The tab is closed or left YouTube.
    Nothing,
    /// The user is probably choosing the next video.
    OtherPage,
    /// The title of the video.
    Video(String),
}

impl Shown {
    fn of(name: Option<&str>) -> Self {
        match name {
            Some(name) => match youtube::video_title(name) {
                Some(title) => Self::Video(title.into()),
                None if name.contains("YouTube") => Self::OtherPage,
                None => Self::Nothing,
            },
            None => Self::Nothing,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Stay,
    /// The tab has another title.
    Renamed(String),
    /// BarLens went to another video, but the tab did not.
    GoBack,
    Gone,
}

/// Compares the titles of the followed tab and of BarLens' own window. Only changes count, because
/// YouTube may translate the title for one of them.
struct Watch {
    title: String,
    own_title: Option<String>,
    own_moved_since: Option<Instant>,
    /// Going back only once avoids an endless loop when YouTube moves on every time.
    has_gone_back: bool,
    missing_since: Option<Instant>,
}

impl Watch {
    fn new(title: String) -> Self {
        Self {
            title,
            own_title: None,
            own_moved_since: None,
            has_gone_back: false,
            missing_since: None,
        }
    }

    fn step(&mut self, shown: Shown, own_title: Option<&str>, now: Instant) -> Step {
        if !matches!(shown, Shown::Nothing) {
            self.missing_since = None;
        }
        match shown {
            Shown::Nothing => {
                let since = *self.missing_since.get_or_insert(now);
                if now - since < CLOSED_AFTER {
                    return Step::Stay;
                }
                return Step::Gone;
            }
            Shown::OtherPage => return Step::Stay,
            Shown::Video(title) if title != self.title => return Step::Renamed(title),
            Shown::Video(_) => {}
        }
        let Some(own_title) = own_title else {
            return Step::Stay;
        };
        if self.own_title.get_or_insert_with(|| own_title.into()) == own_title {
            self.own_moved_since = None;
            return Step::Stay;
        }
        // The tab may follow in a moment.
        let since = *self.own_moved_since.get_or_insert(now);
        if self.has_gone_back || now - since < GO_BACK_AFTER {
            return Step::Stay;
        }
        self.has_gone_back = true;
        self.own_title = None;
        self.own_moved_since = None;
        Step::GoBack
    }
}

/// Repeats in BarLens what the user does in one tab of the browser.
pub struct Follower {
    tab: Tab,
    watch: Watch,
    /// `None` when the tab changed the video in the background, where its address is unknown.
    video: Option<String>,
    /// A new title with the address of the previous video, which may only be late.
    unconfirmed: Option<String>,
    last_seek: Option<Instant>,
    last_search: Option<Instant>,
}

impl Follower {
    /// Also returns the video and its position. Brings the tab to the front, because only there
    /// its address is known.
    pub fn new(
        automation: &IUIAutomation,
        media: &MediaControl,
        id: &TabId,
    ) -> Result<(Self, String, f64)> {
        let tab = tabs(automation)?
            .into_iter()
            .find(|tab| tab.id().is_ok_and(|known| known == *id))
            .ok_or_else(|| Error::new(E_FAIL, "找不到這個分頁。請再選一次。"))?;
        if !tab.is_active() {
            // SAFETY: The element belongs to this thread.
            unsafe { tab.selection()?.Select() }?;
            // The address bar follows in a moment.
            std::thread::sleep(ADDRESS_DELAY);
        }
        let name = tab.name()?;
        let (Some(title), Some(video)) = (youtube::video_title(&name), tab.video(automation))
        else {
            return Err(Error::new(E_FAIL, "這個分頁沒有開啟 YouTube 影片。"));
        };
        let position = match session_of(media, &name)? {
            Some(session) => session.state()?.position,
            None => 0.0,
        };
        let follower = Self {
            watch: Watch::new(title.into()),
            tab,
            video: Some(video.clone()),
            unconfirmed: None,
            last_seek: None,
            last_search: None,
        };
        Ok((follower, video, position))
    }

    /// `own_title` is that of the window in which BarLens plays the video.
    pub fn step(
        &mut self,
        automation: &IUIAutomation,
        media: &MediaControl,
        own_title: &str,
    ) -> Result<Change> {
        let mut name = self.tab.name().ok();
        if name.is_none()
            && is_due(&mut self.last_search, TAB_SEARCH_INTERVAL)
            && let Some(tab) = self.find_moved_tab(automation)?
        {
            self.tab = tab;
            name = self.tab.name().ok();
        }
        let own_title = youtube::video_title(own_title);
        let shown = Shown::of(name.as_deref());
        match self.watch.step(shown, own_title, Instant::now()) {
            Step::Stay => {}
            Step::Renamed(title) => return self.follow_title(automation, media, title, own_title),
            Step::GoBack => {
                if let Some(video) = self.video.clone() {
                    let position = position_in(media, name.as_deref())?;
                    return Ok(Change::Video { video, position });
                }
            }
            Step::Gone => {
                let own = media.own_session()?.map(|own| own.state()).transpose()?;
                return Ok(Change::Closed {
                    position: own.filter(|own| own.is_playing).map(|own| own.position),
                });
            }
        }
        if self.video.is_none() && is_due(&mut self.last_search, TAB_SEARCH_INTERVAL) {
            self.video = self.tab.video(automation);
        }
        // The browser has only one session, which can belong to another tab.
        if let Some(name) = name
            && let Some(session) = session_of(media, &name)?
            && let Some(own) = media.own_session()?
        {
            self.synchronize(&session, &own)?;
        }
        Ok(Change::None)
    }

    /// `None` when it is unknown.
    pub fn video(&self) -> Option<&str> {
        self.video.as_deref()
    }

    /// The tab gets another identifier when the user moves it to another window.
    fn find_moved_tab(&self, automation: &IUIAutomation) -> Result<Option<Tab>> {
        let mut same = tabs(automation)?.into_iter().filter(|tab| {
            tab.name()
                .is_ok_and(|name| youtube::video_title(&name) == Some(&self.watch.title))
        });
        // With several of them nobody knows which one it is.
        Ok(same.next().filter(|_| same.next().is_none()))
    }

    fn follow_title(
        &mut self,
        automation: &IUIAutomation,
        media: &MediaControl,
        title: String,
        own_title: Option<&str>,
    ) -> Result<Change> {
        if own_title == Some(&title) {
            // YouTube led both to the same video.
            self.watch = Watch::new(title);
            self.video = None;
            return Ok(Change::None);
        }
        if !is_due(&mut self.last_search, TAB_SEARCH_INTERVAL) {
            return Ok(Change::None);
        }
        // In the background the address stays unknown until the user returns to the tab.
        let Some(video) = self.tab.video(automation) else {
            return Ok(Change::None);
        };
        if self.video.as_ref() == Some(&video) {
            if self.unconfirmed.as_ref() == Some(&title) {
                self.watch = Watch::new(title);
            } else {
                self.unconfirmed = Some(title);
            }
            return Ok(Change::None);
        }
        self.watch = Watch::new(title);
        self.video = Some(video.clone());
        let position = position_in(media, self.tab.name().ok().as_deref())?;
        Ok(Change::Video { video, position })
    }

    fn synchronize(&mut self, original: &MediaSession, own: &MediaSession) -> Result<()> {
        let (original, own_state) = (original.state()?, own.state()?);
        if original.is_playing != own_state.is_playing {
            own.set_playing(original.is_playing)?;
        }
        let drift = (original.position - own_state.position).abs();
        if is_same_length(&original, &own_state)
            && drift > ALLOWED_DRIFT_SECONDS
            && is_due(&mut self.last_seek, SEEK_INTERVAL)
        {
            own.seek(original.position)?;
        }
        Ok(())
    }
}

/// What the browser plays, if it is the video in the tab with this name.
fn session_of(media: &MediaControl, tab: &str) -> Result<Option<MediaSession>> {
    let Some(session) = media.user_session()? else {
        return Ok(None);
    };
    let title = collapse_whitespace(&session.title()?);
    let is_same = !title.is_empty() && collapse_whitespace(tab).contains(&title);
    Ok(is_same.then_some(session))
}

/// 0 when the position is unknown.
fn position_in(media: &MediaControl, tab: Option<&str>) -> Result<f64> {
    let session = tab.map(|tab| session_of(media, tab)).transpose()?.flatten();
    session.map_or(Ok(0.0), |session| {
        session.state().map(|state| state.position)
    })
}

fn is_same_length(first: &MediaState, second: &MediaState) -> bool {
    (first.end - second.end).abs() <= SAME_LENGTH_SECONDS
}

/// Returns whether `interval` has passed since `last`, and restarts it in that case.
fn is_due(last: &mut Option<Instant>, interval: Duration) -> bool {
    let is_due = last.is_none_or(|last| last.elapsed() >= interval);
    if is_due {
        *last = Some(Instant::now());
    }
    is_due
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_repeated_spaces_in_titles() {
        assert_eq!(
            collapse_whitespace(" Live  news\u{3000} 24h "),
            "Live news 24h"
        );
    }

    fn video(title: &str) -> Shown {
        Shown::Video(title.into())
    }

    #[test]
    fn reports_a_new_title_of_the_tab() {
        let now = Instant::now();
        let mut watch = Watch::new("a".into());
        assert_eq!(watch.step(video("a"), Some("a"), now), Step::Stay);
        assert_eq!(watch.step(Shown::OtherPage, Some("a"), now), Step::Stay);
        let step = watch.step(video("b"), Some("a"), now);
        assert_eq!(step, Step::Renamed("b".into()));
    }

    #[test]
    fn goes_back_once_when_only_barlens_moved() {
        let start = Instant::now();
        let mut watch = Watch::new("a".into());
        // A translated title is no other video.
        assert_eq!(
            watch.step(video("a"), Some("translated"), start),
            Step::Stay
        );
        assert_eq!(watch.step(video("a"), Some("b"), start), Step::Stay);
        let later = start + GO_BACK_AFTER;
        assert_eq!(watch.step(video("a"), Some("b"), later), Step::GoBack);
        assert_eq!(
            watch.step(video("a"), Some("translated"), later),
            Step::Stay
        );
        assert_eq!(watch.step(video("a"), Some("b"), later), Step::Stay);
        let much_later = later + GO_BACK_AFTER;
        assert_eq!(watch.step(video("a"), Some("b"), much_later), Step::Stay);
    }

    #[test]
    fn notices_a_closed_tab_after_a_while() {
        let start = Instant::now();
        let mut watch = Watch::new("a".into());
        assert_eq!(watch.step(Shown::Nothing, None, start), Step::Stay);
        assert_eq!(watch.step(video("a"), None, start), Step::Stay);
        assert_eq!(watch.step(Shown::Nothing, None, start), Step::Stay);
        let later = start + CLOSED_AFTER;
        assert_eq!(watch.step(Shown::Nothing, None, later), Step::Gone);
    }
}
