//! The notification area icon with its menu, and the clipboard text the menu refers to.

use windows::Win32::Foundation::{HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, HMENU, IDI_APPLICATION, LoadIconW,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu,
};
use windows::core::{Error, PCWSTR, Result, w};

const ICON_ID: u32 = 1;
/// Longer than any video link; protects against copying a huge text for nothing.
const MAXIMUM_TEXT_LENGTH: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCommand {
    PlayClipboard = 1,
    CloseVideo,
    Quit,
}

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
        // SAFETY: Loads a system icon, which needs no cleanup.
        match unsafe { LoadIconW(None, IDI_APPLICATION) } {
            Ok(icon) => data.hIcon = icon,
            Err(error) => eprintln!("cannot load the tray icon: {error}"),
        }
        self.send(NIM_ADD, &data);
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

    fn data(&self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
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

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: The menu is owned and destroyed once.
        if let Err(error) = unsafe { DestroyMenu(self.0) } {
            eprintln!("cannot destroy the menu: {error}");
        }
    }
}

/// Shows the menu at the pointer and waits for the choice. Windows keeps dispatching messages to
/// window procedures meanwhile, but messages meant for the caller's message loop get lost.
pub fn show_menu(window: HWND, has_video: bool) -> Result<Option<MenuCommand>> {
    let entry = |command: MenuCommand| command as usize;
    // SAFETY: The strings are static, `menu` outlives the calls and `window` belongs to this thread.
    let choice = unsafe {
        let menu = Menu(CreatePopupMenu()?);
        AppendMenuW(
            menu.0,
            MF_STRING,
            entry(MenuCommand::PlayClipboard),
            w!("播放剪貼簿中的網址(&P)"),
        )?;
        let close_state = if has_video { MF_STRING } else { MF_GRAYED };
        AppendMenuW(
            menu.0,
            close_state,
            entry(MenuCommand::CloseVideo),
            w!("關閉影片(&C)"),
        )?;
        AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null())?;
        AppendMenuW(
            menu.0,
            MF_STRING,
            entry(MenuCommand::Quit),
            w!("結束 BarLens(&X)"),
        )?;
        let mut pointer = POINT::default();
        GetCursorPos(&mut pointer)?;
        // Otherwise a click elsewhere would not close the menu.
        let _ = SetForegroundWindow(window);
        TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pointer.x,
            pointer.y,
            None,
            window,
            None,
        )
    };
    Ok([
        MenuCommand::PlayClipboard,
        MenuCommand::CloseVideo,
        MenuCommand::Quit,
    ]
    .into_iter()
    .find(|command| *command as i32 == choice.0))
}

struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: Only constructed after OpenClipboard succeeded on this thread.
        if let Err(error) = unsafe { CloseClipboard() } {
            eprintln!("cannot close the clipboard: {error}");
        }
    }
}

/// The text on the clipboard, or `None` when it holds something else. The program that owns the
/// clipboard may have to produce the text first, so the UI thread must not call this.
pub fn clipboard_text() -> Result<Option<String>> {
    // SAFETY: The clipboard stays open until `_clipboard` is dropped, which keeps the memory valid.
    // Reading stops at the size of the memory block.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0.into()).is_err() {
            return Ok(None);
        }
        OpenClipboard(None)?;
        let _clipboard = Clipboard;
        let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0.into())?.0);
        let text = GlobalLock(memory).cast::<u16>();
        if text.is_null() {
            return Err(Error::from_thread());
        }
        let length = (GlobalSize(memory) / size_of::<u16>()).min(MAXIMUM_TEXT_LENGTH);
        let units = std::slice::from_raw_parts(text, length);
        let end = units.iter().position(|unit| *unit == 0).unwrap_or(length);
        let text = String::from_utf16_lossy(&units[..end]);
        // Reports an error when the lock count reaches zero, which is the normal case.
        let _ = GlobalUnlock(memory);
        Ok(Some(text))
    }
}
