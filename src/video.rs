//! Plays a page in a dedicated browser window outside the screen and reports where its player is.
//! Starting and stopping the browser takes seconds, so all of it runs on a worker thread.

use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, E_ABORT, E_FAIL, E_INVALIDARG, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, LSFW_LOCK, LSFW_UNLOCK,
    LockSetForegroundWindow, PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Error, PCWSTR, Result};

use crate::follow::{Change, Follower, TabId, Takeover, find_original};
use crate::layout::Rect;
use crate::media::{MediaControl, MediaSession};
use crate::player::Player;
use crate::taskbar::{ComApartment, notify};
use crate::tray;
use crate::youtube;

const STEP_INTERVAL: Duration = Duration::from_millis(500);
const COMMAND_DELAY: Duration = Duration::from_millis(200);
const PLAYER_SEARCH_INTERVAL: Duration = Duration::from_secs(2);
const PLAYER_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
const BROWSER_START_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSER_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Far outside any monitor arrangement. The window must stay unminimized to keep rendering.
const OFFSCREEN_LEFT: i32 = 20_000;
const BROWSER_WIDTH: i32 = 800;
const BROWSER_HEIGHT: i32 = 640;

pub enum VideoChoice {
    Link(String),
    Clipboard,
    /// Continue the video in the user's browser and pause it there.
    TakeOver,
    /// Repeat without sound what this tab of the user's browser shows.
    Follow(TabId),
    /// Play nothing, but open the video browser so that the user can sign in and add extensions.
    SetUp,
}

pub struct VideoRequest {
    pub choice: VideoChoice,
    /// `None` uses Brave, or Edge when Brave is not installed.
    pub browser: Option<String>,
    pub is_muted: bool,
}

/// `window` is a raw handle because `HWND` cannot cross threads. `area` is the part of its client
/// area that shows the player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoSource {
    pub window: isize,
    pub area: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCommand {
    TogglePlaying,
    ToggleMute,
    /// From 0 to 100.
    SetVolume(u8),
    /// In thousandths of the video.
    Seek(u16),
}

/// What the buttons for the video show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoControls {
    pub is_playing: bool,
    /// BarLens plays no sound itself while it follows the user's browser.
    pub has_sound: bool,
    /// From 0 to 100, where 0 also means muted. `None` without sound or while it is unknown.
    pub volume: Option<u8>,
    /// In thousandths of the video. `None` for live streams.
    pub progress: Option<u16>,
}

pub enum VideoEvent {
    Controls(VideoControls),
    Player(VideoSource),
    /// The browser closes, and another one will show the next video.
    Loading,
    FollowingEnded,
    /// The reason, worded for the user.
    Failed(String),
}

