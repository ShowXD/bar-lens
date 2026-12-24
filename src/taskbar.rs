use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_INVALID_WINDOW_HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
    UIA_PaneControlTypeId,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect,
    IsWindowVisible, PostMessageW, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, Error, Result, w};

use crate::layout::{Rect, TaskbarGeometry};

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

pub struct TaskbarMonitor {
    pub remeasure: Sender<()>,
    pub changes: Receiver<Option<Taskbar>>,
}

/// Measures the primary taskbar on its own thread and posts `message` to `controller` on change.
pub fn monitor(controller: HWND, message: u32) -> TaskbarMonitor {
    let (remeasure, remeasure_requests) = channel();
    let (change_sender, changes) = channel();
    let controller = controller.0 as isize;
    std::thread::spawn(move || {
        if let Err(error) = run(controller, message, &remeasure_requests, &change_sender) {
            eprintln!("taskbar monitor stopped: {error}");
            let _ = change_sender.send(None);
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
    remeasure_requests: &Receiver<()>,
    changes: &Sender<Option<Taskbar>>,
) -> Result<()> {
    let _apartment = ComApartment::enter()?;
    // SAFETY: COM is initialized; the interfaces are dropped before `_apartment`.
    let (automation, obstacle_condition, cache) = unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let cache = automation.CreateCacheRequest()?;
        cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
        // Panes are containers spanning the taskbar. Anything else counts as an obstacle, so an
        // unknown element makes the widget hide instead of covering it.
        let obstacle_condition =
            automation.CreateNotCondition(&automation.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_PaneControlTypeId.0),
            )?)?;
        (automation, obstacle_condition, cache)
    };

    let mut last_reported = None;
    let mut last_landmarks = None;
    let mut pending_queries = 0;
    let mut polls_since_query = 0;
    loop {
        let current_landmarks = landmarks();
        // Without visible buttons there is nothing to measure. The last geometry stays valid,
        // because it is relative to the taskbar.
        let is_hidden = current_landmarks[0]
            .is_some_and(|(window, _)| matches!(is_on_monitor(HWND(window as *mut _)), Ok(false)));
        if last_landmarks.as_ref() != Some(&current_landmarks) {
            last_landmarks = Some(current_landmarks);
            pending_queries = QUERIES_AFTER_MOVEMENT;
        }
        polls_since_query += 1;
        if !is_hidden && (pending_queries > 0 || polls_since_query >= POLLS_BETWEEN_QUERIES) {
            pending_queries = pending_queries.saturating_sub(1);
            polls_since_query = 0;
            let current = match measure(&automation, &obstacle_condition, &cache) {
                Ok(taskbar) => Some(taskbar),
                Err(error) => {
                    if !matches!(last_reported, Some(None)) {
                        eprintln!("taskbar not measurable, hiding: {error}");
                    }
                    // A restarting Explorer creates the taskbar before its buttons.
                    pending_queries = pending_queries.max(1);
                    None
                }
            };
            if last_reported.as_ref() != Some(&current) {
                if changes.send(current.clone()).is_err() {
                    return Ok(());
                }
                notify(controller, message);
                last_reported = Some(current);
            }
        }
        match remeasure_requests.recv_timeout(POLL_INTERVAL) {
            Ok(()) => {
                last_reported = None;
                pending_queries = QUERIES_AFTER_MOVEMENT;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// Cheap signal that the layout changed: with centered icons the Start window moves whenever a
/// button is added or removed. Missing windows yield `None`, which also counts as a change.
fn landmarks() -> [Option<(isize, RECT)>; 3] {
    // SAFETY: Window lookups take static strings and tolerate stale parents.
    let windows = unsafe {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), None).ok();
        [
            taskbar,
            taskbar.and_then(|parent| FindWindowExW(Some(parent), None, w!("Start"), None).ok()),
            taskbar.and_then(|parent| {
                FindWindowExW(Some(parent), None, w!("TrayNotifyWnd"), None).ok()
            }),
        ]
    };
    windows.map(|window| {
        let window = window?;
        Some((window.0 as isize, window_rect(window).ok()?))
    })
}

pub fn window_rect(window: HWND) -> Result<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid output pointer.
    unsafe { GetWindowRect(window, &mut rect) }?;
    Ok(rect)
}

fn monitor_rect(taskbar: HWND) -> Result<Rect> {
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `monitor` is a valid output pointer with its size filled in.
    unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(taskbar, MONITOR_DEFAULTTOPRIMARY),
            &mut monitor,
        )
    }
    .ok()?;
    Ok(to_rect(monitor.rcMonitor))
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
fn is_opaque(window: HWND) -> bool {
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

fn measure(
    automation: &IUIAutomation,
    obstacle_condition: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
) -> Result<Taskbar> {
    // SAFETY: Window lookups take static strings; COM interfaces live on this thread.
    let (window, notification_area, dpi, elements) = unsafe {
        let window = FindWindowW(w!("Shell_TrayWnd"), None)?;
        let notification_area = FindWindowExW(Some(window), None, w!("TrayNotifyWnd"), None)?;
        let elements = automation.ElementFromHandle(window)?.FindAllBuildCache(
            TreeScope_Descendants,
            obstacle_condition,
            cache,
        )?;
        (window, notification_area, GetDpiForWindow(window), elements)
    };
    let bounds = window_rect(window)?;
    let notification_left = window_rect(notification_area)?.left - bounds.left;

    let mut obstacles = Vec::new();
    // SAFETY: The array and its elements were created on this thread with the bounds cached.
    unsafe {
        for index in 0..elements.Length()? {
            let rect = elements.GetElement(index)?.CachedBoundingRectangle()?;
            if rect.right > rect.left && rect.bottom > rect.top {
                obstacles.push(Rect {
                    left: rect.left - bounds.left,
                    top: rect.top - bounds.top,
                    right: rect.right - bounds.left,
                    bottom: rect.bottom - bounds.top,
                });
            }
        }
    }
    if obstacles.is_empty() {
        return Err(Error::new(
            windows::Win32::Foundation::E_FAIL,
            "no taskbar buttons found",
        ));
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
