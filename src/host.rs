use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_PARENT, GWL_STYLE,
    GetAncestor, GetMessageW, HWND_TOP, IsWindow, KillTimer, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetParent,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_CLOSE,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Result, w};

use crate::layout::{self, Rect};
use crate::platform;
use crate::render::{Appearance, Renderer};
use crate::taskbar::{self, Taskbar, TaskbarMonitor};
use crate::watchdog;

pub const CONTROLLER_CLASS: PCWSTR = w!("BarLensController");
const WIDGET_CLASS: PCWSTR = w!("BarLensWidget");

// Window procedures only post these. Handling them in the message loop keeps all state out of
// reentrant window procedures, because SetParent and SetWindowPos can dispatch sent messages.
const TASKBAR_CHANGED: u32 = WM_APP;
const TASKBAR_RECREATED: u32 = WM_APP + 1;
const SETTINGS_CHANGED: u32 = WM_APP + 2;

const RETRY_TIMER: usize = 1;
const RETRY_DELAY_MILLISECONDS: u32 = 1000;

pub struct Window(pub HWND);

impl Window {
    fn is_alive(&self) -> bool {
        // SAFETY: IsWindow accepts any handle value.
        unsafe { IsWindow(Some(self.0)) }.as_bool()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // Explorer destroys the widget together with the taskbar, so it may already be gone.
        if self.is_alive() {
            // SAFETY: The window was created on this thread.
            if let Err(error) = unsafe { DestroyWindow(self.0) } {
                eprintln!("cannot destroy window: {error}");
            }
        }
    }
}

/// A widget window mounted as a child of the taskbar.
struct EmbeddedHost {
    window: Window,
    taskbar: isize,
    appearance: Option<Appearance>,
}