pub struct Video {
    /// Dropping it asks the worker to stop.
    commands: Option<Sender<VideoCommand>>,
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
        let (command_sender, commands) = channel();
        let (event_sender, events) = channel();
        let controller = controller.0 as isize;
        let worker = std::thread::spawn(move || {
            drop(previous);
            let report = |event| {
                // The UI thread stops listening before it stops the worker.
                let _ = event_sender.send(event);
                notify(controller, message);
            };
            match play(&request, &commands, report) {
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
            commands: Some(command_sender),
            events,
            worker: Some(worker),
        }
    }

    /// Asks the browser to close without waiting for it.
    pub fn stop(&mut self) {
        self.commands = None;
    }

    pub fn send(&self, command: VideoCommand) {
        if let Some(commands) = &self.commands {
            // Fails when the video has just ended, which its events report.
            let _ = commands.send(command);
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.commands.is_none()
    }
}

/// Waits for the browser to close, which can take seconds. Without this it could not save its
/// profile, for example a new sign-in.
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
fn pause(commands: &Receiver<VideoCommand>, duration: Duration) -> Result<()> {
    match commands.recv_timeout(duration) {
        // Commands make no sense before the video is there.
        Ok(_) | Err(RecvTimeoutError::Timeout) => Ok(()),
        Err(RecvTimeoutError::Disconnected) => Err(E_ABORT.into()),
    }
}

/// How the video relates to the one in the user's browser.
enum Relation {
    Independent,
    Takeover(Takeover),
    Following(Follower),
}

fn play(
    request: &VideoRequest,
    commands: &Receiver<VideoCommand>,
    report: impl Fn(VideoEvent),
) -> Result<()> {
    let executable = match &request.browser {
        Some(name) => find_browser(name)?,
        None => find_browser("brave").or_else(|_| find_browser("edge"))?,
    };
    let profile = profile_of(&executable)?;
    if matches!(request.choice, VideoChoice::SetUp) {
        // An open window with this profile gets the request, so a used profile is fine here.
        let _ = wait_until_unused(&profile, commands)?;
        browser_command(&executable, &profile)
            .args(["--new-window", "https://www.youtube.com/"])
            .spawn()?;
        return Ok(());
    }
    let _apartment = ComApartment::enter()?;
    // SAFETY: COM is initialized; the interfaces are dropped before `_apartment`.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }?;
    let media = MediaControl::new()?;
    let (mut link, mut relation) = match &request.choice {
        VideoChoice::Follow(tab) => {
            let (follower, video, position) = Follower::new(&automation, &media, tab)?;
            (
                youtube::link_at(&video, position),
                Relation::Following(follower),
            )
        }
        VideoChoice::TakeOver => {
            let original = find_original(&automation, &media)?;
            (
                youtube::link_at(&original.video, original.position),
                Relation::Takeover(Takeover::default()),
            )
        }
        VideoChoice::Link(text) => (youtube_link(Some(text))?, Relation::Independent),
        VideoChoice::Clipboard | VideoChoice::SetUp => {
            let text = tray::clipboard_text()?;
            (youtube_link(text.as_deref())?, Relation::Independent)
        }
    };
    loop {
        // The user's browser already plays the sound of a followed video.
        let is_muted = request.is_muted || matches!(relation, Relation::Following(_));
        // Released once the player is found, because the browser is ready by then.
        let focus_lock = FocusLock::acquire();
        let browser = Browser::start(&executable, &profile, &link, is_muted, commands)?;
        let next = show(
            &browser,
            focus_lock,
            &automation,
            &media,
            &mut relation,
            commands,
            &report,
        )?;
        match next {
            Some(next) => {
                report(VideoEvent::Loading);
                link = next;
            }
            None => return Ok(()),
        }
    }
}

fn youtube_link(text: Option<&str>) -> Result<String> {
    text.and_then(youtube::link)
        .map(Into::into)
        .ok_or_else(|| Error::new(E_INVALIDARG, "找不到 YouTube 影片網址。請先複製影片網址。"))
}

/// Shows the video until another one should be played, and returns the link to that one.
fn show(
    browser: &Browser,
    mut focus_lock: Option<FocusLock>,
    automation: &IUIAutomation,
    media: &MediaControl,
    relation: &mut Relation,
    commands: &Receiver<VideoCommand>,
    report: impl Fn(VideoEvent),
) -> Result<Option<String>> {
    let player = Player::new(browser.window, automation)?;
    let mut is_at_live_edge = false;
    let mut has_sound = false;
    let mut volume = None;
    let mut last_controls = None;
    let start = Instant::now();
    let mut last = None;
    let mut last_search: Option<Instant> = None;
    while browser.is_open() {
        if last_search.is_none_or(|search| search.elapsed() >= PLAYER_SEARCH_INTERVAL) {
            last_search = Some(Instant::now());
            // Errors are expected while the page loads and when nothing matches yet.
            if let Ok(area) = player.area()
                && area.width() > 0
                && area.height() > 0
                && last != Some(area)
            {
                println!("player at {area:?}");
                report(VideoEvent::Player(VideoSource {
                    window: browser.window.0 as isize,
                    area,
                }));
                last = Some(area);
                drop(focus_lock.take());
            }
            // Signed-in users can get a live stream from its beginning. Once is enough, because
            // the user may fall behind on purpose later.
            if last.is_some() && !is_at_live_edge && is_own_video_live(media) {
                // The button is missing until the page has loaded.
                is_at_live_edge = player.go_to_live_edge().unwrap_or(false);
            }
            volume = player.volume().ok().filter(|_| !browser.is_muted);
            // YouTube remembers that the last video was muted. A video that starts without sound
            // is missing from Windows' media controls, so BarLens could not control it.
            if !has_sound && let Some(current) = volume {
                has_sound = true;
                if current == 0 {
                    if let Err(error) = player.toggle_mute() {
                        eprintln!("cannot turn the sound on: {error}");
                    }
                    volume = None;
                    last_search = None;
                }
            }
        }
        // Without a picture the user could neither see nor close the video.
        if last.is_none() && start.elapsed() > PLAYER_SEARCH_TIMEOUT {
            return Err(Error::new(E_FAIL, "網頁上找不到影片播放器。"));
        }
        if last.is_some() {
            // A command can fail while a page changes, so the next round tries again.
            match step(relation, automation, media, browser.window) {
                Ok(Change::None) => {}
                Ok(Change::Video { video, position }) => {
                    println!("following another video");
                    return Ok(Some(youtube::link_at(&video, position)));
                }
                Ok(Change::Closed { position }) => {
                    println!("the followed video was closed");
                    let next = match (&relation, position) {
                        (Relation::Following(follower), Some(position)) => follower
                            .video()
                            .map(|video| youtube::link_at(video, position)),
                        _ => None,
                    };
                    *relation = Relation::Independent;
                    report(VideoEvent::FollowingEnded);
                    // Starting again is the only way to turn the sound on.
                    return Ok(next);
                }
                Err(error) => eprintln!("cannot follow the browser: {error}"),
            }
        }
        if last.is_some() {
            let state = controlled_session(relation, media)
                .and_then(|session| session.map(|session| session.state()).transpose());
            let state = state.ok().flatten();
            let controls = VideoControls {
                is_playing: state.is_some_and(|state| state.is_playing),
                has_sound: !browser.is_muted,
                volume,
                progress: state
                    .filter(|state| !state.is_live())
                    .map(|state| (state.position / state.end * 1000.0).clamp(0.0, 1000.0) as u16),
            };
            if last_controls != Some(controls) {
                last_controls = Some(controls);
                report(VideoEvent::Controls(controls));
            }
        }
        match commands.recv_timeout(STEP_INTERVAL) {
            Ok(command) => {
                if let Err(error) = execute(command, &player, relation, media) {
                    eprintln!("cannot control the video: {error}");
                }
                // The page needs a moment before it reports the new state. Not `pause`, which would
                // lose the next command.
                std::thread::sleep(COMMAND_DELAY);
                last_search = None;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(E_ABORT.into()),
        }
    }
    Err(Error::new(E_FAIL, "影片瀏覽器已被關閉。"))
}

/// A followed video repeats what the user's browser does, so that one has to be paused.
fn controlled_session(relation: &Relation, media: &MediaControl) -> Result<Option<MediaSession>> {
    match relation {
        Relation::Following(_) => media.user_session(),
        _ => media.own_session(),
    }
}

fn execute(
    command: VideoCommand,
    player: &Player,
    relation: &Relation,
    media: &MediaControl,
) -> Result<()> {
    match command {
        VideoCommand::TogglePlaying => {
            let session = controlled_session(relation, media)?
                .ok_or_else(|| Error::new(E_FAIL, "nothing is playing"))?;
            session.set_playing(!session.state()?.is_playing)
        }
        VideoCommand::ToggleMute => player.toggle_mute(),
        VideoCommand::SetVolume(volume) => player.set_volume(volume),
        VideoCommand::Seek(progress) => {
            let session = controlled_session(relation, media)?
                .ok_or_else(|| Error::new(E_FAIL, "nothing is playing"))?;
            session.seek(session.state()?.end * f64::from(progress) / 1000.0)
        }
    }
}

fn is_own_video_live(media: &MediaControl) -> bool {
    matches!(media.own_session(), Ok(Some(own)) if own.state().is_ok_and(|state| state.is_live()))
}

fn step(
    relation: &mut Relation,
    automation: &IUIAutomation,
    media: &MediaControl,
    window: HWND,
) -> Result<Change> {
    match relation {
        Relation::Independent => {}
        Relation::Takeover(takeover) => {
            if takeover.step(media)? {
                println!("took over the browser's video");
                *relation = Relation::Independent;
            }
        }
        Relation::Following(follower) => {
            let mut title = [0u16; 512];
            // SAFETY: The buffer is valid. GetWindowTextW reads a stored copy, so it does not wait.
            let length = unsafe { GetWindowTextW(window, &mut title) };
            let title = String::from_utf16_lossy(&title[..length.max(0) as usize]);
            return follower.step(automation, media, &title);
        }
    }
    Ok(Change::None)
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

/// A browser process with the profile of BarLens. Dropping it stops the browser.
struct Browser {
    process: Child,
    job: Option<Job>,
    window: HWND,
    is_muted: bool,
}

impl Browser {
    fn start(
        executable: &Path,
        profile: &Path,
        url: &str,
        is_muted: bool,
        commands: &Receiver<VideoCommand>,
    ) -> Result<Self> {
        // Otherwise the browser that uses it would show the video in an ordinary window.
        if !wait_until_unused(profile, commands)? {
            return Err(Error::new(
                E_FAIL,
                "影片瀏覽器的設定視窗還開著。請先關閉它，再播放影片。",
            ));
        }
        let mut command = browser_command(executable, profile);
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
            if start.elapsed() > BROWSER_START_TIMEOUT {
                return Err(Error::new(E_FAIL, "瀏覽器沒有開啟視窗。"));
            }
            pause(commands, Duration::from_millis(20))?;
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

/// The folder that keeps the sign-in and the extensions. `crate::media` recognizes the browser of
/// BarLens by this name. Brave and Edge cannot share a profile.
fn profile_of(executable: &Path) -> Result<PathBuf> {
    let folder = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| Error::new(E_FAIL, "找不到使用者的資料夾。"))?;
    let browser = executable.file_stem().unwrap_or_default();
    Ok(PathBuf::from(folder)
        .join("BarLens")
        .join(format!("barlens-video-{}", browser.display())))
}

fn browser_command(executable: &Path, profile: &Path) -> Command {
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
fn wait_until_unused(profile: &Path, commands: &Receiver<VideoCommand>) -> Result<bool> {
    let start = Instant::now();
    // Chromium keeps this file open while it runs, and Windows deletes it afterwards.
    while profile.join("lockfile").exists() {
        if start.elapsed() > BROWSER_EXIT_TIMEOUT {
            return Ok(false);
        }
        pause(commands, Duration::from_millis(50))?;
    }
    Ok(true)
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
