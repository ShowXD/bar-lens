//! The user's Fugle key: the window to enter it and its place in the Windows Credential Manager.
//! It must never reach a log, a setting or a file.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use windows::Win32::Foundation::{ERROR_NOT_FOUND, HWND, LPARAM, WPARAM};
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, DLGTEMPLATE, DS_CENTER, DS_MODALFRAME, DS_SETFONT, DialogBoxIndirectParamW,
    ES_AUTOHSCROLL, ES_PASSWORD, EndDialog, GetDlgItemTextW, IDCANCEL, IDOK, MB_ICONWARNING, MB_OK,
    MessageBoxW, SetForegroundWindow, WM_COMMAND, WM_INITDIALOG, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_DISABLED, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{Error, HSTRING, PCWSTR, PWSTR, Result, w};

const TARGET: PCWSTR = w!("BarLens/Fugle");
const TITLE: PCWSTR = w!("Fugle 金鑰");
const EDIT_ID: i32 = 100;
const REMOVE_ID: i32 = 101;
/// Longer than any key, and below the limit of the Credential Manager.
const MAXIMUM_LENGTH: usize = 512;

/// `None` when the user has not saved a key.
pub fn load() -> Result<Option<String>> {
    let mut credential = std::ptr::null_mut::<CREDENTIALW>();
    // SAFETY: On success `credential` points to a valid credential until it is freed, once.
    let bytes = unsafe {
        match CredReadW(TARGET, CRED_TYPE_GENERIC, None, &mut credential) {
            Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => {
                return Ok(None);
            }
            read => read?,
        }
        let (blob, size) = (
            (*credential).CredentialBlob,
            (*credential).CredentialBlobSize,
        );
        let bytes = if blob.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(blob, size as usize).to_vec()
        };
        CredFree(credential.cast());
        bytes
    };
    // Other programs can change the credential.
    Ok(String::from_utf8(bytes)
        .ok()
        .as_deref()
        .and_then(checked)
        .map(Into::into))
}

fn save(key: &str) -> Result<()> {
    let mut user = [0u16];
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(TARGET.0.cast_mut()),
        CredentialBlobSize: key.len() as u32,
        CredentialBlob: key.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: All pointers outlive the call, which only reads them.
    unsafe { CredWriteW(&credential, 0) }
}

fn remove() -> Result<()> {
    // SAFETY: The name is a static string.
    unsafe { CredDeleteW(TARGET, CRED_TYPE_GENERIC, None) }
}

/// The key without surrounding spaces. `None` when it could break out of a header or of JSON.
fn checked(text: &str) -> Option<&str> {
    let key = text.trim();
    let is_safe = |byte: u8| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\');
    (!key.is_empty() && key.len() <= MAXIMUM_LENGTH && key.bytes().all(is_safe)).then_some(key)
}

/// A dialog in the format of `DLGTEMPLATE`, which wants an alignment of four bytes.
struct Template(Vec<u32>);

impl Template {
    fn new(can_remove: bool) -> Self {
        const BUTTON: u16 = 0x80;
        const EDIT: u16 = 0x81;
        const STATIC: u16 = 0x82;
        let child = (WS_CHILD | WS_VISIBLE).0;
        let button = child | WS_TABSTOP.0;
        let removing = if can_remove {
            button
        } else {
            button | WS_DISABLED.0
        };
        let entering = button | WS_BORDER.0 | (ES_PASSWORD | ES_AUTOHSCROLL) as u32;
        let hint =
            "輸入你的 Fugle 行情 API 金鑰。金鑰存放在 Windows 認證管理員，只用來連線到 Fugle。";
        let items = [
            (STATIC, child, [8, 8, 224, 20], -1, hint),
            (EDIT, entering, [8, 32, 224, 13], EDIT_ID, ""),
            (BUTTON, removing, [8, 54, 50, 14], REMOVE_ID, "移除金鑰"),
            (
                BUTTON,
                button | BS_DEFPUSHBUTTON as u32,
                [128, 54, 50, 14],
                IDOK.0,
                "儲存",
            ),
            (BUTTON, button, [182, 54, 50, 14], IDCANCEL.0, "取消"),
        ];
        let mut units = Vec::new();
        let style = (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE).0
            | (DS_SETFONT | DS_MODALFRAME | DS_CENTER) as u32;
        push_number(&mut units, style);
        push_number(&mut units, WS_EX_TOPMOST.0);
        units.extend([items.len() as u16, 0, 0, 240, 76]);
        // Neither a menu nor a class of its own.
        units.extend([0, 0]);
        // SAFETY: The title is a static string.
        units.extend(unsafe { TITLE.as_wide() });
        units.extend([0, 9]);
        push_text(&mut units, "Microsoft JhengHei UI");
        for (class, style, area, id, text) in items {
            if units.len() % 2 == 1 {
                units.push(0);
            }
            push_number(&mut units, style);
            push_number(&mut units, 0);
            units.extend(area);
            units.extend([id as u16, 0xffff, class]);
            push_text(&mut units, text);
            units.push(0);
        }
        Self(
            units
                .chunks(2)
                .map(|pair| u32::from(pair[0]) | u32::from(*pair.get(1).unwrap_or(&0)) << 16)
                .collect(),
        )
    }
}

