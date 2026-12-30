//! Creates the windows of BarLens and tells about any window. Never waits for the program that owns
//! a window.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, EnumWindows, GWL_EXSTYLE, GetClassNameW, GetClientRect,
    GetCursorPos, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, IsWindow, IsWindowVisible,
    LoadIconW, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW, WS_EX_TRANSPARENT,
    WindowFromPoint,
};
use windows::core::{BOOL, Error, PCWSTR, Result, w};

use crate::layout::Rect;

/// The hidden window by which the watchdog knows BarLens.
pub const CONTROLLER_CLASS: PCWSTR = w!("BarLensController");

/// A window of this thread, destroyed on drop.
pub struct Window(pub HWND);

impl Window {
    /// The window stays hidden until it is shown.
    pub fn new(
        class: PCWSTR,
        extended_style: WINDOW_EX_STYLE,
        style: WINDOW_STYLE,
        area: Rect,
        owner: Option<HWND>,
    ) -> Result<Self> {
        // SAFETY: The class name is static, and the system validates the class and `owner`.
        unsafe {
            CreateWindowExW(
                extended_style,
                class,
                w!("BarLens"),
                style,
                area.left,
                area.top,
                area.width(),
                area.height(),
                owner,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )
        }
        .map(Self)
    }

    pub fn is_alive(&self) -> bool {
        is_open(self.0)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // Explorer destroys the widget together with the taskbar, so it may already be gone.
        if self.is_alive() {
            // SAFETY: The window was created on this thread.
            if let Err(error) = unsafe { DestroyWindow(self.0) } {
                eprintln!("cannot destroy window: {error}");
            }
        }
    }
}

type Procedure = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// Registers a class with a black background, which hidden and layered windows never show.
pub fn register_class(name: PCWSTR, procedure: Procedure) -> Result<()> {
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        // SAFETY: Both calls take constants and return handles that need no cleanup.
        hInstance: unsafe { GetModuleHandleW(None)? }.into(),
        // The first resource. Windows shares it and picks the size, also for the title bar.
        hIcon: unsafe { LoadIconW(Some(GetModuleHandleW(None)?.into()), PCWSTR(1 as _)) }
            .unwrap_or_default(),
        hbrBackground: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
        lpszClassName: name,
        ..Default::default()
    };
    // SAFETY: The class name is static and the type of `procedure` is the required one.
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(Error::from_thread());
    }
    Ok(())
}

/// Every top-level window, from front to back.
pub fn all() -> Result<Vec<HWND>> {
    unsafe extern "system" fn visit(window: HWND, windows: LPARAM) -> BOOL {
        // SAFETY: `windows` points to the vector below, which outlives EnumWindows.
        unsafe { &mut *(windows.0 as *mut Vec<HWND>) }.push(window);
        true.into()
    }
    let mut windows: Vec<HWND> = Vec::new();
    // SAFETY: The callback only uses `windows` during this call.
    unsafe { EnumWindows(Some(visit), LPARAM(&raw mut windows as isize)) }?;
    Ok(windows)
}

pub fn is_open(window: HWND) -> bool {
    // SAFETY: Accepts any handle value.
    unsafe { IsWindow(Some(window)) }.as_bool()
}

pub fn is_visible(window: HWND) -> bool {
    // SAFETY: Accepts any handle value.
    unsafe { IsWindowVisible(window) }.as_bool()
}

/// Empty when the window has no title or is gone.
pub fn title(window: HWND) -> String {
    let mut title = [0u16; 512];
    // SAFETY: The buffer is valid. For other programs Windows reads a stored copy.
    let length = unsafe { GetWindowTextW(window, &mut title) };
    String::from_utf16_lossy(&title[..length.max(0) as usize])
}

pub fn class_name(window: HWND) -> String {
    let mut class = [0u16; 64];
    // SAFETY: The buffer is valid.
    let length = unsafe { GetClassNameW(window, &mut class) };
    String::from_utf16_lossy(&class[..length.max(0) as usize])
}

pub fn extended_style(window: HWND) -> WINDOW_EX_STYLE {
    // SAFETY: Accepts any handle value.
    WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32)
}

pub fn client_area(window: HWND) -> Result<RECT> {
    let mut area = RECT::default();
    // SAFETY: `area` is a valid output pointer.
    unsafe { GetClientRect(window, &mut area) }?;
    Ok(area)
}

pub fn window_rect(window: HWND) -> Result<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid output pointer.
    unsafe { GetWindowRect(window, &mut rect) }?;
    Ok(rect)
}

/// Whether the mouse points at `window` and nothing covers it there.
pub fn is_below_pointer(window: HWND) -> bool {
    let mut pointer = POINT::default();
    // SAFETY: `pointer` is a valid output pointer.
    unsafe { GetCursorPos(&mut pointer).is_ok() && WindowFromPoint(pointer) == window }
}

/// Excludes windows nobody sees: hidden ones, cloaked ones of suspended apps or other desktops,
/// and click-through layers such as performance overlays.
pub fn is_opaque(window: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `cloaked` matches the attribute's type and size; the handle may be stale.
    let _ = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    is_visible(window) && cloaked == 0 && !extended_style(window).contains(WS_EX_TRANSPARENT)
}

pub fn to_rect(rect: RECT) -> Rect {
    Rect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}