impl EmbeddedHost {
    fn mount(taskbar: isize) -> Result<Self> {
        let parent = HWND(taskbar as *mut _);
        // SAFETY: The class is registered; `parent` may be stale, in which case SetParent fails.
        unsafe {
            // WS_EX_TRANSPARENT lets clicks through to the taskbar. After a click on the widget
            // itself, a hung UI thread would block every click on the taskbar.
            let window = Window(CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                WIDGET_CLASS,
                w!("BarLens"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?);
            platform::log_window_dpi("before SetParent", "widget", window.0);
            platform::log_window_dpi("before SetParent", "taskbar", parent);

            // SetParent does not change the style bits; WS_CHILD must be set beforehand.
            SetWindowLongPtrW(window.0, GWL_STYLE, (WS_CHILD | WS_CLIPSIBLINGS).0 as isize);
            SetParent(window.0, Some(parent))?;
            if GetAncestor(window.0, GA_PARENT) != parent {
                return Err(Error::new(E_FAIL, "the taskbar did not become the parent"));
            }

            platform::log_window_dpi("after SetParent", "widget", window.0);
            platform::log_window_dpi("after SetParent", "taskbar", parent);
            println!(
                "dpi | after SetParent | UI thread | - | {}",
                platform::thread_dpi_awareness()
            );
            Ok(Self {
                window,
                taskbar,
                appearance: None,
            })
        }
    }

    fn show(&mut self, renderer: &Renderer, rect: Rect, dpi: u32) -> Result<()> {
        let appearance = Appearance {
            width: rect.width(),
            height: rect.height(),
            dpi,
            is_light: platform::is_light_taskbar(),
        };
        if self.appearance != Some(appearance) {
            renderer.present(self.window.0, appearance)?;
            self.appearance = Some(appearance);
        }
        // SAFETY: The window belongs to this thread; coordinates are relative to the taskbar.
        unsafe {
            SetWindowPos(
                self.window.0,
                Some(HWND_TOP),
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        }
    }

    fn hide(&self) {
        // SAFETY: The window belongs to this thread. The return value is the prior visibility.
        let _ = unsafe { ShowWindow(self.window.0, SW_HIDE) };
    }
}

struct Application {
    controller: HWND,
    renderer: Renderer,
    monitor: TaskbarMonitor,
    taskbar: Option<Taskbar>,
    host: Option<EmbeddedHost>,
}

impl Application {
    fn update(&mut self) {
        if let Some(latest) = self.monitor.changes.try_iter().last() {
            self.taskbar = latest;
        }
        if let Err(error) = self.arrange() {
            eprintln!("cannot show the widget: {error}");
            self.host = None;
            // The taskbar rejects children while Windows raises it above normal windows, and its
            // geometry may not change afterwards, so nothing else would trigger another attempt.
            // SAFETY: The controller window belongs to this thread and there is no callback.
            if unsafe {
                SetTimer(
                    Some(self.controller),
                    RETRY_TIMER,
                    RETRY_DELAY_MILLISECONDS,
                    None,
                )
            } == 0
            {
                eprintln!("cannot schedule a retry: {}", Error::from_thread());
            }
        }
    }

    fn arrange(&mut self) -> Result<()> {
        let placement = self
            .taskbar
            .as_ref()
            .and_then(|taskbar| Some((taskbar, layout::place_widget(&taskbar.geometry)?)));
        let Some((taskbar, rect)) = placement else {
            println!("widget hidden");
            if let Some(host) = &self.host {
                host.hide();
            }
            return Ok(());
        };
        let reusable = self
            .host
            .take()
            .filter(|host| host.taskbar == taskbar.window && host.window.is_alive());
        let host = match reusable {
            Some(host) => host,
            None => EmbeddedHost::mount(taskbar.window)?,
        };
        self.host
            .insert(host)
            .show(&self.renderer, rect, taskbar.geometry.dpi)?;
        println!("widget shown at {rect:?}");
        Ok(())
    }
}

fn post(window: HWND, message: u32) {
    // SAFETY: Posts a parameterless message to our own window.
    if let Err(error) = unsafe { PostMessageW(Some(window), message, WPARAM(0), LPARAM(0)) } {
        eprintln!("cannot post message: {error}");
    }
}

thread_local! {
    // SAFETY: Registers a constant message name and has no preconditions.
    static TASKBAR_CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

unsafe extern "system" fn controller_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CLOSE => {
            // SAFETY: Runs on the UI thread that owns the message loop.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => post(window, SETTINGS_CHANGED),
        _ if message == TASKBAR_CREATED.with(|created| *created) => {
            post(window, TASKBAR_RECREATED);
        }
        _ => {}
    }
    // SAFETY: Forwards the unmodified arguments received from the system.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe extern "system" fn widget_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Forwards the unmodified arguments received from the system.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// A hidden top-level window: message-only windows do not receive the TaskbarCreated broadcast.
fn create_controller() -> Result<Window> {
    // SAFETY: Class names are static and the procedures match the required signature.
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let classes: [(PCWSTR, windows::Win32::UI::WindowsAndMessaging::WNDPROC); 2] = [
            (CONTROLLER_CLASS, Some(controller_procedure)),
            (WIDGET_CLASS, Some(widget_procedure)),
        ];
        for (name, procedure) in classes {
            let class = WNDCLASSW {
                lpfnWndProc: procedure,
                hInstance: instance,
                lpszClassName: name,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(Error::from_thread());
            }
        }
        Ok(Window(CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CONTROLLER_CLASS,
            w!("BarLens"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?))
    }
}

pub fn run() -> Result<()> {
    let controller = create_controller()?;
    let mut application = Application {
        controller: controller.0,
        renderer: Renderer::new()?,
        monitor: taskbar::monitor(controller.0, TASKBAR_CHANGED),
        taskbar: None,
        host: None,
    };
    // Last, so that a slow start does not count as a hang.
    watchdog::start()?;
    let mut message = MSG::default();
    loop {
        // SAFETY: `message` is a valid output pointer.
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => return Ok(()),
            -1 => return Err(Error::from_thread()),
            _ => {}
        }
        match message.message {
            TASKBAR_CHANGED | SETTINGS_CHANGED if message.hwnd == controller.0 => {
                application.update();
            }
            TASKBAR_RECREATED if message.hwnd == controller.0 => {
                println!("taskbar recreated");
                // A stopped monitor has already reported its error and hidden the widget.
                let _ = application.monitor.remeasure.send(());
            }
            WM_TIMER if message.hwnd == controller.0 => {
                // SAFETY: The timer was set on this window by this thread.
                if let Err(error) = unsafe { KillTimer(Some(controller.0), RETRY_TIMER) } {
                    eprintln!("cannot stop the retry timer: {error}");
                }
                application.update();
            }
            // SAFETY: `message` was filled in by GetMessageW.
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}