fn push_number(units: &mut Vec<u16>, number: u32) {
    units.extend([number as u16, (number >> 16) as u16]);
}

fn push_text(units: &mut Vec<u16>, text: &str) {
    units.extend(text.encode_utf16());
    units.push(0);
}

fn warn(dialog: HWND, text: &str) {
    // SAFETY: The strings outlive the call.
    unsafe {
        MessageBoxW(
            Some(dialog),
            &HSTRING::from(text),
            TITLE,
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// Ends the dialog with 1 when the key changed.
unsafe extern "system" fn dialog_procedure(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    _lparam: LPARAM,
) -> isize {
    let outcome = match (message, wparam.0 as u16 as i32) {
        (WM_INITDIALOG, _) => {
            // SAFETY: The window belongs to this thread.
            let _ = unsafe { SetForegroundWindow(dialog) };
            // Windows sets the focus to the first field.
            return 1;
        }
        (WM_COMMAND, id) if id == IDOK.0 => {
            let mut text = [0u16; MAXIMUM_LENGTH + 2];
            // SAFETY: The window belongs to this thread.
            let length = unsafe { GetDlgItemTextW(dialog, EDIT_ID, &mut text) } as usize;
            let text = String::from_utf16_lossy(&text[..length]);
            match checked(&text) {
                Some(key) => save(key),
                None => {
                    warn(dialog, "這不是有效的金鑰，請重新複製後貼上。");
                    return 1;
                }
            }
        }
        (WM_COMMAND, REMOVE_ID) => remove(),
        (WM_COMMAND, id) if id == IDCANCEL.0 => {
            end(dialog, 0);
            return 1;
        }
        _ => return 0,
    };
    match outcome {
        Ok(()) => end(dialog, 1),
        Err(error) => warn(dialog, &format!("無法變更認證管理員：{error}")),
    }
    1
}

fn end(dialog: HWND, result: isize) {
    // SAFETY: Called from the procedure of the dialog.
    if let Err(error) = unsafe { EndDialog(dialog, result) } {
        eprintln!("cannot close the key window: {error}");
    }
}

/// Lets the user save or remove the key, on a thread of its own. Does nothing while the window is
/// already open.
pub fn show_window(on_change: impl FnOnce() + Send + 'static) {
    static IS_OPEN: AtomicBool = AtomicBool::new(false);
    if IS_OPEN.swap(true, Ordering::Relaxed) {
        return;
    }
    thread::spawn(move || {
        let can_remove = load().is_ok_and(|key| key.is_some());
        let template = Template::new(can_remove);
        // SAFETY: The template is complete, aligned and outlives the call.
        let result = unsafe {
            DialogBoxIndirectParamW(
                GetModuleHandleW(None).ok().map(Into::into),
                template.0.as_ptr().cast::<DLGTEMPLATE>(),
                None,
                Some(dialog_procedure),
                LPARAM(0),
            )
        };
        if result == -1 {
            eprintln!("cannot show the key window: {}", Error::from_thread());
        }
        IS_OPEN.store(false, Ordering::Relaxed);
        if result == 1 {
            on_change();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_keys_that_are_safe_to_send() {
        assert_eq!(checked("  bWFkZS11cA==\r\n"), Some("bWFkZS11cA=="));
        for text in [
            "",
            "  ",
            "two words",
            "a\r\nHost: b",
            "a\"b",
            "a\\b",
            "金鑰",
        ] {
            assert_eq!(checked(text), None);
        }
        assert_eq!(checked(&"a".repeat(MAXIMUM_LENGTH + 1)), None);
    }
}
