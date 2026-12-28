//! The windows the user can preview, their state, and what the overlay says instead of a picture.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, E_FAIL, HWND, LPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, MONITOR_DEFAULTTONULL, MonitorFromWindow, PAINTSTRUCT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowDisplayAffinity, GetWindowLongPtrW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE,
    SetForegroundWindow, ShowWindowAsync, WDA_NONE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Error, PCWSTR, Result, w};

use crate::control_bar::draw_text;
use crate::layout::{Rect, to_pixels};
use crate::overlay::client_area;
use crate::taskbar::is_opaque;

/// In characters. The menu would become as wide as the longest title.
const MAXIMUM_TITLE_LENGTH: usize = 60;
const TEXT_HEIGHT_DIP: i32 = 14;
const TEXT_COLOR: COLORREF = COLORREF(0x00ff_ffff);

/// A window of another program. The process tells it apart from a later window with its handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSource {
    window: isize,
    process: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceStatus {
    Available,
    /// Windows only keeps the last picture.
    Minimized,
    Closed,
    /// The program excludes its window from captures.
    Protected,
}

impl WindowSource {
    pub fn window(&self) -> HWND {
        HWND(self.window as *mut _)
    }

    pub fn status(&self) -> SourceStatus {
        let window = self.window();
        let mut affinity = WDA_NONE.0;
        // SAFETY: All functions accept stale handles; `affinity` is a valid output pointer.
        unsafe {
            // Programs that move to the notification area only hide their window.
            if process_of(window) != self.process || !IsWindowVisible(window).as_bool() {
                SourceStatus::Closed
            } else if GetWindowDisplayAffinity(window, &mut affinity).is_ok()
                && affinity != WDA_NONE.0
            {
                SourceStatus::Protected
            } else if IsIconic(window).as_bool() {
                SourceStatus::Minimized
            } else {
                SourceStatus::Available
            }
        }
    }

    /// Brings the window to the front. Never waits for the program that owns it.
    pub fn activate(&self) -> Result<()> {
        let window = self.window();
        // SAFETY: All functions accept stale handles.
        let (is_accepted, reason) = unsafe {
            if IsIconic(window).as_bool() {
                // This also brings the window to the front.
                (
                    ShowWindowAsync(window, SW_RESTORE),
                    "Windows 不允許還原這個視窗，可能是因為它以系統管理員身分執行。請從工作列還原。",
                )
            } else {
                (
                    SetForegroundWindow(window),
                    "Windows 不允許切換到這個視窗。請從工作列切換。",
                )
            }
        };
        if is_accepted.as_bool() {
            return Ok(());
        }
        Err(Error::new(E_FAIL, reason))
    }
}

fn process_of(window: HWND) -> u32 {
    let mut process = 0;
    // SAFETY: `process` is a valid output pointer. A stale handle leaves it at 0.
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    process
}

/// The windows that can be previewed with their titles for the menu, front to back.
pub fn sources() -> Vec<(WindowSource, String)> {
    unsafe extern "system" fn visit(window: HWND, sources: LPARAM) -> BOOL {
        // SAFETY: `sources` points to the vector below, which outlives EnumWindows.
        let sources = unsafe { &mut *(sources.0 as *mut Vec<(WindowSource, String)>) };
        if let Some(source) = describe(window) {
            sources.push(source);
        }
        true.into()
    }
    let mut sources = Vec::new();
    // SAFETY: The callback only uses `sources` during this call.
    if let Err(error) = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut sources as isize)) } {
        eprintln!("cannot list the windows: {error}");
    }
    sources
}

