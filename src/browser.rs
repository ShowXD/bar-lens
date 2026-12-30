//! The browser window outside the screen in which BarLens plays videos, with a profile of its own.

use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, E_ABORT, E_FAIL, E_INVALIDARG, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowThreadProcessId, LSFW_LOCK, LSFW_UNLOCK, LockSetForegroundWindow,
    PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WM_CLOSE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{Error, PCWSTR, Result};

use crate::window::{self, class_name, extended_style, is_visible};

/// The windows of every browser made from Chromium.
pub const WINDOW_CLASS: &str = "Chrome_WidgetWin_1";
const START_TIMEOUT: Duration = Duration::from_secs(15);
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Far outside any monitor arrangement. The window must stay unminimized to keep rendering.
const OFFSCREEN_LEFT: i32 = 20_000;
const BROWSER_WIDTH: i32 = 800;
const BROWSER_HEIGHT: i32 = 640;

/// Keeps the browser from taking the keyboard focus when it starts. Otherwise the user would type
/// into a window nobody can see. Windows lifts the lock by itself when the user switches windows.
pub struct FocusLock;

impl FocusLock {
    pub fn acquire() -> Option<Self> {
        // SAFETY: Takes a constant and has no other preconditions.
        match unsafe { LockSetForegroundWindow(LSFW_LOCK) } {
            Ok(()) => Some(Self),
            Err(error) => {
                eprintln!("the browser may take the keyboard focus: {error}");
                None
            }
        }
    }
}

impl Drop for FocusLock {
    fn drop(&mut self) {
        // SAFETY: As above.
        if let Err(error) = unsafe { LockSetForegroundWindow(LSFW_UNLOCK) } {
            eprintln!("cannot release the focus lock: {error}");
        }
    }
}

/// Terminates every process of the browser when BarLens ends, even if BarLens crashes.
struct Job(HANDLE);

