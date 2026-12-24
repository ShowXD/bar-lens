//! `--probe-video <https URL>`: plays a page in a dedicated browser window outside the screen and
//! shows only its player on the taskbar. Left click expands or collapses it, right click stops.
//! It proves the approach; choosing videos and settings belong to Phase 2.

use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, E_INVALIDARG, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, ClientToScreen, GetStockObject, HBRUSH};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, PropertyConditionFlags_MatchSubstring, TreeScope_Descendants,
    UIA_ClassNamePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DispatchMessageW, EnumWindows, GWL_EXSTYLE, GetClassNameW, GetMessageW,
    GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOPMOST, IsWindow, IsWindowVisible,
    MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, BSTR, Error, PCWSTR, Result, w};

use crate::dwm_probe::{Thumbnail, client_area, create_window, taskbar_area};
use crate::layout::Rect;

const VIDEO_CLASS: PCWSTR = w!("BarLensVideo");
const TOGGLE_SIZE: u32 = WM_APP;
const REFRESH_INTERVAL_MILLISECONDS: u32 = 500;
const PLAYER_SEARCH_INTERVAL: Duration = Duration::from_secs(2);
const BROWSER_START_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSER_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Far outside any monitor arrangement. The window must stay unminimized to keep rendering.
const OFFSCREEN_LEFT: i32 = 20_000;
const BROWSER_WIDTH: i32 = 800;
const BROWSER_HEIGHT: i32 = 640;
const EXPANDED_WIDTH: i32 = 480;
const EXPANDED_HEIGHT: i32 = 270;
const EXPANDED_GAP: i32 = 12;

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
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: The handle is owned and closed once.
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            eprintln!("cannot close the browser job: {error}");
        }
    }
}

/// A browser process with its own temporary profile. Dropping it stops the browser and deletes
/// the profile.
struct Browser {
    process: Child,
    job: Option<Job>,
    profile: PathBuf,
    window: HWND,
}

