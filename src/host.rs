//! The widget window inside the taskbar, and what it has in common with the one in front of it.

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GA_PARENT, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetCursorPos,
    GetWindowRect, HWND_TOP, IsWindowVisible, MA_NOACTIVATE, SW_HIDE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE,
    WM_MOUSEACTIVATE, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
};
use windows::core::{Error, PCWSTR, Result, w};

use crate::chart::Card;
use crate::layout::Rect;
use crate::platform;
use crate::render::{Appearance, Renderer};
use crate::taskbar::Taskbar;
use crate::window::{self, Window};

const WIDGET_CLASS: PCWSTR = w!("BarLensWidget");
/// WS_EX_TRANSPARENT lets clicks through to the taskbar. After a click on the widget itself, a hung
/// UI thread would block every click on the taskbar.
const WIDGET_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0,
);

/// A window that shows a widget on the taskbar.
pub trait WidgetHost {
    /// Shows the window at `area`, which is relative to the taskbar.
    fn show(&mut self, taskbar: &Taskbar, area: Rect) -> Result<()>;
    fn hide(&self);
}

/// A widget window mounted as a child of the taskbar.
pub struct EmbeddedHost {
    window: Window,
    taskbar: isize,
    /// What the window shows.
    drawn: Option<(Appearance, Card)>,
    catches_mouse: bool,
}

impl EmbeddedHost {
    pub fn mount(taskbar: isize) -> Result<Self> {
        let parent = HWND(taskbar as *mut _);
        let window = Window::new(WIDGET_CLASS, WIDGET_STYLE, WS_POPUP, Rect::default(), None)?;
        // SAFETY: The window belongs to this thread; SetParent fails for a stale `parent`.
        unsafe {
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
                drawn: None,
                catches_mouse: false,
            })
        }
    }

    /// Draws the widget if it looks different from before.
    pub fn draw(&mut self, renderer: &Renderer, area: Rect, dpi: u32, card: Card) -> Result<()> {
        let appearance = Appearance {
            width: area.width(),
            height: area.height(),
            dpi,
            is_light: platform::is_light_taskbar(),
            is_hovered: self.is_hovered(),
        };
        self.draw_card(renderer, appearance, card)
    }

    /// Draws the widget where it is, if it looks different from before.
    pub fn redraw(&mut self, renderer: &Renderer, card: Card) -> Result<()> {
        let Some((appearance, _)) = self.drawn else {
            return Ok(());
        };
        let appearance = Appearance {
            is_hovered: self.is_hovered(),
            ..appearance
        };
        self.draw_card(renderer, appearance, card)
    }

    /// Whether the widget is on this taskbar and still exists.
    pub fn is_on(&self, taskbar: isize) -> bool {
        self.taskbar == taskbar && self.window.is_alive()
    }

    pub fn window(&self) -> HWND {
        self.window.0
    }

    /// Whether the widget looks as if the mouse pointed at it. `None` before it is drawn.
    pub fn looks_hovered(&self) -> Option<bool> {
        let (appearance, _) = self.drawn.as_ref()?;
        Some(appearance.is_hovered)
    }

    /// Whether the mouse points at the widget. The widget lets the mouse through to the taskbar, so
    /// Windows does not tell.
    pub fn is_hovered(&self) -> bool {
        let mut pointer = POINT::default();
        let mut area = RECT::default();
        // SAFETY: Both are valid output pointers, and stale windows only make the calls fail.
        unsafe {
            GetCursorPos(&mut pointer).is_ok()
                && IsWindowVisible(self.window.0).as_bool()
                && GetWindowRect(self.window.0, &mut area).is_ok()
                && (area.left..area.right).contains(&pointer.x)
                && (area.top..area.bottom).contains(&pointer.y)
                // Something else can cover the taskbar.
                && GetAncestor(WindowFromPoint(pointer), GA_ROOT).0 as isize == self.taskbar
        }
    }

    /// Lets the widget get the messages of the mouse instead of the taskbar.
    pub fn catch_mouse(&mut self, is_wanted: bool) {
        if self.catches_mouse == is_wanted {
            return;
        }
        self.catches_mouse = is_wanted;
        let style = if is_wanted {
            WIDGET_STYLE & !WS_EX_TRANSPARENT
        } else {
            WIDGET_STYLE
        };
        // SAFETY: The window belongs to this thread.
        unsafe { SetWindowLongPtrW(self.window.0, GWL_EXSTYLE, style.0 as isize) };
    }

    fn draw_card(&mut self, renderer: &Renderer, appearance: Appearance, card: Card) -> Result<()> {
        let wanted = (appearance, card);
        if self.drawn.as_ref() != Some(&wanted) {
            renderer.present(self.window.0, wanted.0, &wanted.1)?;
            self.drawn = Some(wanted);
        }
        Ok(())
    }
}

impl WidgetHost for EmbeddedHost {
    fn show(&mut self, _taskbar: &Taskbar, area: Rect) -> Result<()> {
        // SAFETY: The window belongs to this thread; coordinates are relative to the taskbar.
        unsafe {
            SetWindowPos(
                self.window.0,
                Some(HWND_TOP),
                area.left,
                area.top,
                area.width(),
                area.height(),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        }
    }

    fn hide(&self) {
        // SAFETY: The window belongs to this thread. The return value is the prior visibility.
        let _ = unsafe { ShowWindow(self.window.0, SW_HIDE) };
    }
}

pub fn register_class() -> Result<()> {
    window::register_class(WIDGET_CLASS, widget_procedure)
}

unsafe extern "system" fn widget_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // SAFETY: Forwards the unmodified arguments received from the system.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}
