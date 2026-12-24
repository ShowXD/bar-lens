//! Downloads over HTTPS. Blocks, so it must not run on the UI thread.

use std::ffi::c_void;

use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

const TIMEOUT_MILLISECONDS: i32 = 10_000;
/// Protects against a server that never stops sending.
const MAXIMUM_LENGTH: usize = 1024 * 1024;
const HTTP_OK: u32 = 200;

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() {
            Err(Error::from_thread())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: The handle is owned and closed once.
        if let Err(error) = unsafe { WinHttpCloseHandle(self.0) } {
            eprintln!("cannot close an HTTP handle: {error}");
        }
    }
}

/// The body of `https://{server}{path}`.
pub fn get(server: &str, path: &str) -> Result<Vec<u8>> {
    // SAFETY: All strings outlive the calls. The handles are closed in the opposite order, and the
    // pointers belong to variables of the size that the calls are told.
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("BarLens"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(
            session.0,
            TIMEOUT_MILLISECONDS,
            TIMEOUT_MILLISECONDS,
            TIMEOUT_MILLISECONDS,
            TIMEOUT_MILLISECONDS,
        )?;
        let connection = Handle::new(WinHttpConnect(
            session.0,
            &HSTRING::from(server),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;

        let mut status = 0u32;
        let mut size = size_of_val(&status) as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;
        if status != HTTP_OK {
            return Err(Error::new(E_FAIL, format!("HTTP status {status}")));
        }

        let mut body = Vec::new();
        let mut part = [0u8; 8192];
        loop {
            let mut length = 0;
            WinHttpReadData(
                request.0,
                part.as_mut_ptr().cast(),
                part.len() as u32,
                &mut length,
            )?;
            if length == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&part[..length as usize]);
            if body.len() > MAXIMUM_LENGTH {
                return Err(Error::new(E_OUTOFMEMORY, "the answer is too long"));
            }
        }
    }
}