/// `None` unless the window is one that the taskbar lists as well.
fn describe(window: HWND) -> Option<(WindowSource, String)> {
    let mut title = [0u16; 256];
    // SAFETY: All functions accept stale handles, and Windows terminates `title`. For windows of
    // other programs GetWindowTextW reads a copy, so it does not wait for them.
    let (length, is_listed) = unsafe {
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let is_main = style & WS_EX_TOOLWINDOW.0 == 0 && GetWindow(window, GW_OWNER).is_err();
        // The browser that plays BarLens' videos is outside every screen.
        let is_on_screen = IsIconic(window).as_bool()
            || !MonitorFromWindow(window, MONITOR_DEFAULTTONULL).is_invalid();
        (
            GetWindowTextW(window, &mut title),
            is_on_screen && (is_main || style & WS_EX_APPWINDOW.0 != 0),
        )
    };
    let process = process_of(window);
    if length == 0 || !is_listed || !is_opaque(window) || process == std::process::id() {
        return None;
    }
    let source = WindowSource {
        window: window.0 as isize,
        process,
    };
    let title = String::from_utf16_lossy(&title[..length as usize]);
    Some((source, menu_text(&title)))
}

/// Shortens the title and keeps the menu from giving `&` and tabs a meaning.
pub fn menu_text(title: &str) -> String {
    let mut text: String = title.chars().take(MAXIMUM_TITLE_LENGTH).collect();
    if text.len() < title.len() {
        text.push('…');
    }
    text.replace('&', "&&").replace('\t', " ")
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Notice {
    status: SourceStatus,
    dpi: u32,
}

thread_local! {
    /// What the window procedure paints. There is only one overlay.
    static NOTICE: Cell<Option<Notice>> = const { Cell::new(None) };
}

/// Shows what `status` means below the picture, which has to be transparent or missing.
pub fn show_notice(window: HWND, status: SourceStatus, dpi: u32) {
    let notice = Some(Notice { status, dpi });
    if NOTICE.replace(notice) != notice {
        // SAFETY: The window belongs to this thread.
        let _ = unsafe { InvalidateRect(Some(window), None, true) };
    }
}

pub fn hide_notice() {
    NOTICE.set(None);
}

pub fn has_notice() -> bool {
    NOTICE.get().is_some()
}

/// Answers WM_PAINT.
pub fn paint(window: HWND) {
    let mut paint = PAINTSTRUCT::default();
    // SAFETY: Called for WM_PAINT on the window's thread; `paint` outlives the pair of calls.
    let canvas = unsafe { BeginPaint(window, &mut paint) };
    if let Some(notice) = NOTICE.get()
        && let Some((font, text)) = notice_text(notice.status)
    {
        match client_area(window) {
            Ok(client) => {
                let area = Rect {
                    left: 0,
                    top: 0,
                    right: client.right,
                    bottom: client.bottom,
                };
                let height = to_pixels(TEXT_HEIGHT_DIP, notice.dpi);
                draw_text(canvas, area, font, height, TEXT_COLOR, text);
            }
            Err(error) => eprintln!("cannot draw the state of the preview: {error}"),
        }
    }
    // SAFETY: Ends what BeginPaint started.
    let _ = unsafe { EndPaint(window, &paint) };
}

fn notice_text(status: SourceStatus) -> Option<(PCWSTR, &'static str)> {
    let text_font = w!("Microsoft JhengHei UI");
    match status {
        SourceStatus::Available => None,
        // The minimize button, from the icon font that is part of Windows 11.
        SourceStatus::Minimized => Some((w!("Segoe Fluent Icons"), "\u{E921}")),
        SourceStatus::Closed => Some((text_font, "選擇視窗")),
        SourceStatus::Protected => Some((text_font, "無法預覽")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_titles_literal_and_short() {
        assert_eq!(menu_text("R&D\tplan"), "R&&D plan");
        let long = "視".repeat(MAXIMUM_TITLE_LENGTH + 1);
        assert_eq!(menu_text(&long).chars().count(), MAXIMUM_TITLE_LENGTH + 1);
        assert!(menu_text(&long).ends_with('…'));
    }

    #[test]
    fn a_missing_window_is_closed() {
        let source = WindowSource {
            window: 0,
            process: std::process::id(),
        };
        assert_eq!(source.status(), SourceStatus::Closed);
    }
}
