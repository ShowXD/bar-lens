use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use windows::Win32::Foundation::{E_FAIL, ERROR_INVALID_WINDOW_HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, EnumDisplayDevicesW, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId,
    UIA_ControlTypePropertyId, UIA_PaneControlTypeId,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EDD_GET_DEVICE_INTERFACE_NAME, EnumWindows, FindWindowExW, FindWindowW, GWL_EXSTYLE,
    GetWindowLongPtrW, GetWindowRect, IsWindowVisible, PostMessageW, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, Error, HSTRING, PCWSTR, Result, w};

use crate::layout::{Rect, TaskbarGeometry};

const PRIMARY_CLASS: PCWSTR = w!("Shell_TrayWnd");
const NOTIFICATION_AREA_CLASS: PCWSTR = w!("TrayNotifyWnd");
const CLOCK_CLASS_PREFIX: &str = "SystemTray.";

const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// UI Automation queries cost Explorer noticeable CPU time, so they run at most this many polls
/// apart unless `landmarks` moved.
const POLLS_BETWEEN_QUERIES: u32 = 5;
/// The poll after a movement queries again, because buttons may still be animating.
const QUERIES_AFTER_MOVEMENT: u32 = 2;

/// `window` is a raw handle because `HWND` cannot cross threads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taskbar {
    pub window: isize,
    pub geometry: TaskbarGeometry,
}

/// Where the widgets go. `None` stands for a taskbar whose geometry is not reliable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taskbars {
    pub chart: Option<Taskbar>,
    pub video: Option<Taskbar>,
}

/// The monitors for the chart and for the video. `None` is the primary one, which also stands in
/// for a monitor that does not exist.
pub type WantedMonitors = [Option<String>; 2];

/// A screen with a taskbar.
pub struct Screen {
    pub monitor: String,
    pub is_primary: bool,
    pub area: Rect,
}

pub struct TaskbarMonitor {
    /// Measures again, from now on the taskbars on these monitors.
    pub remeasure: Sender<WantedMonitors>,
    pub changes: Receiver<Taskbars>,
}

/// Measures the taskbars on its own thread and posts `message` to `controller` on change.
pub fn monitor(controller: HWND, message: u32) -> TaskbarMonitor {
    let (remeasure, remeasure_requests) = channel();
    let (change_sender, changes) = channel();
    let controller = controller.0 as isize;
    std::thread::spawn(move || {
        if let Err(error) = run(controller, message, &remeasure_requests, &change_sender) {
            eprintln!("taskbar monitor stopped: {error}");
            let _ = change_sender.send(Taskbars::default());
            notify(controller, message);
        }
    });
    TaskbarMonitor { remeasure, changes }
}

/// Keeps COM initialized on a worker thread that owns no windows.
pub struct ComApartment(());

impl ComApartment {
    pub fn enter() -> Result<Self> {
        // SAFETY: Balanced by Drop. Every caller is a thread that has not used COM before.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self(()))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: Only constructed after CoInitializeEx succeeded on this thread.
        unsafe { CoUninitialize() };
    }
}

pub fn notify(controller: isize, message: u32) {
    // SAFETY: Posting to a stale handle fails without side effects.
    let posted = unsafe {
        PostMessageW(
            Some(HWND(controller as *mut _)),
            message,
            WPARAM(0),
            LPARAM(0),
        )
    };
    // The controller is gone while BarLens quits.
    if let Err(error) = posted
        && error.code() != ERROR_INVALID_WINDOW_HANDLE.to_hresult()
    {
        eprintln!("cannot notify the UI thread: {error}");
    }
}

