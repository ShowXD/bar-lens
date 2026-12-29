//! Finds the YouTube video in the user's browser and keeps the one in BarLens in step with it.
//! What `tabs` says about privacy applies here, too.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::UI::Accessibility::IUIAutomation;
use windows::core::{Error, Result};

use crate::media::{MediaControl, MediaSession, MediaState};
use crate::tabs::{self, Tab, TabId};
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
    Ok(tabs::active(automation)?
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
        let tab = tabs::all(automation)?
            .into_iter()
            .find(|tab| tab.id().is_ok_and(|known| known == *id))
            .ok_or_else(|| Error::new(E_FAIL, "找不到這個分頁。請再選一次。"))?;
        if !tab.is_active() {
            tab.activate()?;
            // The address bar follows in a moment.
            std::thread::sleep(ADDRESS_DELAY);
        }
        let name = tab.name()?;
        let (Some(title), Some(video)) = (youtube::video_title(&name), tab.video(automation))
        else {
            return Err(Error::new(E_FAIL, "這個分頁沒有開啟 YouTube 影片。"));
        };
        let position = position_in(media, Some(&name))?;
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
        let mut same = tabs::all(automation)?.into_iter().filter(|tab| {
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
