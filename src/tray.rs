//! The icon in the notification area and its notifications.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON;

use crate::platform::AppIcon;

const ICON_ID: u32 = 1;

pub struct TrayIcon {
    window: HWND,
    message: u32,
}

impl TrayIcon {
    /// Explorer posts `message` to `window` when the user uses the icon.
    pub fn new(window: HWND, message: u32) -> Self {
        let icon = Self { window, message };
        icon.restore();
        icon
    }

    /// Adds the icon. Explorer forgets it when it restarts.
    pub fn restore(&self) {
        let mut data = self.data(NIF_ICON | NIF_MESSAGE | NIF_TIP);
        data.uCallbackMessage = self.message;
        copy_text(&mut data.szTip, "BarLens");
        match AppIcon::load(SM_CXSMICON) {
            // Explorer keeps its own copy, so the icon can be destroyed afterwards.
            Ok(icon) => {
                data.hIcon = icon.0;
                self.send(NIM_ADD, &data);
            }
            Err(error) => eprintln!("cannot load the tray icon: {error}"),
        }
    }

    /// Must run while the window still exists. Otherwise the icon stays until it is hovered.
    pub fn remove(&self) {
        self.send(NIM_DELETE, &self.data(Default::default()));
    }

    /// Shows a notification, which does not take the keyboard focus.
    pub fn show_error(&self, title: &str, text: &str) {
        let mut data = self.data(NIF_INFO);
        data.dwInfoFlags = NIIF_WARNING;
        copy_text(&mut data.szInfoTitle, title);
        copy_text(&mut data.szInfo, text);
        self.send(NIM_MODIFY, &data);
    }

    fn data(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: ICON_ID,
            uFlags: flags,
            ..Default::default()
        }
    }

    fn send(&self, action: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) {
        // SAFETY: `data` is initialized with its size and outlives the call.
        if !unsafe { Shell_NotifyIconW(action, data) }.as_bool() {
            eprintln!("the notification area rejected the request {}", action.0);
        }
    }
}

/// Copies as much of `text` as fits and keeps the terminating zero.
fn copy_text(target: &mut [u16], text: &str) {
    let last = target.len() - 1;
    for (unit, slot) in text.encode_utf16().zip(&mut target[..last]) {
        *slot = unit;
    }
}
