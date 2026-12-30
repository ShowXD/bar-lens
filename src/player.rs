//! Finds the player of YouTube, Twitch or 動畫瘋 in the window of the video browser and controls it.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_NOTIMPL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCondition, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationRangeValuePattern, PropertyConditionFlags_MatchSubstring, TreeScope_Descendants,
    UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId, UIA_InvokePatternId, UIA_NamePropertyId,
    UIA_PROPERTY_ID, UIA_RangeValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetForegroundWindow, PostMessageW, SetForegroundWindow, WM_KEYDOWN,
    WM_KEYUP,
};
use windows::core::{BSTR, Result};

use crate::anigamer::Prompt;
use crate::layout::Rect;
use crate::twitch;
use crate::window::client_area;

/// How long the page needs to handle the keys.
const FOCUS_DURATION: Duration = Duration::from_millis(80);
/// How long the page may take to show its controls.
const CONTROLS_TIMEOUT: Duration = Duration::from_millis(1000);
/// How much one key press changes the volume, in percent.
const VOLUME_STEP: i32 = 5;

/// A keyboard shortcut of the player.
#[derive(Clone, Copy)]
struct Key {
    code: usize,
    /// Includes the bit for extended keys.
    scan_code: isize,
}

const MUTE: Key = Key {
    code: b'M' as usize,
    scan_code: 0x32,
};
const LOUDER: Key = Key {
    code: 0x26,
    scan_code: 0x148,
};
const QUIETER: Key = Key {
    code: 0x28,
    scan_code: 0x150,
};

/// How much one key press changes the volume on 動畫瘋, in percent.
const ANIGAMER_VOLUME_STEP: u8 = 10;

/// Twitch had 7 in December 2026. Signed-in users may get others.
const CONTROLS_BEFORE_MUTE: u32 = 15;
const TAB: Key = Key {
    code: 0x09,
    scan_code: 0x0F,
};

pub struct Player<'a> {
    browser: HWND,
    pub automation: &'a IUIAutomation,
    player: IUIAutomationCondition,
    volume_slider: IUIAutomationCondition,
    site: Site,
}

enum Site {
    YouTube {
        live_button: IUIAutomationCondition,
    },
    Twitch {
        mute_button: IUIAutomationCondition,
        /// Around a content label, which replaces the controls when the video starts.
        label: IUIAutomationCondition,
        /// The slider only exists while the page shows its controls.
        volume: Cell<u8>,
    },
    AniGamer(Box<AniGamer>),
}

struct AniGamer {
    agree: IUIAutomationCondition,
    skip_ad: IUIAutomationCondition,
    next_episode: IUIAutomationCondition,
    close_google_ad: IUIAutomationCondition,
    google_countdown: IUIAutomationCondition,
    /// The page does not tell the volume, so this is a guess until BarLens has set it. Setting it
    /// at the start would take the keyboard focus from what the user is doing by then.
    volume: Cell<u8>,
    is_muted: Cell<bool>,
    /// The page ignores the keys for the volume during ads, and scrolls instead.
    is_ad: Cell<bool>,
}

/// What the page of 動畫瘋 shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AniGamerPage {
    pub is_playing: bool,
    pub is_ad: bool,
    pub prompt: Option<Prompt>,
}

impl<'a> Player<'a> {
    pub fn new(browser: HWND, automation: &'a IUIAutomation) -> Result<Self> {
        Ok(Self {
            browser,
            automation,
            player: has_class(automation, "html5-video-player")?,
            volume_slider: has_class(automation, "ytp-volume-panel")?,
            site: Site::YouTube {
                live_button: has_class(automation, "ytp-live-badge")?,
            },
        })
    }

    /// For Twitch's page that shows nothing but the player.
    pub fn new_twitch(browser: HWND, automation: &'a IUIAutomation) -> Result<Self> {
        Ok(Self {
            browser,
            automation,
            // The element around the whole page.
            player: contains(automation, UIA_AutomationIdPropertyId, "root")?,
            volume_slider: contains(
                automation,
                UIA_AutomationIdPropertyId,
                "player-volume-slider",
            )?,
            site: Site::Twitch {
                // The rest of the name depends on the language.
                mute_button: contains(automation, UIA_NamePropertyId, "(m)")?,
                label: contains(automation, UIA_AutomationIdPropertyId, "player-disclosures")?,
                volume: Cell::new(twitch::START_VOLUME),
            },
        })
    }

