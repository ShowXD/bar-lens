use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HWND_TOPMOST, MA_NOACTIVATE, PostMessageW, SW_HIDE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetWindowPos, ShowWindow, USER_DEFAULT_SCREEN_DPI, WM_APP, WM_CLOSE,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_PAINT, WM_RBUTTONUP, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use crate::anigamer::Prompt;
use crate::control_bar::{self, Control, Style};
use crate::host::WidgetHost;
use crate::layout::{Rect, to_pixels};
use crate::platform::{post, start_timer};
use crate::preview::{self, SourceStatus, WindowSource};
use crate::taskbar::{self, Taskbar};
use crate::video::{VideoControls, VideoSource};
use crate::window::{self, Window, client_area, to_rect, window_rect};

/// Lets the notice below the last picture of a minimized window show through.
const MINIMIZED_OPACITY: u8 = 90;
/// Lets the buttons below the small picture show through.
const HOVERED_OPACITY: u8 = 90;

const OVERLAY_CLASS: PCWSTR = w!("BarLensVideo");
/// Posted to the overlay window. The message loop handles them, like those of the controller.
/// `lparam` holds the position, as in mouse messages.
pub const VIDEO_CLICKED: u32 = WM_APP + 16;
pub const CLOSE_VIDEO: u32 = WM_APP + 17;
const REFRESH_INTERVAL_MILLISECONDS: u32 = 500;
const EXPANDED_WIDTH_DIP: i32 = 480;
const EXPANDED_HEIGHT_DIP: i32 = 270;
const EXPANDED_GAP_DIP: i32 = 12;

pub struct Thumbnail(isize);

impl Thumbnail {
    pub fn register(destination: HWND, source: HWND) -> Result<Self> {
        // SAFETY: Both handles are passed by value and validated by DWM.
        unsafe { DwmRegisterThumbnail(destination, source) }.map(Self)
    }

    /// Fills `destination` with `source_area`, or with the whole client area when it is `None`.
    pub fn show(&self, destination: RECT, source_area: Option<RECT>, opacity: u8) -> Result<()> {
        let mut properties = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: destination,
            opacity,
            fVisible: true.into(),
            fSourceClientAreaOnly: true.into(),
            ..Default::default()
        };
        if let Some(area) = source_area {
            properties.dwFlags |= DWM_TNP_RECTSOURCE;
            properties.rcSource = area;
        }
        // SAFETY: The thumbnail is registered and `properties` outlives the call.
        unsafe { DwmUpdateThumbnailProperties(self.0, &properties) }
    }
}

impl Drop for Thumbnail {
    fn drop(&mut self) {
        // SAFETY: The thumbnail was registered by this process and is released once.
        if let Err(error) = unsafe { DwmUnregisterThumbnail(self.0) }
            // DWM releases the thumbnail itself when the source closes.
            && error.code() != E_INVALIDARG
        {
            eprintln!("cannot unregister the thumbnail: {error}");
        }
    }
}

#[derive(Clone, Copy)]
pub enum Source {
    Video(VideoSource),
    Window(WindowSource),
}

impl Source {
    fn window(&self) -> HWND {
        match self {
            Self::Video(video) => HWND(video.window as *mut _),
            Self::Window(source) => source.window(),
        }
    }
}

/// A topmost window in front of the taskbar that shows a live thumbnail of another window.
pub struct OverlayHost {
    // Declared before the window it is registered on, so that it is released first.
    thumbnail: Option<Thumbnail>,
    window: Window,
    source: Source,
    /// The last client area of a previewed window. Minimized windows have none.
    window_area: RECT,
    is_expanded: bool,
    is_hovered: bool,
    controls: Option<VideoControls>,
    dpi: u32,
}

impl OverlayHost {
    pub fn new(source: Source) -> Result<Self> {
        let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let window = Window::new(OVERLAY_CLASS, style, WS_POPUP, Rect::default(), None)?;
        start_timer(window.0, 1, REFRESH_INTERVAL_MILLISECONDS)?;
        Ok(Self {
            thumbnail: None,
            window,
            source,
            window_area: RECT::default(),
            is_expanded: false,
            is_hovered: false,
            controls: None,
            dpi: USER_DEFAULT_SCREEN_DPI,
        })
    }

    pub fn window(&self) -> HWND {
        self.window.0
    }

    /// The previewed window, or `None` for a video.
    pub fn previewed(&self) -> Option<&WindowSource> {
        match &self.source {
            Source::Video(_) => None,
            Source::Window(source) => Some(source),
        }
    }

    /// The window of the browser that plays the video.
    pub fn browser(&self) -> Option<HWND> {
        match &self.source {
            Source::Video(_) => Some(self.source.window()),
            Source::Window(_) => None,
        }
    }

