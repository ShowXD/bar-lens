//! Plays a page in a dedicated browser window outside the screen and reports where its player is.
//! Starting and stopping the browser takes seconds, so all of it runs on a worker thread.

use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, E_ABORT, E_FAIL, E_INVALIDARG, HANDLE, HWND, LPARAM, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, PropertyConditionFlags_MatchSubstring,
    TreeScope_Descendants, UIA_ClassNamePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, LSFW_LOCK, LSFW_UNLOCK, LockSetForegroundWindow, PostMessageW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WM_CLOSE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, BSTR, Error, PCWSTR, Result};

use crate::layout::Rect;
use crate::overlay::client_area;
use crate::taskbar::{ComApartment, notify};
use crate::tray;

const PLAYER_SEARCH_INTERVAL: Duration = Duration::from_secs(2);
const PLAYER_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
const BROWSER_START_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSER_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Far outside any monitor arrangement. The window must stay unminimized to keep rendering.
const OFFSCREEN_LEFT: i32 = 20_000;
const BROWSER_WIDTH: i32 = 800;
const BROWSER_HEIGHT: i32 = 640;

/// Hosts whose pages contain the player that `find_player` looks for.
const YOUTUBE_HOSTS: [&str; 5] = [
    "www.youtube.com",
    "youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
];

pub struct VideoRequest {
    /// `None` plays the link on the clipboard.
    pub url: Option<String>,
    /// `None` uses Brave, or Edge when Brave is not installed.
    pub browser: Option<String>,
    pub is_muted: bool,
}

/// Returns `text` without surrounding whitespace if it is a link to YouTube.
fn video_url(text: &str) -> Option<&str> {
    let url = text.trim();
    let host = url
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    let is_single_link = !url.contains(|c: char| c.is_whitespace() || c.is_control());
    (YOUTUBE_HOSTS.contains(&host) && is_single_link).then_some(url)
}

/// `window` is a raw handle because `HWND` cannot cross threads. `area` is the part of its client
/// area that shows the player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoSource {
    pub window: isize,
    pub area: Rect,
}

pub enum VideoEvent {
    Player(VideoSource),
    /// The reason, worded for the user.
    Failed(String),
}

pub struct Video {
    /// Dropping it asks the worker to stop.
    stop: Option<Sender<()>>,
    /// Disconnected once the video has ended.
    pub events: Receiver<VideoEvent>,
    worker: Option<JoinHandle<()>>,
}

impl Video {
    /// Plays the video after `previous` has closed, and posts `message` to `controller` for every
    /// event and when the video ends.
    pub fn play(
        request: VideoRequest,
        previous: Option<Self>,
        controller: HWND,
        message: u32,
    ) -> Self {
        let (stop, stop_requests) = channel();
        let (event_sender, events) = channel();
        let controller = controller.0 as isize;
        let worker = std::thread::spawn(move || {
            drop(previous);
            let report = |event| {
                // The UI thread stops listening before it stops the worker.
                let _ = event_sender.send(event);
                notify(controller, message);
            };
            match play(&request, &stop_requests, |source| {
                report(VideoEvent::Player(source));
            }) {
                Err(error) if error.code() != E_ABORT => {
                    eprintln!("video stopped: {error}");
                    report(VideoEvent::Failed(error.message()));
                }
                _ => println!("video closed"),
            }
            drop(event_sender);
            notify(controller, message);
        });
        Self {
            stop: Some(stop),
            events,
            worker: Some(worker),
        }
    }

    /// Asks the browser to close without waiting for it.
    pub fn stop(&mut self) {
        self.stop = None;
    }

    pub fn is_stopping(&self) -> bool {
        self.stop.is_none()
    }
}

/// Waits for the browser to close, which can take seconds. Without this its temporary profile
/// would stay behind.
impl Drop for Video {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("the video thread panicked");
        }
    }
}

/// Waits for `duration` and fails with `E_ABORT` when the video should stop.
fn pause(stop_requests: &Receiver<()>, duration: Duration) -> Result<()> {
    match stop_requests.recv_timeout(duration) {
        Err(RecvTimeoutError::Timeout) => Ok(()),
        _ => Err(E_ABORT.into()),
    }
}

