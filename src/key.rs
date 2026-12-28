//! The user's Fugle key: the window to enter it and its place in the Windows Credential Manager.
//! It must never reach a log, a setting or a file.

use std::sync::atomic::AtomicBool;

use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::core::{PCWSTR, PWSTR, Result, w};

use crate::input::{self, Form, MAXIMUM_LENGTH};

const TARGET: PCWSTR = w!("BarLens/Fugle");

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

fn submit(text: Option<&str>) -> std::result::Result<(), String> {
    match text.map(checked) {
        Some(Some(key)) => save(key),
        Some(None) => return Err("這不是有效的金鑰，請重新複製後貼上。".into()),
        None => remove(),
    }
    .map_err(|error| format!("無法變更認證管理員：{error}"))
}

/// Lets the user save or remove the key.
pub fn show_window(on_change: impl FnOnce() + Send + 'static) {
    static IS_OPEN: AtomicBool = AtomicBool::new(false);
    let form = || Form {
        title: "Fugle 金鑰",
        hint: "輸入你的 Fugle 行情 API 金鑰。金鑰存放在 Windows 認證管理員，只用來連線到 Fugle。",
        // The stored key is never shown.
        text: String::new(),
        is_secret: true,
        removal: Some(("移除金鑰", load().is_ok_and(|key| key.is_some()))),
        submit,
    };
    input::show(&IS_OPEN, form, on_change);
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