    /// Shows another part of the video, or another video in the same place.
    pub fn set_video(&mut self, video: VideoSource) -> Result<()> {
        let source = Source::Video(video);
        if self.thumbnail.is_none() || source.window() != self.source.window() {
            self.thumbnail = Some(Thumbnail::register(self.window.0, source.window())?);
        }
        self.source = source;
        Ok(())
    }

    fn show_video(&self, video: VideoSource) -> Result<()> {
        preview::hide_notice();
        let mut shape = client_area(self.window.0)?;
        let style = if self.is_expanded {
            Some(Style::Expanded)
        } else if self.prompt().is_some() {
            Some(Style::Prompt)
        } else {
            self.has_small_buttons().then_some(Style::Small)
        };
        match style {
            Some(style) => control_bar::show(self.window.0, self.controls, style, self.dpi),
            None => control_bar::hide(),
        }
        shape.bottom -= self.bar_height() + self.prompt_height();
        let Some(thumbnail) = &self.thumbnail else {
            return Ok(());
        };
        let opacity = if style == Some(Style::Small) {
            HOVERED_OPACITY
        } else {
            u8::MAX
        };
        thumbnail.show(shape, Some(cut_to_shape(video.area, shape)), opacity)
    }

    /// The prompt needs the whole picture for its clicks.
    fn has_small_buttons(&self) -> bool {
        self.is_hovered && !self.is_expanded && self.controls.is_some() && self.prompt().is_none()
    }

    /// Looks for the pointer, and returns whether it has come or gone.
    pub fn follow_pointer(&mut self) -> bool {
        let is_hovered = window::is_below_pointer(self.window.0);
        std::mem::replace(&mut self.is_hovered, is_hovered) != is_hovered
    }

    fn show_window(&mut self, source: WindowSource) -> Result<()> {
        control_bar::hide();
        let status = source.status();
        preview::show_notice(self.window.0, status, self.dpi);
        let opacity = match status {
            SourceStatus::Available => u8::MAX,
            SourceStatus::Minimized => MINIMIZED_OPACITY,
            SourceStatus::Closed | SourceStatus::Protected => {
                self.thumbnail = None;
                return Ok(());
            }
        };
        if status == SourceStatus::Available {
            self.window_area = client_area(source.window())?;
        }
        let whole = to_rect(client_area(self.window.0)?);
        let thumbnail = match self.thumbnail.take() {
            Some(thumbnail) => thumbnail,
            None => Thumbnail::register(self.window.0, source.window())?,
        };
        // Cutting the overlay to the shape of the window leaves the rest black.
        let shown = thumbnail.show(cut_to_shape(whole, self.window_area), None, opacity);
        self.thumbnail = Some(thumbnail);
        shown
    }

    /// Stays black until the next source is set.
    pub fn clear_source(&mut self) {
        self.thumbnail = None;
    }

    pub fn set_controls(&mut self, controls: VideoControls) {
        self.controls = Some(controls);
    }

    /// Changes the size after a click on the picture, or returns the button at the position in
    /// `lparam`.
    pub fn click(&mut self, lparam: LPARAM) -> Option<Control> {
        let (x, y) = (lparam.0 as i16, (lparam.0 >> 16) as i16);
        let client = client_area(self.window.0).ok()?;
        if self.is_expanded && i32::from(y) >= client.bottom - self.bar_height() {
            let control =
                control_bar::control_at(client, self.controls, self.dpi, x.into(), y.into());
            if control == Some(Control::ToggleSize) {
                self.is_expanded = false;
            }
            return control;
        }
        // Without the controls, the prompt is too small to be the only place to click on.
        if let Some(prompt) = self.prompt()
            && (!self.is_expanded
                || i32::from(y) >= client.bottom - self.bar_height() - self.prompt_height())
        {
            return Some(Control::Prompt(prompt));
        }
        if self.browser().is_some() && self.has_small_buttons() {
            let control = control_bar::small_control_at(client, self.controls, x.into());
            if control != Some(Control::ToggleSize) {
                return control;
            }
        }
        self.is_expanded = !self.is_expanded;
        None
    }

    fn prompt(&self) -> Option<Prompt> {
        self.controls.and_then(|controls| controls.prompt)
    }

    fn prompt_height(&self) -> i32 {
        if self.prompt().is_none() {
            return 0;
        }
        to_pixels(control_bar::PROMPT_HEIGHT_DIP, self.dpi)
    }

    fn bar_height(&self) -> i32 {
        if !self.is_expanded {
            return 0;
        }
        to_pixels(control_bar::HEIGHT_DIP, self.dpi)
    }
}