    pub fn new_anigamer(browser: HWND, automation: &'a IUIAutomation) -> Result<Self> {
        let element = |id| contains(automation, UIA_AutomationIdPropertyId, id);
        Ok(Self {
            browser,
            automation,
            player: has_class(automation, "video-js")?,
            // UI Automation never gets to see this one.
            volume_slider: has_class(automation, "vjs-volume-bar")?,
            site: Site::AniGamer(Box::new(AniGamer {
                agree: has_class(automation, "choose-btn-agree")?,
                // The site adds the second class once it allows to skip the ad.
                skip_ad: has_class(automation, "vast-skip-button enable")?,
                next_episode: element("nextEpisode")?,
                close_google_ad: element("dismiss-button")?,
                google_countdown: element("count-down-container")?,
                volume: Cell::new(twitch::START_VOLUME),
                is_muted: Cell::new(false),
                is_ad: Cell::new(false),
            })),
        })
    }

    /// `None` for the other sites.
    pub fn anigamer_page(&self) -> Result<Option<AniGamerPage>> {
        let Site::AniGamer(site) = &self.site else {
            return Ok(None);
        };
        let player = self.find(&self.player)?;
        // SAFETY: The element belongs to this thread.
        let class = String::from_utf16_lossy(&unsafe { player.CurrentClassName() }?);
        let is_ad = class.contains("ad-playing");
        site.is_ad.set(is_ad);
        let prompts = [Prompt::Agree, Prompt::SkipAd, Prompt::NextEpisode];
        Ok(Some(AniGamerPage {
            is_playing: class.split(' ').any(|class| class == "vjs-playing"),
            is_ad,
            prompt: prompts
                .into_iter()
                .find(|prompt| self.button(site, &player, *prompt).is_ok()),
        }))
    }

    fn button(
        &self,
        site: &AniGamer,
        player: &IUIAutomationElement,
        prompt: Prompt,
    ) -> Result<IUIAutomationElement> {
        match prompt {
            Prompt::Agree => find_in(player, &site.agree),
            Prompt::NextEpisode => find_in(player, &site.next_episode),
            Prompt::SkipAd if !site.is_ad.get() => Err(E_NOTIMPL.into()),
            Prompt::SkipAd => find_in(player, &site.skip_ad).or_else(|_| {
                // Ads from Google cover the whole page. They ask for a confirmation when they are
                // closed before their countdown has ended.
                let button = self.find(&site.close_google_ad)?;
                match self.find(&site.google_countdown) {
                    Ok(_) => Err(E_NOTIMPL.into()),
                    Err(_) => Ok(button),
                }
            }),
        }
    }

    /// Presses the button that the user has clicked in BarLens.
    pub fn answer(&self, prompt: Prompt) -> Result<()> {
        let Site::AniGamer(site) = &self.site else {
            return Err(E_NOTIMPL.into());
        };
        let button = self.button(site, &self.find(&self.player)?, prompt)?;
        self.borrow_focus(|| press(&button))
    }

    pub fn is_twitch(&self) -> bool {
        matches!(self.site, Site::Twitch { .. })
    }

    /// The visible part of the player, relative to the browser's client area.
    pub fn area(&self) -> Result<Rect> {
        if self.is_twitch() {
            // The page is there before the player.
            self.twitch_control()?;
        }
        let player = self.area_of(&self.player)?;
        let client = client_area(self.browser)?;
        Ok(Rect {
            left: player.left.max(0),
            top: player.top.max(0),
            right: player.right.min(client.right),
            bottom: player.bottom.min(client.bottom),
        })
    }

    /// An element that is only there with the player.
    fn twitch_control(&self) -> Result<IUIAutomationElement> {
        let Site::Twitch {
            mute_button, label, ..
        } = &self.site
        else {
            return Err(E_NOTIMPL.into());
        };
        self.find(mute_button).or_else(|_| self.find(label))
    }

    /// Presses the button for it, and returns whether the video already was there.
    pub fn go_to_live_edge(&self) -> Result<bool> {
        let Site::YouTube { live_button } = &self.site else {
            return Ok(true);
        };
        let button = self.find(live_button)?;
        // YouTube disables the button at the live edge.
        // SAFETY: The element belongs to this thread.
        if !unsafe { button.CurrentIsEnabled() }?.as_bool() {
            return Ok(true);
        }
        self.borrow_focus(|| press(&button))?;
        println!("went to the live edge");
        Ok(false)
    }

