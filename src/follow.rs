//! Finds the YouTube video in the user's browser and keeps the one in BarLens in step with it.
//! Addresses and titles are private: use them only here and never log them.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationValuePattern, PropertyConditionFlags_MatchSubstring,
    TreeScope_Descendants, UIA_ClassNamePropertyId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowTextW, IsWindowVisible,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, BSTR, Error, Result};

use crate::media::{MediaControl, MediaSession, MediaState};
use crate::youtube;

/// Smaller differences are not worth the interruption of a jump.
const ALLOWED_DRIFT_SECONDS: f64 = 2.0;
/// An advertisement has another length than the video, so its position means nothing.
const SAME_LENGTH_SECONDS: f64 = 2.0;
const SEEK_INTERVAL: Duration = Duration::from_secs(3);
const TAB_SEARCH_INTERVAL: Duration = Duration::from_secs(1);
/// Changing the video on YouTube ends the media session for a moment.
const CLOSED_AFTER: Duration = Duration::from_secs(3);

struct Tab {
    title: String,
    address: String,
}

/// The active tab of every browser window. Other tabs do not show their address anywhere.
fn active_tabs(automation: &IUIAutomation) -> Result<Vec<Tab>> {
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

    // SAFETY: `automation` belongs to this thread.
    let is_address_bar = unsafe {
        automation.CreatePropertyConditionEx(
            UIA_ClassNamePropertyId,
            &VARIANT::from(BSTR::from("OmniboxView")),
            PropertyConditionFlags_MatchSubstring,
        )
    }?;
    let mut tabs = Vec::new();
    for (window, title) in windows {
        // SAFETY: As above. Windows of other programs have no address bar, which is an error here.
        let address = unsafe {
            automation
                .ElementFromHandle(window)
                .and_then(|root| root.FindFirst(TreeScope_Descendants, &is_address_bar))
                .and_then(|bar| {
                    bar.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                })
                .and_then(|value| value.CurrentValue())
        };
        if let Ok(address) = address {
            let address = String::from_utf16_lossy(&address);
            tabs.push(Tab { title, address });
        }
    }
    Ok(tabs)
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
    title: String,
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
        title,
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

/// Repeats in BarLens what the user does in the browser.
pub struct Follower {
    title: String,
    video: String,
    last_seek: Option<Instant>,
    last_search: Option<Instant>,
    missing_since: Option<Instant>,
}

impl Follower {
    pub fn new(original: &Original) -> Self {
        Self {
            title: original.title.clone(),
            video: original.video.clone(),
            last_seek: None,
            last_search: None,
            missing_since: None,
        }
    }

    pub fn step(&mut self, automation: &IUIAutomation, media: &MediaControl) -> Result<Change> {
        let Some(session) = media.user_session()? else {
            return self.handle_missing_session(automation, media);
        };
        self.missing_since = None;
        let title = session.title()?;
        if title != self.title {
            if !is_due(&mut self.last_search, TAB_SEARCH_INTERVAL) {
                return Ok(Change::None);
            }
            // The address may change a moment after the title, or the tab may be in the background.
            let Some(video) = find_video(automation, &title)? else {
                return Ok(Change::None);
            };
            self.title = title;
            if video != self.video {
                self.video = video.clone();
                let position = session.state()?.position;
                return Ok(Change::Video { video, position });
            }
        }
        if let Some(own) = media.own_session()? {
            self.synchronize(&session, &own)?;
        }
        Ok(Change::None)
    }

    pub fn video(&self) -> &str {
        &self.video
    }

    fn handle_missing_session(
        &mut self,
        automation: &IUIAutomation,
        media: &MediaControl,
    ) -> Result<Change> {
        let since = *self.missing_since.get_or_insert_with(Instant::now);
        if since.elapsed() < CLOSED_AFTER || !is_due(&mut self.last_search, TAB_SEARCH_INTERVAL) {
            return Ok(Change::None);
        }
        // The user is probably choosing the next video.
        let tabs = active_tabs(automation)?;
        if tabs.iter().any(|tab| youtube::is_youtube(&tab.address)) {
            return Ok(Change::None);
        }
        let own = media.own_session()?.map(|own| own.state()).transpose()?;
        Ok(Change::Closed {
            position: own.filter(|own| own.is_playing).map(|own| own.position),
        })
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
}