fn run(
    controller: isize,
    message: u32,
    remeasure_requests: &Receiver<WantedMonitors>,
    changes: &Sender<Taskbars>,
) -> Result<()> {
    let _apartment = ComApartment::enter()?;
    // Dropped before `_apartment`.
    let ruler = Ruler::new()?;
    let mut observers: HashMap<Option<isize>, Observer> = HashMap::new();
    let mut wanted_monitors = WantedMonitors::default();
    let mut last_reported = None;
    loop {
        // SAFETY: Takes static strings.
        let primary = unsafe { FindWindowW(PRIMARY_CLASS, None) }.ok();
        let windows = wanted_monitors.each_ref().map(|wanted| {
            let chosen = wanted.as_ref().and_then(|wanted| {
                secondary_taskbars()
                    .find(|window| monitor_name(*window).is_ok_and(|name| name == *wanted))
            });
            chosen.or(primary).map(|window| window.0 as isize)
        });
        observers.retain(|window, _| windows.contains(window));
        for window in windows {
            observers.entry(window).or_default();
        }
        for (window, observer) in &mut observers {
            observer.observe(window.map(|window| HWND(window as _)), &ruler);
        }
        let [chart, video] = windows.map(|window| observers[&window].measured.clone());
        let current = Taskbars { chart, video };
        if last_reported.as_ref() != Some(&current) {
            if changes.send(current.clone()).is_err() {
                return Ok(());
            }
            notify(controller, message);
            last_reported = Some(current);
        }
        match remeasure_requests.recv_timeout(POLL_INTERVAL) {
            Ok(wanted) => {
                wanted_monitors = wanted;
                last_reported = None;
                for observer in observers.values_mut() {
                    observer.pending_queries = QUERIES_AFTER_MOVEMENT;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// Decides when a taskbar needs another query and keeps the latest result.
#[derive(Default)]
struct Observer {
    landmarks: Option<[Option<(isize, RECT)>; 3]>,
    pending_queries: u32,
    polls_since_query: u32,
    has_failed: bool,
    measured: Option<Taskbar>,
}

impl Observer {
    fn observe(&mut self, taskbar: Option<HWND>, ruler: &Ruler) {
        let landmarks = Some(landmarks(taskbar));
        if self.landmarks != landmarks {
            self.landmarks = landmarks;
            self.pending_queries = QUERIES_AFTER_MOVEMENT;
        }
        self.polls_since_query += 1;
        // Without visible buttons there is nothing to measure. The last geometry stays valid,
        // because it is relative to the taskbar.
        let is_hidden = taskbar.is_some_and(|window| matches!(is_on_monitor(window), Ok(false)));
        if is_hidden
            || (self.pending_queries == 0 && self.polls_since_query < POLLS_BETWEEN_QUERIES)
        {
            return;
        }
        self.pending_queries = self.pending_queries.saturating_sub(1);
        self.polls_since_query = 0;
        let outcome = taskbar
            .ok_or_else(|| Error::new(E_FAIL, "no taskbar found"))
            .and_then(|window| ruler.measure(window));
        self.measured = match outcome {
            Ok(taskbar) => {
                self.has_failed = false;
                Some(taskbar)
            }
            Err(error) => {
                if !self.has_failed {
                    eprintln!("taskbar not measurable, hiding: {error}");
                }
                self.has_failed = true;
                // A restarting Explorer creates the taskbar before its buttons.
                self.pending_queries = self.pending_queries.max(1);
                None
            }
        };
    }
}

/// Cheap signal that the layout changed: with centered icons the Start window moves whenever a
/// button is added or removed. Missing windows yield `None`, which also counts as a change.
fn landmarks(taskbar: Option<HWND>) -> [Option<(isize, RECT)>; 3] {
    let child = |class| {
        // SAFETY: Takes static strings and tolerates a stale parent.
        unsafe { FindWindowExW(Some(taskbar?), None, class, None) }.ok()
    };
    [taskbar, child(w!("Start")), child(NOTIFICATION_AREA_CLASS)].map(|window| {
        let window = window?;
        Some((window.0 as isize, window_rect(window).ok()?))
    })
}

fn secondary_taskbars() -> impl Iterator<Item = HWND> {
    let next = |previous: Option<HWND>| {
        // SAFETY: Takes static strings. A stale previous window ends the search.
        unsafe { FindWindowExW(None, previous, w!("Shell_SecondaryTrayWnd"), None) }.ok()
    };
    std::iter::successors(next(None), move |previous| next(Some(*previous)))
}

/// The screens that have a taskbar.
pub fn screens() -> Vec<Screen> {
    // SAFETY: Takes static strings.
    let primary = unsafe { FindWindowW(PRIMARY_CLASS, None) }.ok();
    primary
        .into_iter()
        .chain(secondary_taskbars())
        .filter_map(|window| {
            Some(Screen {
                monitor: monitor_name(window).ok()?,
                is_primary: Some(window) == primary,
                area: monitor_rect(window).ok()?,
            })
        })
        .collect()
}

pub fn window_rect(window: HWND) -> Result<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid output pointer.
    unsafe { GetWindowRect(window, &mut rect) }?;
    Ok(rect)
}

fn monitor_info(taskbar: HWND) -> Result<MONITORINFOEXW> {
    let mut monitor = MONITORINFOEXW::default();
    monitor.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `monitor` is a valid output pointer whose size says that it is the extended variant.
    unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(taskbar, MONITOR_DEFAULTTOPRIMARY),
            (&raw mut monitor).cast::<MONITORINFO>(),
        )
    }
    .ok()?;
    Ok(monitor)
}

fn monitor_rect(taskbar: HWND) -> Result<Rect> {
    Ok(to_rect(monitor_info(taskbar)?.monitorInfo.rcMonitor))
}

/// Identifies the monitor at its connector. Unlike `DISPLAY1`, it stays the same when other
/// monitors come and go.
fn monitor_name(taskbar: HWND) -> Result<String> {
    let adapter = monitor_info(taskbar)?.szDevice;
    let mut monitor = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    // SAFETY: Windows terminated `adapter`; `monitor` is an output pointer with its size filled in.
    unsafe {
        EnumDisplayDevicesW(
            PCWSTR(adapter.as_ptr()),
            0,
            &mut monitor,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
    }
    .ok()?;
    Ok(HSTRING::from_wide(&monitor.DeviceID)
        .to_string_lossy()
        .trim_end_matches('\0')
        .into())
}

/// An automatically hidden taskbar leaves only a few pixels on its monitor.
fn is_on_monitor(taskbar: HWND) -> Result<bool> {
    Ok(monitor_rect(taskbar)?.contains(&to_rect(window_rect(taskbar)?)))
}

/// Whether the user can see the taskbar: it has not slid off its monitor, and no window in front
/// of it covers the monitor. Maximized windows leave the taskbar free or stay behind it.
pub fn is_exposed(taskbar: HWND) -> Result<bool> {
    struct Search {
        taskbar: HWND,
        monitor: Rect,
        is_covered: bool,
    }
    /// Windows arrive from front to back, so the search ends at the taskbar.
    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` points to the `Search` below, which outlives EnumWindows.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        if window == search.taskbar {
            return false.into();
        }
        search.is_covered = window_rect(window)
            .is_ok_and(|rect| to_rect(rect).contains(&search.monitor))
            && is_opaque(window);
        (!search.is_covered).into()
    }

    if !is_on_monitor(taskbar)? {
        return Ok(false);
    }
    let mut search = Search {
        taskbar,
        monitor: monitor_rect(taskbar)?,
        is_covered: false,
    };
    // SAFETY: The callback only uses `search` during this call. Stopping early reports an error.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    Ok(!search.is_covered)
}

/// Excludes windows nobody sees: hidden ones, cloaked ones of suspended apps or other desktops,
/// and click-through layers such as performance overlays.
pub fn is_opaque(window: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `cloaked` matches the attribute's type and size; the handle may be stale.
    unsafe {
        let _ = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        IsWindowVisible(window).as_bool() && cloaked == 0 && style & WS_EX_TRANSPARENT.0 == 0
    }
}

fn to_rect(rect: RECT) -> Rect {
    Rect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

/// Reads the buttons of taskbars through UI Automation.
struct Ruler {
    automation: IUIAutomation,
    obstacle_condition: IUIAutomationCondition,
    cache: IUIAutomationCacheRequest,
}

impl Ruler {
    fn new() -> Result<Self> {
        // SAFETY: The caller initialized COM on this thread.
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let cache = automation.CreateCacheRequest()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            cache.AddProperty(UIA_ClassNamePropertyId)?;
            // Panes are containers spanning the taskbar. Anything else counts as an obstacle, so
            // an unknown element makes the widget hide instead of covering it.
            let obstacle_condition =
                automation.CreateNotCondition(&automation.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(UIA_PaneControlTypeId.0),
                )?)?;
            Ok(Self {
                automation,
                obstacle_condition,
                cache,
            })
        }
    }

    fn measure(&self, window: HWND) -> Result<Taskbar> {
        let bounds = window_rect(window)?;
        // SAFETY: Takes static strings and tolerates a stale parent.
        let notification_area =
            unsafe { FindWindowExW(Some(window), None, NOTIFICATION_AREA_CLASS, None) };
        // Only the primary taskbar has this window. The others show at most a clock, whose class
        // tells it apart. If that name ever changes, the clock counts as an obstacle at the end of
        // the taskbar, and the video hides.
        let mut notification_left = match notification_area {
            Ok(area) => window_rect(area)?.left - bounds.left,
            Err(_) => bounds.right - bounds.left,
        };
        let mut obstacles = Vec::new();
        // SAFETY: The interfaces belong to this thread, and the properties read are cached.
        let dpi = unsafe {
            let elements = self
                .automation
                .ElementFromHandle(window)?
                .FindAllBuildCache(TreeScope_Descendants, &self.obstacle_condition, &self.cache)?;
            for index in 0..elements.Length()? {
                let element = elements.GetElement(index)?;
                let rect = element.CachedBoundingRectangle()?;
                if rect.right <= rect.left || rect.bottom <= rect.top {
                    continue;
                }
                let obstacle = Rect {
                    left: rect.left - bounds.left,
                    top: rect.top - bounds.top,
                    right: rect.right - bounds.left,
                    bottom: rect.bottom - bounds.top,
                };
                if notification_area.is_err()
                    && String::from_utf16_lossy(&element.CachedClassName()?)
                        .starts_with(CLOCK_CLASS_PREFIX)
                {
                    notification_left = notification_left.min(obstacle.left);
                }
                obstacles.push(obstacle);
            }
            GetDpiForWindow(window)
        };
        if obstacles.is_empty() {
            return Err(Error::new(E_FAIL, "no taskbar buttons found"));
        }
        Ok(Taskbar {
            window: window.0 as isize,
            geometry: TaskbarGeometry {
                height: bounds.bottom - bounds.top,
                dpi,
                notification_left,
                obstacles,
            },
        })
    }
}
