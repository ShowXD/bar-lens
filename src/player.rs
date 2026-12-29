//! Finds YouTube's player in the window of the video browser and controls it.

use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCondition, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationRangeValuePattern, PropertyConditionFlags_MatchSubstring, TreeScope_Descendants,
    UIA_ClassNamePropertyId, UIA_InvokePatternId, UIA_RangeValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetForegroundWindow, PostMessageW, SetForegroundWindow, WM_KEYDOWN,
    WM_KEYUP,
};
use windows::core::{BSTR, Result};

use crate::layout::Rect;
use crate::overlay::client_area;

/// How long the page needs to handle the keys.
const FOCUS_DURATION: Duration = Duration::from_millis(80);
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

pub struct Player<'a> {
    browser: HWND,
    automation: &'a IUIAutomation,
    player: IUIAutomationCondition,
    live_button: IUIAutomationCondition,
    volume_slider: IUIAutomationCondition,
}

impl<'a> Player<'a> {
    pub fn new(browser: HWND, automation: &'a IUIAutomation) -> Result<Self> {
        Ok(Self {
            browser,
            automation,
            player: has_class(automation, "html5-video-player")?,
            live_button: has_class(automation, "ytp-live-badge")?,
            volume_slider: has_class(automation, "ytp-volume-panel")?,
        })
    }

    /// The visible part of the player, relative to the browser's client area.
    pub fn area(&self) -> Result<Rect> {
        let player = self.area_of(&self.player)?;
        let client = client_area(self.browser)?;
        Ok(Rect {
            left: player.left.max(0),
            top: player.top.max(0),
            right: player.right.min(client.right),
            bottom: player.bottom.min(client.bottom),
        })
    }

    /// Presses the button for it, and returns whether the video already was there.
    pub fn go_to_live_edge(&self) -> Result<bool> {
        let button = self.find(&self.live_button)?;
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
        let slider = self.find(&self.volume_slider)?;
        // SAFETY: The interfaces belong to this thread.
        let volume = unsafe {
            slider
                .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)?
                .CurrentValue()
        }?;
        Ok(volume.clamp(0.0, 100.0) as u8)
    }

    pub fn toggle_mute(&self) -> Result<()> {
        self.type_keys(MUTE, 1)
    }

    /// Reaches `volume` in the steps of the player. Mutes it instead of setting 0, because
    /// `volume` could not tell the two apart.
    pub fn set_volume(&self, volume: u8) -> Result<()> {
        let is_silent = i32::from(volume) < VOLUME_STEP;
        if is_silent != (self.volume()? == 0) {
            self.toggle_mute()?;
        }
        if is_silent {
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
        unsafe {
            self.automation
                .ElementFromHandle(self.browser)?
                .FindFirst(TreeScope_Descendants, condition)
        }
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
    // SAFETY: `automation` belongs to this thread.
    unsafe {
        automation.CreatePropertyConditionEx(
            UIA_ClassNamePropertyId,
            &VARIANT::from(BSTR::from(class)),
            PropertyConditionFlags_MatchSubstring,
        )
    }
}
