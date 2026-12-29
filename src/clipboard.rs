//! The text on the clipboard.

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::core::{Error, Result};

/// Longer than any video link; protects against copying a huge text for nothing.
const MAXIMUM_TEXT_LENGTH: usize = 4096;

struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: Only constructed after OpenClipboard succeeded on this thread.
        if let Err(error) = unsafe { CloseClipboard() } {
            eprintln!("cannot close the clipboard: {error}");
        }
    }
}

/// `None` when the clipboard holds something else. The program that owns the
/// clipboard may have to produce the text first, so the UI thread must not call this.
pub fn text() -> Result<Option<String>> {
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
