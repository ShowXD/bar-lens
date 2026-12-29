//! A second BarLens process that ends the first one when its UI thread hangs. The widget shares
//! input processing with the taskbar, so a hung UI thread would block clicks on the taskbar too.

use std::process::Command;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, SMTO_NORMAL, SendMessageTimeoutW, WM_NULL,
};
use windows::core::Result;

use crate::window::CONTROLLER_CLASS;

const CHECK_INTERVAL: Duration = Duration::from_millis(500);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(1);
/// One missed response can follow a resume from sleep, so a single one does not count as a hang.
const MISSED_RESPONSES_BEFORE_TERMINATION: u32 = 2;
const HANG_EXIT_CODE: u32 = 70;

struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: The handle is owned and closed once.
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            eprintln!("cannot close the process handle: {error}");
        }
    }
}

/// Starts a watchdog for this process. It ends by itself when this process ends.
pub fn start() -> Result<()> {
    Command::new(std::env::current_exe()?)
        .args(["--watch", &std::process::id().to_string()])
        .spawn()?;
    Ok(())
}

/// Watches the BarLens process `process_id` until it ends or has to be terminated.
pub fn run(process_id: u32) -> Result<()> {
    // SAFETY: The process ID is passed by value; the handle is owned by `Process`.
    let process = Process(unsafe {
        OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, process_id)
    }?);
    let mut missed_responses = 0;
    // SAFETY: The handle stays open for the whole loop.
    while unsafe { WaitForSingleObject(process.0, CHECK_INTERVAL.as_millis() as u32) }
        != WAIT_OBJECT_0
    {
        // The handle keeps the process ID from being reused, so the window belongs to BarLens.
        let Some(controller) = find_controller(process_id) else {
            continue;
        };
        if is_responding(controller) {
            missed_responses = 0;
            continue;
        }
        missed_responses += 1;
        if missed_responses >= MISSED_RESPONSES_BEFORE_TERMINATION {
            eprintln!("BarLens stopped responding and was terminated");
            // SAFETY: The handle was opened with PROCESS_TERMINATE.
            return unsafe { TerminateProcess(process.0, HANG_EXIT_CODE) };
        }
    }
    Ok(())
}

fn find_controller(process_id: u32) -> Option<HWND> {
    let mut previous = None;
    loop {
        // SAFETY: The class name is static and `previous` came from the same enumeration.
        let window = unsafe { FindWindowExW(None, previous, CONTROLLER_CLASS, None) }.ok()?;
        let mut owner = 0;
        // SAFETY: `owner` is a valid output pointer.
        unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
        if owner == process_id {
            return Some(window);
        }
        previous = Some(window);
    }
}

fn is_responding(window: HWND) -> bool {
    // SAFETY: WM_NULL carries no data and the call returns after the timeout at the latest.
    let answer = unsafe {
        SendMessageTimeoutW(
            window,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            RESPONSE_TIMEOUT.as_millis() as u32,
            None,
        )
    };
    answer.0 != 0
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, MSG, PM_REMOVE, PeekMessageW, WINDOW_EX_STYLE, WS_POPUP,
    };
    use windows::core::w;

    use super::*;

    /// Reports whether a hidden window answers while its thread does or does not run a loop.
    fn check_window(has_message_loop: bool) -> bool {
        let (window_sender, windows) = channel();
        let (stop, stop_requests) = channel::<()>();
        let owner = std::thread::spawn(move || unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            window_sender.send(window.0 as isize).unwrap();
            while stop_requests
                .recv_timeout(Duration::from_millis(5))
                .is_err()
            {
                if has_message_loop {
                    let mut message = MSG::default();
                    let _ = PeekMessageW(&mut message, None, 0, 0, PM_REMOVE);
                }
            }
            DestroyWindow(window).unwrap();
        });
        let window = HWND(windows.recv().unwrap() as *mut _);
        let answered = is_responding(window);
        stop.send(()).unwrap();
        owner.join().unwrap();
        answered
    }

    #[test]
    fn detects_a_thread_that_stopped_handling_messages() {
        assert!(check_window(true));
        assert!(!check_window(false));
    }
}