    /// From 0 to 100. A muted player reports 0.
    pub fn volume(&self) -> Result<u8> {
        if let Site::Twitch { volume, .. } = &self.site {
            return Ok(volume.get());
        }
        if let Site::AniGamer(site) = &self.site {
            if site.is_ad.get() {
                return Err(E_NOTIMPL.into());
            }
            return Ok(if site.is_muted.get() {
                0
            } else {
                site.volume.get()
            });
        }
        volume_of(&self.slider()?)
    }

    fn slider(&self) -> Result<IUIAutomationRangeValuePattern> {
        let slider = self.find(&self.volume_slider)?;
        // SAFETY: The element belongs to this thread.
        unsafe { slider.GetCurrentPatternAs(UIA_RangeValuePatternId) }
    }

    pub fn toggle_mute(&self) -> Result<()> {
        if let Site::Twitch {
            mute_button,
            volume,
            ..
        } = &self.site
        {
            return self.with_twitch_slider(mute_button, volume, |_| {
                self.post(WM_KEYDOWN, MUTE)?;
                self.post(WM_KEYUP, MUTE)
            });
        }
        self.type_keys(MUTE, 1)?;
        if let Site::AniGamer(site) = &self.site {
            site.is_muted.set(!site.is_muted.get());
        }
        Ok(())
    }

    /// The page of 動畫瘋 starts muted when it was closed like that, but nothing on it tells so.
    pub fn assume_muted(&self) {
        if let Site::AniGamer(site) = &self.site {
            site.is_muted.set(true);
        }
    }

    /// Runs `change` while Twitch shows its controls, and keeps the volume that follows from it.
    fn with_twitch_slider(
        &self,
        mute_button: &IUIAutomationCondition,
        volume: &Cell<u8>,
        change: impl FnOnce(&IUIAutomationRangeValuePattern) -> Result<()>,
    ) -> Result<()> {
        self.borrow_focus(|| {
            // The keys only reach the page when something on it has the focus.
            // SAFETY: The element belongs to this thread.
            unsafe { self.twitch_control()?.SetFocus() }?;
            let mut steps = 0;
            let button = loop {
                match self.find(mute_button) {
                    // A content label hides the controls from UI Automation until one of them has
                    // the focus, which they then keep.
                    Err(_) if steps < CONTROLS_BEFORE_MUTE => {
                        steps += 1;
                        self.post(WM_KEYDOWN, TAB)?;
                        self.post(WM_KEYUP, TAB)?;
                        std::thread::sleep(FOCUS_DURATION);
                    }
                    button => break button?,
                }
            };
            // The focus on one of its controls makes the page show all of them.
            // SAFETY: The element belongs to this thread.
            unsafe { button.SetFocus() }?;
            let start = Instant::now();
            let slider = loop {
                match self.slider() {
                    Err(_) if start.elapsed() < CONTROLS_TIMEOUT => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    slider => break slider?,
                }
            };
            change(&slider)?;
            std::thread::sleep(FOCUS_DURATION);
            volume.set(volume_of(&slider)?);
            Ok(())
        })
    }

    /// Reaches `volume` in the steps of the player. Mutes it instead of setting 0, because
    /// `volume` could not tell the two apart.
    pub fn set_volume(&self, volume: u8) -> Result<()> {
        if let Site::Twitch {
            mute_button,
            volume: known,
            ..
        } = &self.site
        {
            return self.with_twitch_slider(mute_button, known, |slider| {
                // The slider reports percent, but it takes a fraction.
                // SAFETY: The interface belongs to this thread.
                unsafe { slider.SetValue(f64::from(volume) / 100.0) }
            });
        }
        let is_silent = i32::from(volume) < VOLUME_STEP;
        if is_silent != (self.volume()? == 0) {
            self.toggle_mute()?;
        }
        if is_silent {
            return Ok(());
        }
        if let Site::AniGamer(site) = &self.site {
            let steps = (volume + ANIGAMER_VOLUME_STEP / 2) / ANIGAMER_VOLUME_STEP;
            // From the lowest volume, because the current one may be a guess.
            self.type_keys(QUIETER, (100 / ANIGAMER_VOLUME_STEP).into())?;
            self.type_keys(LOUDER, steps.into())?;
            site.volume.set(steps * ANIGAMER_VOLUME_STEP);
            return Ok(());
        }
        let difference = i32::from(volume) - i32::from(self.volume()?);
        let steps = (f64::from(difference) / f64::from(VOLUME_STEP)).round() as i32;
        if steps == 0 {
            return Ok(());
        }
        self.type_keys(if steps > 0 { LOUDER } else { QUIETER }, steps.abs())
    }

