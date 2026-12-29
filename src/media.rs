//! Windows' media controls: what browsers are playing, and pausing or seeking it. Call it only
//! from a worker thread, because every request waits for another process.

use std::time::{SystemTime, UNIX_EPOCH};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Win32::Foundation::E_FAIL;
use windows::core::{Error, Result};

/// WinRT counts time in units of 100 nanoseconds.
const TICKS_PER_SECOND: f64 = 10_000_000.0;
/// Between 1601, where WinRT dates start, and 1970.
const SECONDS_BEFORE_UNIX_EPOCH: f64 = 11_644_473_600.0;
/// How the session identifiers of the supported browsers start.
const BROWSERS: [&str; 3] = ["Brave", "MSEdge", "Chrome"];
/// Chromium adds the profile folder, without punctuation and shortened, to the identifier.
const OWN_PROFILE: &str = "barlensvid";

#[derive(Clone, Copy, Debug)]
pub struct MediaState {
    pub is_playing: bool,
    /// Both in seconds. A live stream has no end, and its position is always 0.
    pub position: f64,
    pub end: f64,
}

impl MediaState {
    pub fn is_live(&self) -> bool {
        self.end <= 0.0
    }
}

pub struct MediaSession(Session);

impl MediaSession {
    pub fn title(&self) -> Result<String> {
        let properties = self.0.TryGetMediaPropertiesAsync()?.join()?;
        Ok(properties.Title()?.to_string_lossy())
    }

    /// The name of the channel.
    pub fn artist(&self) -> Result<String> {
        let properties = self.0.TryGetMediaPropertiesAsync()?.join()?;
        Ok(properties.Artist()?.to_string_lossy())
    }

    pub fn state(&self) -> Result<MediaState> {
        let playback = self.0.GetPlaybackInfo()?;
        let timeline = self.0.GetTimelineProperties()?;
        let is_playing = playback.PlaybackStatus()? == PlaybackStatus::Playing;
        let mut position = timeline.Position()?.duration as f64 / TICKS_PER_SECOND;
        if is_playing {
            // The position is only reported when playback starts, stops or jumps.
            let updated = timeline.LastUpdatedTime()?.universal_time as f64 / TICKS_PER_SECOND
                - SECONDS_BEFORE_UNIX_EPOCH;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(updated, |time| time.as_secs_f64());
            let rate = playback.PlaybackRate().and_then(|rate| rate.Value());
            position += (now - updated).max(0.0) * rate.unwrap_or(1.0);
        }
        let end = timeline.EndTime()?.duration as f64 / TICKS_PER_SECOND;
        if end <= 0.0 {
            position = 0.0;
        }
        Ok(MediaState {
            is_playing,
            position,
            end,
        })
    }

    pub fn set_playing(&self, is_playing: bool) -> Result<()> {
        let request = if is_playing {
            self.0.TryPlayAsync()?
        } else {
            self.0.TryPauseAsync()?
        };
        accepted(request.join()?)
    }

    pub fn seek(&self, seconds: f64) -> Result<()> {
        let position = (seconds * TICKS_PER_SECOND) as i64;
        accepted(self.0.TryChangePlaybackPositionAsync(position)?.join()?)
    }
}

fn accepted(is_accepted: bool) -> Result<()> {
    if is_accepted {
        return Ok(());
    }
    Err(Error::new(E_FAIL, "the browser rejected the media command"))
}

pub struct MediaControl(SessionManager);

impl MediaControl {
    pub fn new() -> Result<Self> {
        SessionManager::RequestAsync()?.join().map(Self)
    }

    /// The video in the browser that BarLens started.
    pub fn own_session(&self) -> Result<Option<MediaSession>> {
        Ok(self.sessions(true)?.into_iter().next())
    }

    /// What the user's browser plays, or has paused when nothing is playing.
    pub fn user_session(&self) -> Result<Option<MediaSession>> {
        let mut sessions = self.sessions(false)?;
        let playing = sessions
            .iter()
            .position(|session| session.state().is_ok_and(|state| state.is_playing));
        Ok((!sessions.is_empty()).then(|| sessions.swap_remove(playing.unwrap_or(0))))
    }

    fn sessions(&self, is_own: bool) -> Result<Vec<MediaSession>> {
        let mut matching = Vec::new();
        for session in self.0.GetSessions()? {
            let name = session.SourceAppUserModelId()?.to_string_lossy();
            if BROWSERS.iter().any(|browser| name.starts_with(browser))
                && name.contains(OWN_PROFILE) == is_own
            {
                matching.push(MediaSession(session));
            }
        }
        Ok(matching)
    }
}
