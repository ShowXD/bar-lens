use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, HWND, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
    DPI_AWARENESS_CONTEXT_UNAWARE, DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED, GetDpiForWindow,
    GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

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