impl Browser {
    fn start(executable: &PathBuf, url: &str, is_muted: bool) -> Result<Self> {
        let profile = std::env::temp_dir().join(format!("barlens-video-{}", std::process::id()));
        let mut command = Command::new(executable);
        command
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--window-size={BROWSER_WIDTH},{BROWSER_HEIGHT}"))
            .arg(format!("--window-position={OFFSCREEN_LEFT},0"))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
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
            profile,
            window: HWND::default(),
        };
        browser.job = Some(Job::containing(&browser.process)?);
        let start = Instant::now();
        while browser.window.is_invalid() {
            if browser.process.try_wait()?.is_some() {
                // An elevated Chromium restarts itself without elevation as another process.
                return Err(Error::new(
                    E_FAIL,
                    "the browser exited; run BarLens without administrator rights",
                ));
            }
            if start.elapsed() > BROWSER_START_TIMEOUT {
                return Err(Error::new(E_FAIL, "the browser window did not appear"));
            }
            std::thread::sleep(Duration::from_millis(20));
            browser.window = find_window(browser.process.id());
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
            let style = GetWindowLongPtrW(self.window, GWL_EXSTYLE);
            let style = style & !(WS_EX_APPWINDOW.0 as isize) | WS_EX_TOOLWINDOW.0 as isize;
            SetWindowLongPtrW(self.window, GWL_EXSTYLE, style);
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

    fn is_open(&self) -> bool {
        // SAFETY: IsWindow accepts any handle value.
        unsafe { IsWindow(Some(self.window)) }.as_bool()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if self.is_open() {
            // SAFETY: Posts a parameterless message to a window that may already be gone.
            let _ = unsafe { PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        let start = Instant::now();
        while matches!(self.process.try_wait(), Ok(None)) && start.elapsed() < BROWSER_EXIT_TIMEOUT
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.job = None;
        let _ = self.process.wait();
        // Child processes release their files shortly after the job ends.
        for _ in 0..20 {
            match std::fs::remove_dir_all(&self.profile) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => return,
            }
        }
        eprintln!(
            "cannot delete the temporary profile {}",
            self.profile.display()
        );
    }
}

fn find_window(process_id: u32) -> HWND {
    struct Search {
        process_id: u32,
        found: HWND,
    }
    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` points to the `Search` below, which outlives EnumWindows.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner = 0;
        let mut class = [0u16; 64];
        // SAFETY: Both output buffers are valid for the duration of the calls.
        let length = unsafe {
            GetWindowThreadProcessId(window, Some(&mut owner));
            GetClassNameW(window, &mut class)
        };
        let class = String::from_utf16_lossy(&class[..length.max(0) as usize]);
        // SAFETY: Accepts any handle value.
        let is_visible = unsafe { IsWindowVisible(window) }.as_bool();
        if owner == search.process_id && is_visible && class == "Chrome_WidgetWin_1" {
            search.found = window;
            return false.into();
        }
        true.into()
    }
    let mut search = Search {
        process_id,
        found: HWND::default(),
    };
    // SAFETY: The callback only uses `search` during this call. Stopping early reports an error.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found
}

/// Reports the player's screen rectangle whenever it changes. UI Automation can block, so it runs
/// on its own thread, which owns no windows.
fn watch_player(window: HWND) -> Receiver<Rect> {
    let (sender, receiver) = channel();
    let window = window.0 as isize;
    std::thread::spawn(move || {
        if let Err(error) = search_player(window, &sender) {
            eprintln!("player search stopped: {error}");
        }
    });
    receiver
}

fn search_player(window: isize, changes: &Sender<Rect>) -> Result<()> {
    // SAFETY: First COM call on this thread. The process ends with the probe, so COM is not
    // uninitialized separately; every interface stays on this thread.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        // Chromium exposes the CSS class list as the class name.
        let is_player = automation.CreatePropertyConditionEx(
            UIA_ClassNamePropertyId,
            &VARIANT::from(BSTR::from("html5-video-player")),
            PropertyConditionFlags_MatchSubstring,
        )?;
        let mut last = None;
        while IsWindow(Some(HWND(window as *mut _))).as_bool() {
            // Errors are expected while the page loads and when nothing matches yet.
            let bounds = automation
                .ElementFromHandle(HWND(window as *mut _))
                .and_then(|root| root.FindFirst(TreeScope_Descendants, &is_player))
                .and_then(|player| player.CurrentBoundingRectangle());
            if let Ok(bounds) = bounds
                && bounds.right > bounds.left
                && bounds.bottom > bounds.top
            {
                let bounds = Rect {
                    left: bounds.left,
                    top: bounds.top,
                    right: bounds.right,
                    bottom: bounds.bottom,
                };
                if last != Some(bounds) {
                    if changes.send(bounds).is_err() {
                        return Ok(());
                    }
                    last = Some(bounds);
                }
            }
            std::thread::sleep(PLAYER_SEARCH_INTERVAL);
        }
    }
    Ok(())
}

fn find_browser(name: &str) -> Result<PathBuf> {
    let relative = match name {
        "brave" => r"BraveSoftware\Brave-Browser\Application\brave.exe",
        "edge" => r"Microsoft\Edge\Application\msedge.exe",
        _ => return Err(Error::new(E_INVALIDARG, "--browser must be brave or edge")),
    };
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|folder| PathBuf::from(folder).join(relative))
        .find(|path| path.is_file())
        .ok_or_else(|| Error::new(E_FAIL, "the browser is not installed"))
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        // SAFETY: Runs on the thread that owns the window and its message loop.
        WM_LBUTTONUP => unsafe {
            let _ = PostMessageW(Some(window), TOGGLE_SIZE, WPARAM(0), LPARAM(0));
        },
        // SAFETY: As above.
        WM_RBUTTONUP | WM_CLOSE => unsafe {
            PostQuitMessage(0);
            return LRESULT(0);
        },
        _ => {}
    }
    // SAFETY: Forwards the unmodified arguments received from the system.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Cuts `area` around its center to the aspect ratio of `shape`. Pages may letterbox the video in
/// a player of another shape, and DWM would stretch that to fill the thumbnail.
fn cut_to_shape(area: RECT, shape: RECT) -> RECT {
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    let (shape_width, shape_height) = (shape.right - shape.left, shape.bottom - shape.top);
    if shape_width <= 0 || shape_height <= 0 {
        return area;
    }
    let kept_width = width.min(height * shape_width / shape_height);
    let kept_height = height.min(width * shape_height / shape_width);
    let left = area.left + (width - kept_width) / 2;
    let top = area.top + (height - kept_height) / 2;
    RECT {
        left,
        top,
        right: left + kept_width,
        bottom: top + kept_height,
    }
}

/// The part of the browser's client area to show, given the player's position on the screen.
fn source_area(browser: HWND, player: Rect) -> Result<RECT> {
    let mut origin = POINT::default();
    // SAFETY: `origin` is a valid in-out pointer.
    if !unsafe { ClientToScreen(browser, &mut origin) }.as_bool() {
        return Err(Error::new(E_FAIL, "the browser window is gone"));
    }
    let client = client_area(browser)?;
    Ok(RECT {
        left: (player.left - origin.x).max(0),
        top: (player.top - origin.y).max(0),
        right: (player.right - origin.x).min(client.right),
        bottom: (player.bottom - origin.y).min(client.bottom),
    })
}

fn expanded_area(taskbar: Rect) -> Rect {
    let bottom = taskbar.top - EXPANDED_GAP;
    Rect {
        left: taskbar.right - EXPANDED_WIDTH,
        top: bottom - EXPANDED_HEIGHT,
        right: taskbar.right,
        bottom,
    }
}

pub fn run(url: &str, browser: &str, is_muted: bool) -> Result<()> {
    if !url.starts_with("https://") {
        return Err(Error::new(
            E_INVALIDARG,
            "the video URL must start with https://",
        ));
    }
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        // SAFETY: Both calls take constants and return handles that need no cleanup.
        hInstance: unsafe { GetModuleHandleW(None)? }.into(),
        hbrBackground: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
        lpszClassName: VIDEO_CLASS,
        ..Default::default()
    };
    // SAFETY: The class name is static and the procedure matches the required signature.
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(Error::from_thread());
    }

    let (_, collapsed) = taskbar_area()?;
    let browser = Browser::start(&find_browser(browser)?, url, is_muted)?;
    let players = watch_player(browser.window);
    let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let window = create_window(VIDEO_CLASS, style, WS_POPUP, collapsed, None)?;
    let thumbnail = Thumbnail::register(window.0, browser.window)?;
    // SAFETY: The timer belongs to our window and has no callback.
    if unsafe { SetTimer(Some(window.0), 1, REFRESH_INTERVAL_MILLISECONDS, None) } == 0 {
        return Err(Error::from_thread());
    }

    let mut player = None;
    let mut is_expanded = false;
    let mut message = MSG::default();
    loop {
        // SAFETY: `message` is a valid output pointer.
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => return Ok(()),
            -1 => return Err(Error::from_thread()),
            _ => {}
        }
        let has_changed = match message.message {
            WM_TIMER if !browser.is_open() => {
                println!("browser closed");
                return Ok(());
            }
            WM_TIMER => {
                // The taskbar is topmost too and moves in front whenever it is used.
                // SAFETY: The window belongs to this thread.
                unsafe {
                    SetWindowPos(
                        window.0,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    )?;
                }
                let latest = players.try_iter().last();
                if let Some(latest) = latest {
                    println!("player at {latest:?}");
                    player = Some(latest);
                }
                latest.is_some()
            }
            TOGGLE_SIZE => {
                is_expanded = !is_expanded;
                let area = if is_expanded {
                    expanded_area(collapsed)
                } else {
                    collapsed
                };
                // SAFETY: The window belongs to this thread.
                unsafe {
                    SetWindowPos(
                        window.0,
                        Some(HWND_TOPMOST),
                        area.left,
                        area.top,
                        area.width(),
                        area.height(),
                        SWP_NOACTIVATE,
                    )?;
                }
                println!("expanded: {is_expanded}");
                true
            }
            // SAFETY: `message` was filled in by GetMessageW.
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
                false
            },
        };
        // Nothing is shown until the player is found, so the page around it never appears.
        if has_changed && let Some(player) = player {
            let shape = client_area(window.0)?;
            let source = cut_to_shape(source_area(browser.window, player)?, shape);
            thumbnail.show(shape, Some(source))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn trims_the_sides_of_a_wide_player() {
        let cut = cut_to_shape(area(0, 100, 800, 460), area(0, 0, 480, 270));
        assert_eq!(cut, area(80, 100, 720, 460));
    }

    #[test]
    fn trims_the_top_and_bottom_of_a_tall_player() {
        let cut = cut_to_shape(area(10, 0, 490, 470), area(0, 0, 480, 270));
        assert_eq!(cut, area(10, 100, 490, 370));
    }
}
