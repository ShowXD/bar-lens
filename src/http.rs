//! Downloads and WebSockets over TLS. A redirect counts as an error. Blocks, so it must not run on
//! the UI thread.

use std::ffi::c_void;

use windows::Win32::Foundation::{E_OUTOFMEMORY, ERROR_CONNECTION_ABORTED, WIN32_ERROR};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS,
    WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, WinHttpWebSocketCompleteUpgrade, WinHttpWebSocketReceive,
    WinHttpWebSocketSend, WinHttpWebSocketShutdown,
};
use windows::core::{Error, HRESULT, HSTRING, PCWSTR, Result, w};

const TIMEOUT_MILLISECONDS: i32 = 10_000;
/// Protects against a server that never stops sending.
const MAXIMUM_LENGTH: usize = 1024 * 1024;
const HTTP_OK: u32 = 200;
const HTTP_SWITCHING_PROTOCOLS: u32 = 101;
/// Windows reserves these error codes for HTTP; the lower half is the status.
const HTTP_ERROR: u32 = 0x8019_0000;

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

/// The status of the answer that `error` stands for, `None` for all other errors.
pub fn status_of(error: &Error) -> Option<u32> {
    let code = error.code().0 as u32;
    (code & 0xffff_0000 == HTTP_ERROR).then_some(code & 0xffff)
}

fn too_long() -> Error {
    Error::new(E_OUTOFMEMORY, "the answer is too long")
}

/// A request whose answer has the expected status. Handles are closed in this order.
struct Exchange {
    request: Handle,
    connection: Handle,
    session: Handle,
}

impl Exchange {
    /// `header` is a complete line without its end.
    fn new(server: &str, path: &str, header: Option<&str>, is_web_socket: bool) -> Result<Self> {
        // SAFETY: All strings outlive the calls, and the pointers belong to variables of the size
        // that the calls are told.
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
            // Windows would send the header, and with it the key, to any server an answer names.
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()),
            )?;
            if let Some(header) = header {
                let header: Vec<u16> = header.encode_utf16().collect();
                WinHttpAddRequestHeaders(request.0, &header, WINHTTP_ADDREQ_FLAG_ADD)?;
            }
            if is_web_socket {
                WinHttpSetOption(Some(request.0), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)?;
            }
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
            let expected = if is_web_socket {
                HTTP_SWITCHING_PROTOCOLS
            } else {
                HTTP_OK
            };
            if status != expected {
                return Err(Error::new(
                    HRESULT((HTTP_ERROR | (status & 0xffff)) as i32),
                    format!("HTTP status {status}"),
                ));
            }
            Ok(Self {
                request,
                connection,
                session,
            })
        }
    }
}

/// The body of `https://{server}{path}`. `header` is a complete line without its end.
pub fn get(server: &str, path: &str, header: Option<&str>) -> Result<Vec<u8>> {
    let exchange = Exchange::new(server, path, header, false)?;
    let mut body = Vec::new();
    let mut part = [0u8; 8192];
    loop {
        let mut length = 0;
        // SAFETY: The pointers belong to `part` and `length`, which outlive the call.
        unsafe {
            WinHttpReadData(
                exchange.request.0,
                part.as_mut_ptr().cast(),
                part.len() as u32,
                &mut length,
            )?;
        }
        if length == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&part[..length as usize]);
        if body.len() > MAXIMUM_LENGTH {
            return Err(too_long());
        }
    }
}

/// Windows answers the pings of the server while `receive` waits. There is no timeout for that: one
/// thread may wait while another one sends or shuts the socket down.
pub struct WebSocket {
    socket: Handle,
    _connection: Handle,
    _session: Handle,
}

// SAFETY: WinHTTP handles belong to no thread, and WinHTTP supports receiving, sending and shutting
// down a WebSocket at the same time.
unsafe impl Send for WebSocket {}
// SAFETY: As above.
unsafe impl Sync for WebSocket {}

impl WebSocket {
    /// Opens `wss://{server}{path}`.
    pub fn open(server: &str, path: &str) -> Result<Self> {
        let exchange = Exchange::new(server, path, None, true)?;
        // SAFETY: The request is valid, and its answer agreed to the upgrade.
        let socket = unsafe { WinHttpWebSocketCompleteUpgrade(exchange.request.0, None) };
        Ok(Self {
            socket: Handle::new(socket)?,
            _connection: exchange.connection,
            _session: exchange.session,
        })
    }

    pub fn send(&self, text: &str) -> Result<()> {
        // SAFETY: The socket is valid and the text outlives the call.
        let code = unsafe {
            WinHttpWebSocketSend(
                self.socket.0,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(text.as_bytes()),
            )
        };
        WIN32_ERROR(code).ok()
    }

    /// Asks the server to close the connection, which ends a `receive` on another thread.
    pub fn shut_down(&self) {
        // SAFETY: The socket is valid and there is no reason to pass on.
        let code = unsafe {
            WinHttpWebSocketShutdown(
                self.socket.0,
                WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16,
                None,
                0,
            )
        };
        // Fails when the connection is already gone.
        if let Err(error) = WIN32_ERROR(code).ok() {
            eprintln!("cannot shut a WebSocket down: {error}");
        }
    }

    /// Waits for the next text message. Fails when the server closes the connection.
    pub fn receive(&self) -> Result<Vec<u8>> {
        let mut message = Vec::new();
        let mut part = [0u8; 8192];
        loop {
            let mut length = 0;
            let mut kind = WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE;
            // SAFETY: The pointers belong to variables that outlive the call.
            let code = unsafe {
                WinHttpWebSocketReceive(
                    self.socket.0,
                    part.as_mut_ptr().cast(),
                    part.len() as u32,
                    &mut length,
                    &mut kind,
                )
            };
            WIN32_ERROR(code).ok()?;
            if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                return Err(ERROR_CONNECTION_ABORTED.into());
            }
            message.extend_from_slice(&part[..length as usize]);
            if message.len() > MAXIMUM_LENGTH {
                return Err(too_long());
            }
            if kind != WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE {
                return Ok(message);
            }
        }
    }
}