    /// The player only reacts to keys while its window has the keyboard focus, so it gets the
    /// focus for a moment.
    fn type_keys(&self, key: Key, count: i32) -> Result<()> {
        self.borrow_focus(|| {
            // SAFETY: The element belongs to this thread.
            unsafe { self.find(&self.player)?.SetFocus() }?;
            for _ in 0..count {
                self.post(WM_KEYDOWN, key)?;
                self.post(WM_KEYUP, key)?;
            }
            Ok(())
        })
    }

    fn has_focus(&self) -> bool {
        // SAFETY: Has no preconditions. The page can be in the foreground instead of its window.
        unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) == self.browser }
    }

    /// Runs `work`, which makes the browser take the keyboard focus, and gives the focus back.
    fn borrow_focus(&self, work: impl FnOnce() -> Result<()>) -> Result<()> {
        // SAFETY: Has no preconditions.
        let previous = unsafe { GetForegroundWindow() };
        let outcome = work();
        std::thread::sleep(FOCUS_DURATION);
        // The user may have switched to another window meanwhile.
        if previous == self.browser || !self.has_focus() {
            return outcome;
        }
        // Windows only allows this shortly after the user has clicked on BarLens, and it reports
        // success even when it refuses.
        // SAFETY: Windows validates the handle.
        let _ = unsafe { SetForegroundWindow(previous) };
        if self.has_focus() {
            // SAFETY: The interfaces belong to this thread, and UI Automation validates the window.
            let returned = unsafe {
                self.automation
                    .ElementFromHandle(previous)
                    .and_then(|window| window.SetFocus())
            };
            if let Err(error) = returned {
                eprintln!("cannot give the keyboard focus back: {error}");
            }
        }
        outcome
    }

    fn find(&self, condition: &IUIAutomationCondition) -> Result<IUIAutomationElement> {
        // SAFETY: The interfaces belong to this thread, and UI Automation validates the window.
        let window = unsafe { self.automation.ElementFromHandle(self.browser) }?;
        find_in(&window, condition)
    }

    /// Relative to the browser's client area.
    fn area_of(&self, condition: &IUIAutomationCondition) -> Result<Rect> {
        let element = self.find(condition)?;
        let mut origin = POINT::default();
        // SAFETY: The element belongs to this thread and `origin` is a valid in-out pointer.
        let RECT {
            left,
            top,
            right,
            bottom,
        } = unsafe {
            ClientToScreen(self.browser, &mut origin).ok()?;
            element.CurrentBoundingRectangle()
        }?;
        Ok(Rect {
            left: left - origin.x,
            top: top - origin.y,
            right: right - origin.x,
            bottom: bottom - origin.y,
        })
    }

    fn post(&self, message: u32, key: Key) -> Result<()> {
        let released = if message == WM_KEYUP { 0b11 << 30 } else { 0 };
        let details = LPARAM(1 | (key.scan_code << 16) | released);
        // SAFETY: Posts plain numbers to a window that may already be gone.
        unsafe { PostMessageW(Some(self.browser), message, WPARAM(key.code), details) }
    }
}

fn find_in(
    element: &IUIAutomationElement,
    condition: &IUIAutomationCondition,
) -> Result<IUIAutomationElement> {
    // SAFETY: The interfaces belong to this thread.
    unsafe { element.FindFirst(TreeScope_Descendants, condition) }
}

fn volume_of(slider: &IUIAutomationRangeValuePattern) -> Result<u8> {
    // SAFETY: The interface belongs to this thread.
    let volume = unsafe { slider.CurrentValue() }?;
    Ok(volume.clamp(0.0, 100.0) as u8)
}

fn press(button: &IUIAutomationElement) -> Result<()> {
    // SAFETY: The interfaces belong to this thread.
    unsafe {
        button
            .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?
            .Invoke()
    }
}

/// Chromium exposes the CSS class list of an element as its class name.
fn has_class(automation: &IUIAutomation, class: &str) -> Result<IUIAutomationCondition> {
    contains(automation, UIA_ClassNamePropertyId, class)
}

fn contains(
    automation: &IUIAutomation,
    property: UIA_PROPERTY_ID,
    text: &str,
) -> Result<IUIAutomationCondition> {
    // SAFETY: `automation` belongs to this thread.
    unsafe {
        automation.CreatePropertyConditionEx(
            property,
            &VARIANT::from(BSTR::from(text)),
            PropertyConditionFlags_MatchSubstring,
        )
    }
}
