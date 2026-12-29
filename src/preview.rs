//! The windows the user can preview, their state, and what the overlay says instead of a picture.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, E_FAIL, HWND};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, MONITOR_DEFAULTTONULL, MonitorFromWindow, PAINTSTRUCT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GetWindow, GetWindowDisplayAffinity, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindowAsync, WDA_NONE, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};
use windows::core::{Error, PCWSTR, Result, w};

use crate::control_bar::draw_text;
use crate::layout::to_pixels;
use crate::window::{self, client_area, extended_style, is_opaque, to_rect};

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
    let windows = window::all().unwrap_or_else(|error| {
        eprintln!("cannot list the windows: {error}");
        Vec::new()
    });
    windows.into_iter().filter_map(describe).collect()
}

/// `None` unless the window is one that the taskbar lists as well.
fn describe(window: HWND) -> Option<(WindowSource, String)> {
    let style = extended_style(window);
    // SAFETY: All functions accept stale handles.
    let (has_owner, is_on_screen) = unsafe {
        (
            GetWindow(window, GW_OWNER).is_ok(),
            // The browser that plays BarLens' videos is outside every screen.
            IsIconic(window).as_bool()
                || !MonitorFromWindow(window, MONITOR_DEFAULTTONULL).is_invalid(),
        )
    };
    let is_main = !style.contains(WS_EX_TOOLWINDOW) && !has_owner;
    let is_listed = is_on_screen && (is_main || style.contains(WS_EX_APPWINDOW));
    let title = window::title(window);
    let process = process_of(window);
    if title.is_empty() || !is_listed || !is_opaque(window) || process == std::process::id() {
        return None;
    }
    let source = WindowSource {
        window: window.0 as isize,
        process,
    };
    Some((source, short_title(&title)))
}

/// The title for the menu.
pub fn short_title(title: &str) -> String {
    let mut text: String = title.chars().take(MAXIMUM_TITLE_LENGTH).collect();
    if text.len() < title.len() {
        text.push('…');
    }
    text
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
                let height = to_pixels(TEXT_HEIGHT_DIP, notice.dpi);
                draw_text(canvas, to_rect(client), font, height, TEXT_COLOR, text);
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
        // The minimize button.
        SourceStatus::Minimized => Some((w!("Segoe Fluent Icons"), "\u{E921}")),
        SourceStatus::Closed => Some((text_font, "選擇視窗")),
        SourceStatus::Protected => Some((text_font, "無法預覽")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_long_titles() {
        assert_eq!(short_title("R&D"), "R&D");
        let long = "視".repeat(MAXIMUM_TITLE_LENGTH + 1);
        assert_eq!(short_title(&long).chars().count(), MAXIMUM_TITLE_LENGTH + 1);
        assert!(short_title(&long).ends_with('…'));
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
