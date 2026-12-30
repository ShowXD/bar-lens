//! The volume of the video, which Windows applies to the browser of BarLens. Unlike the volume of
//! the player, it needs no keyboard focus and works during ads.

use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::{Interface, Result};

use crate::browser::Browser;
use crate::media::MediaControl;
use crate::platform;

const LEVEL_SETTING: &str = "VideoVolume";
/// What Windows had stored for the browser before BarLens changed it. Empty unless a video plays,
/// or BarLens crashed during one.
const ORIGINAL_SETTING: &str = "BrowserVolume";
/// After turning on the sound of a video whose volume was 0.
const AUDIBLE_VOLUME: u8 = 50;
/// The sound goes on for a moment after the video has stopped.
const FADE_DURATION: Duration = Duration::from_millis(250);
/// How often to look for new sessions once the video has one.
const SEARCH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Level {
    /// In percent.
    volume: u8,
    is_muted: bool,
}

impl Level {
    fn parse(text: &str) -> Option<Self> {
        let (volume, is_muted) = match text.strip_suffix(" muted") {
            Some(volume) => (volume, true),
            None => (text, false),
        };
        let volume = volume.parse().ok().filter(|volume| *volume <= 100)?;
        Some(Self { volume, is_muted })
    }

    fn to_text(self) -> String {
        let muted = if self.is_muted { " muted" } else { "" };
        format!("{}{muted}", self.volume)
    }

    fn of(volume: &ISimpleAudioVolume) -> Result<Self> {
        // SAFETY: The interface belongs to this thread.
        unsafe {
            Ok(Self {
                volume: (volume.GetMasterVolume()? * 100.0).round() as u8,
                is_muted: volume.GetMute()?.as_bool(),
            })
        }
    }

    fn apply(self, volume: &ISimpleAudioVolume) -> Result<()> {
        // SAFETY: As above.
        unsafe {
            volume.SetMasterVolume(f32::from(self.volume) / 100.0, std::ptr::null())?;
            volume.SetMute(self.is_muted, std::ptr::null())
        }
    }

    fn toggle_mute(&mut self) {
        if self.is_muted || self.volume == 0 {
            self.is_muted = false;
            if self.volume == 0 {
                self.volume = AUDIBLE_VOLUME;
            }
        } else {
            self.is_muted = true;
        }
    }
}

/// What the user chose, for the video and for the ad that plays at the moment.
struct Choice {
    video: Level,
    is_ad: bool,
    /// `None` until the user changes the sound of the ad.
    ad: Option<Level>,
}

impl Choice {
    fn level(&self) -> Level {
        self.ad.unwrap_or(self.video)
    }

    /// Returns whether the level is another one now.
    fn set_ad(&mut self, is_ad: bool) -> bool {
        self.is_ad = is_ad;
        !is_ad && self.ad.take().is_some_and(|ad| ad != self.video)
    }

    fn change(&mut self, change: impl FnOnce(&mut Level)) {
        let mut level = self.level();
        change(&mut level);
        if self.is_ad {
            self.ad = Some(level);
        } else {
            self.video = level;
        }
    }
}

/// Dropping it gives the browser back the volume it had. Windows would use the last one for the
/// next browser that starts, which can be the one of the user.
pub struct BrowserSound<'a> {
    browser: &'a Browser,
    media: &'a MediaControl,
    choice: Choice,
    original: Option<Level>,
    /// The sessions of Windows that already have the level.
    adjusted: Vec<String>,
    last_search: Instant,
}

impl<'a> BrowserSound<'a> {
    pub fn new(browser: &'a Browser, media: &'a MediaControl) -> Self {
        let stored = platform::read_setting(LEVEL_SETTING);
        Self {
            browser,
            media,
            choice: Choice {
                video: Level {
                    volume: stored.and_then(|text| text.parse().ok()).unwrap_or(100),
                    is_muted: false,
                },
                is_ad: false,
                ad: None,
            },
            original: None,
            adjusted: Vec::new(),
            last_search: Instant::now(),
        }
    }

    /// In percent of `page_volume`, which is the volume of the player on the page. 0 means muted.
    pub fn volume(&self, page_volume: u8) -> u8 {
        let level = self.choice.level();
        if level.is_muted {
            return 0;
        }
        (u16::from(level.volume) * u16::from(page_volume) / 100) as u8
    }

    /// What the user does during an ad ends together with it.
    pub fn set_ad(&mut self, is_ad: bool) {
        if self.choice.set_ad(is_ad) {
            self.adjusted.clear();
        }
    }