impl WidgetHost for OverlayHost {
    fn show(&mut self, taskbar: &Taskbar, area: Rect) -> Result<()> {
        let window = HWND(taskbar.window as *mut _);
        // Unlike a child of the taskbar, a topmost window does not disappear together with it.
        if !taskbar::is_exposed(window)? {
            self.hide();
            return Ok(());
        }
        let bounds = window_rect(window)?;
        let mut area = Rect {
            left: bounds.left + area.left,
            top: bounds.top + area.top,
            right: bounds.left + area.right,
            bottom: bounds.top + area.bottom,
        };
        if self.is_expanded {
            area = expanded_area(area, bounds.left, taskbar.geometry.dpi);
        }
        self.dpi = taskbar.geometry.dpi;
        // The taskbar is topmost too and moves in front whenever it is used, so every call moves
        // the overlay to the front again.
        // SAFETY: The window belongs to this thread.
        unsafe {
            SetWindowPos(
                self.window.0,
                Some(HWND_TOPMOST),
                area.left,
                area.top,
                area.width(),
                area.height(),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
        }
        match self.source {
            Source::Video(video) => self.show_video(video),
            Source::Window(source) => self.show_window(source),
        }
    }

    fn hide(&self) {
        // SAFETY: The window belongs to this thread. The return value is the prior visibility.
        let _ = unsafe { ShowWindow(self.window.0, SW_HIDE) };
    }
}

pub fn register_class() -> Result<()> {
    window::register_class(OVERLAY_CLASS, procedure)
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            // SAFETY: Posts plain numbers to our own window.
            if let Err(error) =
                unsafe { PostMessageW(Some(window), VIDEO_CLICKED, WPARAM(0), lparam) }
            {
                eprintln!("cannot post message: {error}");
            }
        }
        WM_PAINT if control_bar::is_shown() => {
            control_bar::paint(window);
            return LRESULT(0);
        }
        WM_PAINT if preview::has_notice() => {
            preview::paint(window);
            return LRESULT(0);
        }
        WM_RBUTTONUP | WM_CLOSE => {
            post(window, CLOSE_VIDEO);
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: Forwards the unmodified arguments received from the system.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Cuts `area` around its center to the aspect ratio of `shape`. Pages may letterbox the video in
/// a player of another shape, and DWM would stretch that to fill the thumbnail.
fn cut_to_shape(area: Rect, shape: RECT) -> RECT {
    let (width, height) = (area.width(), area.height());
    let (shape_width, shape_height) = (shape.right - shape.left, shape.bottom - shape.top);
    let (mut kept_width, mut kept_height) = (width, height);
    if shape_width > 0 && shape_height > 0 {
        kept_width = width.min(height * shape_width / shape_height);
        kept_height = height.min(width * shape_height / shape_width);
    }
    let left = area.left + (width - kept_width) / 2;
    let top = area.top + (height - kept_height) / 2;
    RECT {
        left,
        top,
        right: left + kept_width,
        bottom: top + kept_height,
    }
}

/// The enlarged picture and its buttons above `collapsed`, aligned to its right edge as long as
/// that does not reach the next screen, which ends at `screen_left`.
fn expanded_area(collapsed: Rect, screen_left: i32, dpi: u32) -> Rect {
    let width = to_pixels(EXPANDED_WIDTH_DIP, dpi);
    let left = (collapsed.right - width).max(screen_left);
    let bottom = collapsed.top - to_pixels(EXPANDED_GAP_DIP, dpi);
    Rect {
        left,
        top: bottom - to_pixels(EXPANDED_HEIGHT_DIP + control_bar::HEIGHT_DIP, dpi),
        right: left + width,
        bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: RECT = RECT {
        left: 0,
        top: 0,
        right: 480,
        bottom: 270,
    };

    fn cut(left: i32, top: i32, right: i32, bottom: i32) -> (i32, i32, i32, i32) {
        let area = Rect {
            left,
            top,
            right,
            bottom,
        };
        let cut = cut_to_shape(area, SHAPE);
        (cut.left, cut.top, cut.right, cut.bottom)
    }

    #[test]
    fn expands_on_the_same_screen() {
        let expand = |left| {
            let collapsed = Rect {
                left,
                top: 1032,
                right: left + 85,
                bottom: 1080,
            };
            let area = expanded_area(collapsed, -1920, 96);
            (area.left, area.right)
        };
        assert_eq!(expand(-1912), (-1920, -1440));
        assert_eq!(expand(-180), (-575, -95));
    }

    #[test]
    fn trims_the_sides_of_a_wide_player() {
        assert_eq!(cut(0, 100, 800, 460), (80, 100, 720, 460));
    }

    #[test]
    fn trims_the_top_and_bottom_of_a_tall_player() {
        assert_eq!(cut(10, 0, 490, 470), (10, 100, 490, 370));
    }
}
