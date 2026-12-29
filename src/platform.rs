use std::sync::OnceLock;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_WINDOW_HANDLE, ERROR_SUCCESS, HANDLE, HWND, LPARAM, WAIT_ABANDONED,
    WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
    DPI_AWARENESS_CONTEXT_UNAWARE, DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED, GetDpiForWindow,
    GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, HICON,
    IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND,
    MessageBoxW, PostMessageW, SYSTEM_METRICS_INDEX, SetTimer,
};
use windows::core::{Error, HSTRING, Owned, PCSTR, PCWSTR, Result, w};

/// `Local` limits it to the session of the user.
const INSTANCE_NAME: PCWSTR = w!(r"Local\BarLensInstance");
/// An instance that is ending may still wait for the browser.
const INSTANCE_TIMEOUT_MILLISECONDS: u32 = 3000;

const SETTINGS_KEY: PCWSTR = w!(r"Software\BarLens");
/// In UTF-16 units. Longer settings are treated as missing.
const MAXIMUM_SETTING_LENGTH: usize = 512;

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

/// Posts a message without parameters to a window of BarLens. Never waits.
pub fn post(window: HWND, message: u32) {
    // SAFETY: Posting to a stale handle fails without side effects.
    let posted = unsafe { PostMessageW(Some(window), message, WPARAM(0), LPARAM(0)) };
    // Windows are gone while BarLens quits.
    if let Err(error) = posted
        && error.code() != ERROR_INVALID_WINDOW_HANDLE.to_hresult()
    {
        eprintln!("cannot post a message: {error}");
    }
}

/// Lets `window`, which belongs to this thread, get `WM_TIMER` until the timer is stopped.
pub fn start_timer(window: HWND, timer: usize, milliseconds: u32) -> Result<()> {
    // SAFETY: There is no callback, and Windows validates the handle.
    if unsafe { SetTimer(Some(window), timer, milliseconds, None) } == 0 {
        return Err(Error::from_thread());
    }
    Ok(())
}

/// A text that BarLens stored for the current user, or `None` when there is none.
pub fn read_setting(name: &str) -> Option<String> {
    let mut text = [0u16; MAXIMUM_SETTING_LENGTH];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: `size` holds the size of `text` in bytes. The API terminates the text.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            SETTINGS_KEY,
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let end = text.iter().position(|unit| *unit == 0)?;
    (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..end]))
}

pub fn write_setting(name: &str, text: &str) -> Result<()> {
    let terminated: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: The pointer and the size in bytes describe `terminated`, which outlives the call.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            SETTINGS_KEY,
            &HSTRING::from(name),
            REG_SZ.0,
            Some(terminated.as_ptr().cast()),
            size_of_val(terminated.as_slice()) as u32,
        )
    }
    .ok()
}

/// Belongs to the only instance of BarLens. Windows releases it when the process ends in any way.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: The handle is owned and closed once.
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            eprintln!("cannot close the instance handle: {error}");
        }
    }
}

/// `None` when another instance is running.
pub fn claim_instance() -> Result<Option<Instance>> {
    // SAFETY: The name is static, and `Instance` owns the handle.
    let (instance, outcome) = unsafe {
        let instance = Instance(CreateMutexW(None, false, INSTANCE_NAME)?);
        let outcome = WaitForSingleObject(instance.0, INSTANCE_TIMEOUT_MILLISECONDS);
        (instance, outcome)
    };
    // Abandoned means that the other instance was terminated.
    Ok(matches!(outcome, WAIT_OBJECT_0 | WAIT_ABANDONED).then_some(instance))
}

/// Waits until the user closes the message.
pub fn show_message(text: &str) {
    // SAFETY: The strings outlive the call.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("BarLens"),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
        )
    };
}

/// The icon of BarLens from the resources that `build.rs` embeds.
pub struct AppIcon(pub HICON);

impl AppIcon {
    /// `metric` is `SM_CXSMICON` for a small icon and `SM_CXICON` for a big one.
    pub fn load(metric: SYSTEM_METRICS_INDEX) -> Result<Self> {
        const ICON_RESOURCE: PCWSTR = PCWSTR(1 as _);
        // SAFETY: The resource belongs to this program, and `AppIcon` owns the icon.
        unsafe {
            let size = GetSystemMetrics(metric);
            let module = GetModuleHandleW(None)?.into();
            let icon = LoadImageW(
                Some(module),
                ICON_RESOURCE,
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )?;
            Ok(Self(HICON(icon.0)))
        }
    }
}

impl Drop for AppIcon {
    fn drop(&mut self) {
        // SAFETY: The icon is owned and destroyed once.
        if let Err(error) = unsafe { DestroyIcon(self.0) } {
            eprintln!("cannot destroy an icon: {error}");
        }
    }
}

/// Lets the menus of this program follow the taskbar. Windows has no documented function for
/// that, only these two without a name. Menus stay light when they are missing.
pub fn set_menu_theme(is_light: bool) {
    const SET_PREFERRED_APP_MODE: PCSTR = PCSTR(135 as _);
    const FLUSH_MENU_THEMES: PCSTR = PCSTR(136 as _);
    const FORCE_DARK: i32 = 2;
    const FORCE_LIGHT: i32 = 3;
    let mode = if is_light { FORCE_LIGHT } else { FORCE_DARK };
    // SAFETY: Since Windows 10 1903 the ordinals 135 and 136 are functions with these signatures.
    // BarLens needs Windows 11.
    unsafe {
        let Ok(module) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
        else {
            return;
        };
        let set = GetProcAddress(module, SET_PREFERRED_APP_MODE);
        let flush = GetProcAddress(module, FLUSH_MENU_THEMES);
        if let (Some(set), Some(flush)) = (set, flush) {
            type Unnamed = unsafe extern "system" fn() -> isize;
            type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
            type FlushMenuThemes = unsafe extern "system" fn();
            std::mem::transmute::<Unnamed, SetPreferredAppMode>(set)(mode);
            std::mem::transmute::<Unnamed, FlushMenuThemes>(flush)();
        }
    }
}

/// Whether Windows keeps the raw input of the mouse from BarLens, because the window in front
/// belongs to a program with administrator rights that BarLens does not have.
pub fn is_raw_input_blocked() -> bool {
    static IS_ELEVATED: OnceLock<bool> = OnceLock::new();
    let mut process = 0;
    // SAFETY: `process` is a valid output pointer. A missing window only leaves it at zero.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)) };
    process != 0
        && !IS_ELEVATED.get_or_init(|| is_elevated(std::process::id()).unwrap_or(false))
        // Windows does not even let BarLens ask about some protected programs.
        && is_elevated(process).unwrap_or(true)
}

fn is_elevated(process: u32) -> Result<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = size_of::<TOKEN_ELEVATION>() as u32;
    // SAFETY: Both handles are owned and closed once. The size is that of the output.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process)?;
        let process = Owned::new(process);
        let mut token = HANDLE::default();
        OpenProcessToken(*process, TOKEN_QUERY, &mut token)?;
        let token = Owned::new(token);
        let output = Some((&raw mut elevation).cast());
        GetTokenInformation(*token, TokenElevation, output, size, &mut size)?;
    }
    Ok(elevation.TokenIsElevated != 0)
}
