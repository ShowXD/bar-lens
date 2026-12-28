//! The mouse wheel above the widget. The widget lets the mouse through to the taskbar, so Windows
//! sends it no wheel messages. Raw input only listens: it neither delays nor swallows anything.

use std::mem::size_of;

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::RI_MOUSE_WHEEL;
use windows::core::Result;

/// What Windows reports for one notch. Precise wheels and touchpads report parts of it.
const NOTCH: i32 = 120;

/// Listens only while the pointer is above the widget, because every movement of the mouse causes a
/// message.
#[derive(Default)]
pub struct Wheel {
    is_listening: bool,
    /// What does not make up a notch yet.
    rest: i32,
}

impl Wheel {
    /// While it listens, `window` gets `WM_INPUT` messages.
    pub fn listen(&mut self, window: HWND, is_wanted: bool) {
        if self.is_listening == is_wanted {
            return;
        }
        // Also after a failure, which the next attempt would only repeat.
        self.is_listening = is_wanted;
        self.rest = 0;
        if let Err(error) = register(window, is_wanted) {
            eprintln!("cannot listen to the mouse wheel: {error}");
        }
    }

    /// How many instruments to go forward, given the `lparam` of `WM_INPUT`.
    pub fn steps(&mut self, lparam: LPARAM) -> isize {
        self.turn(turned(lparam).unwrap_or(0))
    }

    /// Turning the wheel towards the user is negative, and goes forward like in a list.
    fn turn(&mut self, amount: i32) -> isize {
        self.rest += amount;
        let notches = self.rest / NOTCH;
        self.rest %= NOTCH;
        -notches as isize
    }
}

fn register(window: HWND, is_wanted: bool) -> Result<()> {
    let (flags, target) = if is_wanted {
        // The widget never has the focus.
        (RIDEV_INPUTSINK, window)
    } else {
        (RIDEV_REMOVE, HWND::default())
    };
    let mouse = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: flags,
        hwndTarget: target,
    };
    // SAFETY: The size is that of the structure, and the window belongs to this thread.
    unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) }
}

/// `None` for everything but the vertical wheel.
fn turned(lparam: LPARAM) -> Option<i32> {
    let mut input = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `size` is that of `input`. Data of other devices may be longer, which makes the call
    // fail. The union is only read as what the header and the flags say.
    unsafe {
        let copied = GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some((&raw mut input).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        );
        if copied == u32::MAX || copied == 0 || input.header.dwType != RIM_TYPEMOUSE.0 {
            return None;
        }
        let buttons = input.data.mouse.Anonymous.Anonymous;
        (u32::from(buttons.usButtonFlags) & RI_MOUSE_WHEEL != 0)
            .then_some(i32::from(buttons.usButtonData as i16))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_whole_notches() {
        let mut wheel = Wheel::default();
        assert_eq!(wheel.turn(-120), 1);
        assert_eq!(wheel.turn(240), -2);
        // A touchpad.
        assert_eq!([-50, -50, -50].map(|part| wheel.turn(part)), [0, 0, 1]);
        assert_eq!(wheel.turn(30), 0);
        assert_eq!(wheel.turn(0), 0);
    }
}