impl Job {
    fn containing(process: &Child) -> Result<Self> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` matches the information class and both handles are valid.
        unsafe {
            let job = Self(CreateJobObjectW(None, PCWSTR::null())?);
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )?;
            AssignProcessToJobObject(job.0, HANDLE(process.as_raw_handle()))?;
            Ok(job)
        }
    }

    fn has(&self, process_id: u32) -> Result<bool> {
        let mut is_inside = false.into();
        // SAFETY: The handle is closed once, and `is_inside` is a valid output pointer.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id)?;
            let outcome = IsProcessInJob(process, Some(self.0), &mut is_inside);
            let _ = CloseHandle(process);
            outcome?;
        }
        Ok(is_inside.as_bool())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: The handle is owned and closed once.
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            eprintln!("cannot close the browser job: {error}");
        }
    }
}

/// A browser process with the profile of BarLens. Dropping it stops the browser.
pub struct Browser {
    process: Child,
    job: Option<Job>,
    pub window: HWND,
    pub is_muted: bool,
}

impl Browser {
    /// `wait` pauses for a while, and fails when the browser is not needed any more.
    pub fn start(
        executable: &Path,
        profile: &Path,
        url: &str,
        is_muted: bool,
        wait: &impl Fn(Duration) -> Result<()>,
    ) -> Result<Self> {
        // Otherwise the browser that uses it would show the video in an ordinary window.
        if !wait_until_unused(profile, wait)? {
            return Err(Error::new(
                E_FAIL,
                "影片瀏覽器的設定視窗還開著，請先關閉它。",
            ));
        }
        let mut command = self::command(executable, profile);
        command
            .arg(format!("--window-size={BROWSER_WIDTH},{BROWSER_HEIGHT}"))
            .arg(format!("--window-position={OFFSCREEN_LEFT},0"))
            .args([
                "--autoplay-policy=no-user-gesture-required",
                // Without these the browser stops rendering a window nobody can see.
                "--disable-features=CalculateNativeWinOcclusion",
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding",
            ]);
        if is_muted {
            command.arg("--mute-audio");
        }
        let process = command.arg(format!("--app={url}")).spawn()?;
        let mut browser = Self {
            process,
            job: None,
            window: HWND::default(),
            is_muted,
        };
        browser.job = Some(Job::containing(&browser.process)?);
        let start = Instant::now();
        while browser.window.is_invalid() {
            if browser.process.try_wait()?.is_some() {
                // An elevated Chromium restarts itself without elevation as another process.
                return Err(Error::new(
                    E_FAIL,
                    "瀏覽器已自行結束。請不要以系統管理員身分執行 BarLens。",
                ));
            }
            if start.elapsed() > START_TIMEOUT {
                return Err(Error::new(E_FAIL, "瀏覽器沒有開啟視窗。"));
            }
            wait(Duration::from_millis(20))?;
            browser.window = find_window(browser.process.id())?;
        }
        browser.move_out_of_sight()?;
        Ok(browser)
    }

    /// Keeps the window off the screen, the taskbar and Alt+Tab.
    fn move_out_of_sight(&self) -> Result<()> {
        // SAFETY: The handle may become stale, in which case the calls fail without side effects.
        unsafe {
            // The shell only re-reads the style when the window is shown again.
            let _ = ShowWindow(self.window, SW_HIDE);
            let style = extended_style(self.window) & !WS_EX_APPWINDOW | WS_EX_TOOLWINDOW;
            SetWindowLongPtrW(self.window, GWL_EXSTYLE, style.0 as isize);
            SetWindowPos(
                self.window,
                None,
                OFFSCREEN_LEFT,
                0,
                BROWSER_WIDTH,
                BROWSER_HEIGHT,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            let _ = ShowWindow(self.window, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }

    pub fn is_open(&self) -> bool {
        window::is_open(self.window)
    }

    /// Whether the process is a part of this browser. Processes that BarLens may not ask about
    /// belong to others.
    pub fn contains(&self, process_id: u32) -> bool {
        let job = self.job.as_ref();
        job.is_some_and(|job| job.has(process_id).unwrap_or(false))
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if self.is_open() {
            // SAFETY: Posts a parameterless message to a window that may already be gone.
            let _ = unsafe { PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        let start = Instant::now();
        while matches!(self.process.try_wait(), Ok(None)) && start.elapsed() < EXIT_TIMEOUT {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.job = None;
        let _ = self.process.wait();
    }
}

/// Null while the browser has no window.
fn find_window(process_id: u32) -> Result<HWND> {
    let is_browser = |window: &HWND| {
        let mut owner = 0;
        // SAFETY: `owner` is a valid output pointer.
        unsafe { GetWindowThreadProcessId(*window, Some(&mut owner)) };
        owner == process_id && is_visible(*window) && class_name(*window) == WINDOW_CLASS
    };
    Ok(window::all()?
        .into_iter()
        .find(is_browser)
        .unwrap_or_default())
}

/// The folder that keeps the sign-in and the extensions. `crate::media` recognizes the browser of
/// BarLens by this name. Brave and Edge cannot share a profile.
pub fn profile_of(executable: &Path) -> Result<PathBuf> {
    let folder = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| Error::new(E_FAIL, "找不到使用者的資料夾。"))?;
    let browser = executable.file_stem().unwrap_or_default();
    Ok(PathBuf::from(folder)
        .join("BarLens")
        .join(format!("barlens-video-{}", browser.display())))
}

pub fn command(executable: &Path, profile: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            // BarLens may have to end the browser, which is not a crash.
            "--hide-crash-restore-bubble",
            // An extension could keep the browser and its profile in use without a window.
            "--disable-background-mode",
        ]);
    command
}

/// Returns whether no browser uses `profile`. A browser that is closing gets time to finish.
pub fn wait_until_unused(profile: &Path, wait: &impl Fn(Duration) -> Result<()>) -> Result<bool> {
    let start = Instant::now();
    // Chromium keeps this file open while it runs, and Windows deletes it afterwards.
    while profile.join("lockfile").exists() {
        if start.elapsed() > EXIT_TIMEOUT {
            return Ok(false);
        }
        wait(Duration::from_millis(50))?;
    }
    Ok(true)
}

/// Waits for `duration` and fails with `E_ABORT` when the other end of `messages` is gone.
pub fn pause<T>(messages: &Receiver<T>, duration: Duration) -> Result<()> {
    match messages.recv_timeout(duration) {
        // Messages make no sense before the browser is ready.
        Ok(_) | Err(RecvTimeoutError::Timeout) => Ok(()),
        Err(RecvTimeoutError::Disconnected) => Err(E_ABORT.into()),
    }
}

/// Brave, or Edge when Brave is not installed.
pub fn find_default() -> Result<PathBuf> {
    find("brave").or_else(|_| find("edge"))
}

pub fn find(name: &str) -> Result<PathBuf> {
    let relative = match name {
        "brave" => r"BraveSoftware\Brave-Browser\Application\brave.exe",
        "edge" => r"Microsoft\Edge\Application\msedge.exe",
        _ => return Err(Error::new(E_INVALIDARG, "--browser 必須是 brave 或 edge。")),
    };
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|folder| PathBuf::from(folder).join(relative))
        .find(|path| path.is_file())
        .ok_or_else(|| Error::new(E_FAIL, "找不到瀏覽器。請安裝 Brave 或 Edge。"))
}
