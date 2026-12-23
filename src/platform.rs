use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
    DPI_AWARENESS_CONTEXT_UNAWARE, DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED, GetDpiForWindow,
    GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext,
};
use windows::core::w;

fn awareness_name(context: DPI_AWARENESS_CONTEXT) -> &'static str {
    [
        (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, "Per-Monitor V2"),
        (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, "Per-Monitor"),
        (DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, "System"),
        (
            DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED,
            "Unaware (GDI scaled)",
        ),
        (DPI_AWARENESS_CONTEXT_UNAWARE, "Unaware"),
    ]
    .into_iter()
    // SAFETY: Compares two context values; no pointers are dereferenced.
    .find(|(known, _)| unsafe { AreDpiAwarenessContextsEqual(context, *known) }.as_bool())
    .map_or("Unknown", |(_, name)| name)
}

pub fn thread_dpi_awareness() -> &'static str {
    // SAFETY: Reads the calling thread's context and has no preconditions.
    awareness_name(unsafe { GetThreadDpiAwarenessContext() })
}

pub fn is_per_monitor_v2() -> bool {
    thread_dpi_awareness() == "Per-Monitor V2"
}

pub fn log_window_dpi(stage: &str, name: &str, window: HWND) {
    // SAFETY: Both functions accept any handle and report failure for invalid ones.
    let (dpi, context) = unsafe {
        (
            GetDpiForWindow(window),
            GetWindowDpiAwarenessContext(window),
        )
    };
    println!(
        "dpi | {stage} | {name} | {dpi} | {}",
        awareness_name(context)
    );
}

/// The taskbar follows the "system" theme, not the "apps" theme. Windows defaults to dark.
pub fn is_light_taskbar() -> bool {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `value` and `size` are valid for the DWORD that RRF_RT_REG_DWORD restricts us to.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    status == ERROR_SUCCESS && value != 0
}