    pub fn set_volume(&mut self, volume: u8) -> Result<()> {
        self.choice.change(|level| {
            *level = Level {
                volume,
                is_muted: false,
            }
        });
        if !self.choice.is_ad {
            platform::write_setting(LEVEL_SETTING, &volume.to_string())?;
        }
        self.adjusted.clear();
        self.update()
    }

    pub fn toggle_mute(&mut self) -> Result<()> {
        self.choice.change(Level::toggle_mute);
        self.adjusted.clear();
        self.update()
    }

    /// The browser only appears among the sessions once it plays something.
    pub fn update(&mut self) -> Result<()> {
        if !self.adjusted.is_empty() && self.last_search.elapsed() < SEARCH_INTERVAL {
            return Ok(());
        }
        self.last_search = Instant::now();
        for (identifier, volume) in self.sessions()? {
            if self.adjusted.contains(&identifier) {
                continue;
            }
            if self.original.is_none() {
                let stored = platform::read_setting(ORIGINAL_SETTING);
                let original = match stored.as_deref().and_then(Level::parse) {
                    Some(original) => original,
                    None => Level::of(&volume)?,
                };
                platform::write_setting(ORIGINAL_SETTING, &original.to_text())?;
                self.original = Some(original);
            }
            self.choice.level().apply(&volume)?;
            self.adjusted.push(identifier);
        }
        Ok(())
    }

    /// The sound of the browser on every device, with an identifier.
    fn sessions(&self) -> Result<Vec<(String, ISimpleAudioVolume)>> {
        let mut found = Vec::new();
        // SAFETY: All interfaces belong to this thread. The identifier is freed once, after it was
        // copied.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for index in 0..devices.GetCount()? {
                let manager: IAudioSessionManager2 =
                    devices.Item(index)?.Activate(CLSCTX_ALL, None)?;
                let sessions = manager.GetSessionEnumerator()?;
                for index in 0..sessions.GetCount()? {
                    let session: IAudioSessionControl2 = sessions.GetSession(index)?.cast()?;
                    if !self.browser.contains(session.GetProcessId()?) {
                        continue;
                    }
                    let identifier = session.GetSessionInstanceIdentifier()?;
                    let text = String::from_utf16_lossy(identifier.as_wide());
                    CoTaskMemFree(Some(identifier.as_ptr().cast()));
                    found.push((text, session.cast()?));
                }
            }
        }
        Ok(found)
    }

    fn restore(&self, original: Level) -> Result<()> {
        if original != self.choice.level() {
            // Otherwise a quiet video would be loud until the browser has closed.
            if let Some(session) = self.media.own_session()? {
                session.set_playing(false)?;
                std::thread::sleep(FADE_DURATION);
            }
        }
        for (_, volume) in self.sessions()? {
            original.apply(&volume)?;
        }
        platform::write_setting(ORIGINAL_SETTING, "")
    }
}

impl Drop for BrowserSound<'_> {
    fn drop(&mut self) {
        if let Some(original) = self.original
            && let Err(error) = self.restore(original)
        {
            // The next video tries again, because the setting stays.
            eprintln!("cannot restore the volume of the browser: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOUD: Level = Level {
        volume: 80,
        is_muted: false,
    };
    const QUIET: Level = Level {
        volume: 10,
        is_muted: false,
    };

    #[test]
    fn stores_levels() {
        let muted = Level {
            is_muted: true,
            ..QUIET
        };
        for level in [LOUD, muted] {
            assert_eq!(Level::parse(&level.to_text()), Some(level));
        }
        assert_eq!(Level::parse(""), None);
        assert_eq!(Level::parse("101"), None);
    }

    #[test]
    fn forgets_what_the_user_did_during_an_ad() {
        let mut choice = Choice {
            video: LOUD,
            is_ad: false,
            ad: None,
        };
        assert!(!choice.set_ad(true));
        assert_eq!(choice.level(), LOUD);
        choice.change(|level| *level = QUIET);
        assert_eq!(choice.level(), QUIET);
        assert!(!choice.set_ad(true));
        assert!(choice.set_ad(false));
        assert_eq!(choice.level(), LOUD);
        choice.change(|level| *level = QUIET);
        assert!(!choice.set_ad(true));
        assert!(!choice.set_ad(false));
        assert_eq!(choice.level(), QUIET);
    }

    #[test]
    fn turns_on_the_sound_of_a_silent_video() {
        let mut level = Level { volume: 0, ..LOUD };
        level.toggle_mute();
        assert_eq!(level.volume, AUDIBLE_VOLUME);
        level.toggle_mute();
        assert!(level.is_muted);
        level.toggle_mute();
        assert_eq!((level.volume, level.is_muted), (AUDIBLE_VOLUME, false));
    }
}