fn play(
    request: &VideoRequest,
    stop_requests: &Receiver<()>,
    report: impl Fn(VideoSource),
) -> Result<()> {
    let clipboard = match &request.url {
        Some(_) => None,
        None => tray::clipboard_text()?,
    };
    let text = request.url.as_deref().or(clipboard.as_deref());
    let url = text
        .and_then(video_url)
        .ok_or_else(|| Error::new(E_INVALIDARG, "找不到 YouTube 影片網址。請先複製影片網址。"))?;
    let _apartment = ComApartment::enter()?;
    // Released once the player is found, because the browser is ready by then.
    let mut focus_lock = FocusLock::acquire();
    let browser = Browser::start(url, request, stop_requests)?;
    // SAFETY: COM is initialized; the interfaces are dropped before `_apartment`.
    let (automation, is_player) = unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        // Chromium exposes the CSS class list as the class name.
        let is_player = automation.CreatePropertyConditionEx(
            UIA_ClassNamePropertyId,
            &VARIANT::from(BSTR::from("html5-video-player")),
            PropertyConditionFlags_MatchSubstring,
        )?;
        (automation, is_player)
    };
    let start = Instant::now();
    let mut last = None;
    while browser.is_open() {
        // Errors are expected while the page loads and when nothing matches yet.
        if let Ok(area) = find_player(browser.window, &automation, &is_player)
            && area.width() > 0
            && area.height() > 0
            && last != Some(area)
        {
            println!("player at {area:?}");
            report(VideoSource {
                window: browser.window.0 as isize,
                area,
            });
            last = Some(area);
            drop(focus_lock.take());
        }
        // Without a picture the user could neither see nor close the video.
        if last.is_none() && start.elapsed() > PLAYER_SEARCH_TIMEOUT {
            return Err(Error::new(E_FAIL, "網頁上找不到影片播放器。"));
        }
        pause(stop_requests, PLAYER_SEARCH_INTERVAL)?;
    }
    Err(Error::new(E_FAIL, "影片瀏覽器已被關閉。"))
}

/// Keeps the browser from taking the keyboard focus when it starts. Otherwise the user would type
/// into a window nobody can see. Windows lifts the lock by itself when the user switches windows.
struct FocusLock;

impl FocusLock {
    fn acquire() -> Option<Self> {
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

/// The visible part of the player, relative to the browser's client area.
fn find_player(
    browser: HWND,
    automation: &IUIAutomation,
    is_player: &IUIAutomationCondition,
) -> Result<Rect> {
    let mut origin = POINT::default();
    // SAFETY: The interfaces belong to this thread and `origin` is a valid in-out pointer.
    let player = unsafe {
        let player = automation
            .ElementFromHandle(browser)?
            .FindFirst(TreeScope_Descendants, is_player)?
            .CurrentBoundingRectangle()?;
        ClientToScreen(browser, &mut origin).ok()?;
        player
    };
    let client = client_area(browser)?;
    Ok(Rect {
        left: (player.left - origin.x).max(0),
        top: (player.top - origin.y).max(0),
        right: (player.right - origin.x).min(client.right),
        bottom: (player.bottom - origin.y).min(client.bottom),
    })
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
    fn start(url: &str, request: &VideoRequest, stop_requests: &Receiver<()>) -> Result<Self> {
        let profile = std::env::temp_dir().join(format!("barlens-video-{}", std::process::id()));
        let executable = match &request.browser {
            Some(name) => find_browser(name)?,
            None => find_browser("brave").or_else(|_| find_browser("edge"))?,
        };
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
        if request.is_muted {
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
                    "瀏覽器已自行結束。請不要以系統管理員身分執行 BarLens。",
                ));
            }
            if start.elapsed() > BROWSER_START_TIMEOUT {
                return Err(Error::new(E_FAIL, "瀏覽器沒有開啟視窗。"));
            }
            pause(stop_requests, Duration::from_millis(20))?;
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

fn find_browser(name: &str) -> Result<PathBuf> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_youtube_links() {
        for url in [
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
            "https://youtu.be/aqz-KE-bpKQ?t=5",
        ] {
            assert_eq!(video_url(&format!(" {url}\r\n")), Some(url));
        }
    }

    #[test]
    fn rejects_everything_else_on_the_clipboard() {
        for text in [
            "",
            "some text",
            "http://www.youtube.com/watch?v=1",
            "https://example.com/?u=https://www.youtube.com/watch",
            "https://www.youtube.com@example.com/watch",
            "https://www.youtube.com.example.com/watch",
            "https://youtu.be/1 --load-extension=C:/x",
            "https://youtu.be/1\nhttps://youtu.be/2",
        ] {
            assert_eq!(video_url(text), None, "{text}");
        }
    }
}
