use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_PARENT, GA_ROOT,
    GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetCursorPos, GetMessageW, GetWindowRect, HWND_TOP,
    IsWindow, IsWindowVisible, KillTimer, MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetParent,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE,
    WM_APP, WM_CANCELMODE, WM_CLOSE, WM_INPUT, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEWHEEL,
    WM_NCACTIVATE, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
    WindowFromPoint,
};
use windows::core::{Error, PCWSTR, Result, w};

use crate::autostart;
use crate::chart::Card;
use crate::control_bar::Control;
use crate::follow::{self, TabId};
use crate::fugle::Fugle;
use crate::holidays;
use crate::layout::Rect;
use crate::overlay::{self, CLOSE_VIDEO, OverlayHost, Source, VIDEO_CLICKED};
use crate::placement::{self, Place};
use crate::platform;
use crate::preview::{self, SourceStatus, WindowSource};
use crate::quotes::{self, Instrument, MarketProviderStatus};
use crate::render::{Appearance, Renderer};
use crate::sessions::{Calendar, Day};
use crate::taskbar::{self, Taskbar, TaskbarMonitor, Taskbars};
use crate::tray::{self, MenuChoice, MenuCommand, MenuEvent, Submenus, TrayIcon};
use crate::video::{Video, VideoChoice, VideoCommand, VideoControls, VideoEvent, VideoRequest};
use crate::watchdog;
use crate::wheel::{self, Wheel};

pub const CONTROLLER_CLASS: PCWSTR = w!("BarLensController");
const WIDGET_CLASS: PCWSTR = w!("BarLensWidget");
/// WS_EX_TRANSPARENT lets clicks through to the taskbar. After a click on the widget itself, a hung
/// UI thread would block every click on the taskbar.
const WIDGET_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0,
);

// Window procedures only post these. Handling them in the message loop keeps all state out of
// reentrant window procedures, because SetParent and SetWindowPos can dispatch sent messages.
const TASKBAR_CHANGED: u32 = WM_APP;
const TASKBAR_RECREATED: u32 = WM_APP + 1;
const SETTINGS_CHANGED: u32 = WM_APP + 2;
const VIDEO_CHANGED: u32 = WM_APP + 3;
const OPEN_MENU: u32 = WM_APP + 4;
/// Sent by Explorer; `lparam` holds the mouse message.
const TRAY_ICON_USED: u32 = WM_APP + 5;
const HOLIDAYS_CHANGED: u32 = WM_APP + 6;
const QUOTES_CHANGED: u32 = WM_APP + 7;
const AUTOSTART_FAILED: u32 = WM_APP + 8;
const TABS_LISTED: u32 = WM_APP + 9;

const INSTRUMENT_SETTING: &str = "Instrument";
const HOVER_TIMER: usize = 3;
const MENU_TIMER: usize = 4;
/// A hung browser must not keep the menu from opening.
const MENU_DELAY_MILLISECONDS: u32 = 500;
const HOVER_INTERVAL_MILLISECONDS: u32 = 200;
const CHART_TIMER: usize = 2;
const CHART_INTERVAL_MILLISECONDS: u32 = 10_000;

/// In percent.
const VOLUME_STEP: i8 = 10;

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

/// A window that shows a widget on the taskbar.
pub trait WidgetHost {
    /// Shows the window at `area`, which is relative to the taskbar.
    fn show(&mut self, taskbar: &Taskbar, area: Rect) -> Result<()>;
    fn hide(&self);
}

/// A widget window mounted as a child of the taskbar.
struct EmbeddedHost {
    window: Window,
    taskbar: isize,
    /// What the window shows.
    drawn: Option<(Appearance, Card)>,
    catches_mouse: bool,
}

impl EmbeddedHost {
    fn mount(taskbar: isize) -> Result<Self> {
        let parent = HWND(taskbar as *mut _);
        // SAFETY: The class is registered; `parent` may be stale, in which case SetParent fails.
        unsafe {
            let window = Window(CreateWindowExW(
                WIDGET_STYLE,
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
                drawn: None,
                catches_mouse: false,
            })
        }
    }

    /// Draws the widget if it looks different from before.
    fn draw(&mut self, renderer: &Renderer, area: Rect, dpi: u32, card: Card) -> Result<()> {
        let appearance = Appearance {
            width: area.width(),
            height: area.height(),
            dpi,
            is_light: platform::is_light_taskbar(),
            is_hovered: self.is_hovered(),
        };
        self.draw_card(renderer, appearance, card)
    }

    /// Whether the mouse points at the widget. The widget lets the mouse through to the taskbar, so
    /// Windows does not tell.
    fn is_hovered(&self) -> bool {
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
    fn catch_mouse(&mut self, is_wanted: bool) {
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

struct Application {
    controller: HWND,
    tray: TrayIcon,
    renderer: Renderer,
    monitor: TaskbarMonitor,
    taskbars: Taskbars,
    host: Option<EmbeddedHost>,
    /// The identifier of the chosen instrument, which may be missing at the moment.
    instrument: Option<String>,
    wheel: Wheel,
    calendar: Calendar,
    fugle: Fugle,
    /// What the user was last told about.
    provider: MarketProviderStatus,
    // Declared before the video, whose drop waits for the browser.
    overlay: Option<OverlayHost>,
    video: Option<Video>,
    /// `None` when the user does not want to see the chart.
    chart_place: Option<Place>,
    video_place: Place,
    video_area: Option<Rect>,
    /// The tab that the video follows.
    followed: Option<TabId>,
    /// Where the tabs for the requested menu arrive.
    tabs: Option<Receiver<Vec<(TabId, String)>>>,
    /// `None` until the video plays.
    controls: Option<VideoControls>,
}

impl Application {
    fn update(&mut self) {
        if let Some(latest) = self.monitor.changes.try_iter().last() {
            self.taskbars = latest;
        }
        let video = self.taskbars.video.as_ref();
        let video = video.filter(|_| self.overlay.is_some());
        let video_side = self.video_place.side;
        // The video comes first, so the chart shrinks and hides before it.
        let video_area = video.and_then(|taskbar| taskbar.geometry.place_video(video_side));
        if video.is_some() {
            println!("video at {video_area:?}");
        }
        let chart = self.taskbars.chart.as_ref().zip(self.chart_place.as_ref());
        let chart_area = chart.and_then(|(taskbar, place)| {
            let mut geometry = taskbar.geometry.clone();
            if let (Some(video), Some(area)) = (video, video_area)
                && video.window == taskbar.window
            {
                geometry = geometry.without(area, video_side);
            }
            geometry.place_chart(place.side)
        });
        self.video_area = video_area;
        self.refresh_overlay();
        if let Err(error) = self.arrange_widget(chart_area) {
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

    /// The chosen instrument, or the first one while that is missing.
    fn shown_instrument(&self) -> Instrument {
        let mut instruments = self.fugle.instruments();
        let index = instruments
            .iter()
            .position(|instrument| Some(&*instrument.id) == self.instrument.as_deref());
        instruments.swap_remove(index.unwrap_or(0))
    }

    fn card(&self) -> Card {
        let now = now();
        let instrument = self.shown_instrument();
        let (status, session) = instrument.market.status(now, &self.calendar);
        let quotes = self
            .fugle
            .quotes(&instrument, session.as_ref(), now)
            .unwrap_or_else(|| quotes::mock_quotes(&instrument, session.as_ref(), now));
        Card::new(&instrument, status, session.as_ref(), &quotes)
    }

    /// Time passes without any other event.
    fn refresh_widget(&mut self) {
        let card = self.card();
        if let Some(host) = &mut self.host
            && let Some((appearance, _)) = host.drawn
            && let appearance = (Appearance {
                is_hovered: host.is_hovered(),
                ..appearance
            })
            && let Err(error) = host.draw_card(&self.renderer, appearance, card)
        {
            eprintln!("cannot draw the widget: {error}");
        }
    }

    fn update_quotes(&mut self) {
        let provider = self.fugle.provider();
        if provider != self.provider {
            self.provider = provider;
            // Only the user can solve these. The icon on the widget shows the others.
            let text = match provider {
                MarketProviderStatus::InvalidKey => Some("Fugle 不接受這組金鑰，請重新設定。"),
                MarketProviderStatus::PlanTooSmall => Some("你的 Fugle 方案不包含這項行情。"),
                _ => None,
            };
            if let Some(text) = text {
                self.tray.show_error("無法取得行情", text);
            }
        }
        self.refresh_widget();
    }

    fn follow_pointer(&mut self) {
        let is_hovered = self.host.as_ref().is_some_and(EmbeddedHost::is_hovered);
        // Then only the window below the pointer hears of the wheel.
        let is_blocked = is_hovered && platform::is_raw_input_blocked();
        self.wheel
            .listen(self.controller, is_hovered && !is_blocked);
        if let Some(host) = &mut self.host {
            host.catch_mouse(is_blocked);
        }
        if let Some(host) = &self.host
            && let Some((appearance, _)) = host.drawn
            && appearance.is_hovered != is_hovered
        {
            self.refresh_widget();
        }
    }

    /// Goes through the instruments in the order of the menu, and from the last one to the first.
    fn turn_wheel(&mut self, amount: i32) {
        let steps = self.wheel.turn(amount);
        // The pointer may have left since the last look.
        if steps == 0 || !self.host.as_ref().is_some_and(EmbeddedHost::is_hovered) {
            return;
        }
        let instruments = self.fugle.instruments();
        let shown = self.shown_instrument();
        let index = instruments.iter().position(|known| known.id == shown.id);
        let index = index.unwrap_or(0) as isize + steps;
        let index = index.rem_euclid(instruments.len() as isize) as usize;
        if instruments[index].id != shown.id {
            self.show_instrument(&instruments[index]);
        }
    }

    fn show_instrument(&mut self, instrument: &Instrument) {
        if let Err(error) = platform::write_setting(INSTRUMENT_SETTING, &instrument.id) {
            eprintln!("cannot save the instrument: {error}");
        }
        self.instrument = Some(instrument.id.to_string());
        self.refresh_widget();
    }

    fn arrange_widget(&mut self, area: Option<Rect>) -> Result<()> {
        if self.chart_place.is_none() {
            self.host = None;
            return Ok(());
        }
        let card = self.card();
        let (Some(taskbar), Some(area)) = (&self.taskbars.chart, area) else {
            let obstacle = self
                .taskbars
                .chart
                .as_ref()
                .and_then(|taskbar| taskbar.geometry.last_obstacle());
            println!("widget hidden, last obstacle: {obstacle:?}");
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
        let host = self.host.insert(host);
        host.draw(&self.renderer, area, taskbar.geometry.dpi, card)?;
        host.show(taskbar, area)?;
        println!("widget shown at {area:?}");
        Ok(())
    }

    fn refresh_overlay(&mut self) {
        let Some(overlay) = &mut self.overlay else {
            return;
        };
        let (Some(taskbar), Some(area)) = (&self.taskbars.video, self.video_area) else {
            overlay.hide();
            return;
        };
        if let Err(error) = overlay.show(taskbar, area) {
            eprintln!("cannot show the video: {error}");
            overlay.hide();
        }
    }

    /// Applies what the video thread reported.
    fn update_video(&mut self) {
        let Some(video) = &self.video else { return };
        let had_overlay = self.overlay.is_some();
        loop {
            match video.events.try_recv() {
                Ok(_) if video.is_stopping() => {}
                Ok(VideoEvent::Failed(reason)) => self.tray.show_error("無法播放影片", &reason),
                Ok(VideoEvent::Loading) => {
                    self.controls = None;
                    if let Some(overlay) = &mut self.overlay {
                        overlay.clear_source();
                    }
                }
                Ok(VideoEvent::Controls(controls)) => {
                    self.controls = Some(controls);
                    if let Some(overlay) = &mut self.overlay {
                        overlay.set_controls(controls);
                    }
                }
                Ok(VideoEvent::FollowingEnded) => self.followed = None,
                Ok(VideoEvent::Player(source)) => {
                    let shown = match &mut self.overlay {
                        Some(overlay) => overlay.set_video(source),
                        None => OverlayHost::new(Source::Video(source)).and_then(|mut new| {
                            new.set_video(source)?;
                            self.overlay = Some(new);
                            Ok(())
                        }),
                    };
                    if let Err(error) = shown {
                        eprintln!("cannot show the video: {error}");
                        self.tray.show_error("無法播放影片", &error.message());
                        self.close_video();
                        return;
                    }
                    if let (Some(overlay), Some(controls)) = (&mut self.overlay, self.controls) {
                        overlay.set_controls(controls);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The worker has nothing left to do, so dropping it does not block.
                    self.video = None;
                    // A preview may have replaced the video while its browser was closing.
                    if self.previewed().is_none() {
                        self.overlay = None;
                    }
                    self.followed = None;
                    self.controls = None;
                    self.remeasure();
                    break;
                }
            }
        }
        // The progress changes all the time, but only a new or missing video moves the widget.
        if had_overlay == self.overlay.is_some() {
            self.refresh_overlay();
        } else {
            self.update();
        }
    }

    /// Replaces the current video.
    fn play_video(&mut self, choice: VideoChoice) {
        self.overlay = None;
        self.followed = match &choice {
            VideoChoice::Follow(tab) => Some(tab.clone()),
            _ => None,
        };
        self.controls = None;
        let mut previous = self.video.take();
        if let Some(video) = &mut previous {
            video.stop();
        }
        let request = VideoRequest {
            choice,
            browser: None,
            is_muted: false,
        };
        let video = Video::play(request, previous, self.controller, VIDEO_CHANGED);
        self.video = Some(video);
        self.remeasure();
    }

    fn previewed(&self) -> Option<&WindowSource> {
        self.overlay.as_ref().and_then(OverlayHost::previewed)
    }

    /// Replaces the video or the previewed window.
    fn preview_window(&mut self, source: WindowSource) {
        self.stop_video();
        // Hides the preview until its taskbar is measured.
        self.taskbars.video = None;
        match OverlayHost::new(Source::Window(source)) {
            Ok(overlay) => self.overlay = Some(overlay),
            Err(error) => {
                eprintln!("cannot preview the window: {error}");
                self.tray.show_error("無法預覽視窗", &error.message());
            }
        }
    }

    /// Only something to show is worth the queries for another taskbar.
    fn remeasure(&self) {
        let is_playing = matches!(&self.video, Some(video) if !video.is_stopping());
        let is_needed = is_playing || self.previewed().is_some();
        let video = is_needed.then(|| self.video_place.monitor.clone());
        let chart = self.chart_place.as_ref().map(|place| place.monitor.clone());
        let wanted = [chart.clone().or(video.clone()), video.or(chart)].map(Option::flatten);
        // A stopped monitor has already reported its error and hidden the widgets.
        let _ = self.monitor.remeasure.send(wanted);
    }

    fn place_video(&mut self, place: Place) {
        place.save_video();
        if place.monitor != self.video_place.monitor {
            // Hides the video until the other taskbar is measured.
            self.taskbars.video = None;
        }
        self.video_place = place;
        self.remeasure();
        self.update();
    }

    /// Hides the chart for `None`.
    fn place_chart(&mut self, place: Option<Place>) {
        Place::save_chart(place.as_ref());
        let monitor = |place: &Option<Place>| place.as_ref().map(|place| place.monitor.clone());
        if monitor(&place) != monitor(&self.chart_place) {
            // Hides the chart until the other taskbar is measured.
            self.taskbars.chart = None;
        }
        self.chart_place = place;
        self.remeasure();
        self.update();
    }

    fn is_widget(&self, window: HWND) -> bool {
        matches!(&self.host, Some(host) if host.window.0 == window)
    }

    fn is_overlay(&self, window: HWND) -> bool {
        matches!(&self.overlay, Some(overlay) if overlay.window() == window)
    }

    fn click_video(&mut self, position: LPARAM) {
        if let Some(source) = self.previewed() {
            if source.status() == SourceStatus::Closed {
                post(self.controller, OPEN_MENU);
            } else if let Err(error) = source.activate() {
                eprintln!("cannot return to the previewed window: {error}");
                self.tray.show_error("無法切換到視窗", &error.message());
            }
            return;
        }
        let control = self
            .overlay
            .as_mut()
            .and_then(|overlay| overlay.click(position));
        match control {
            Some(Control::Playing) => self.control_video(VideoCommand::TogglePlaying),
            Some(Control::Mute) => self.control_video(VideoCommand::ToggleMute),
            Some(Control::Volume(volume)) => self.control_video(VideoCommand::SetVolume(volume)),
            Some(Control::Progress(progress)) => self.control_video(VideoCommand::Seek(progress)),
            Some(Control::Close) => self.close_video(),
            None => self.refresh_overlay(),
        }
    }

    fn control_video(&self, command: VideoCommand) {
        let needs_sound = matches!(
            command,
            VideoCommand::ToggleMute | VideoCommand::SetVolume(_)
        );
        if let Some(video) = &self.video
            && (!needs_sound || self.volume().is_some())
        {
            video.send(command);
        }
    }

    fn volume(&self) -> Option<u8> {
        self.controls.and_then(|controls| controls.volume)
    }

    fn change_volume(&mut self, difference: i8) {
        if let Some(controls) = &mut self.controls
            && let Some(volume) = &mut controls.volume
        {
            // Kept at once, so that the next change does not have to wait for the browser.
            *volume = volume.saturating_add_signed(difference).min(100);
            let command = VideoCommand::SetVolume(*volume);
            self.control_video(command);
        }
    }

    /// Follows a choice that leaves the menu open.
    fn adjust(
        &mut self,
        choice: MenuChoice,
        places: &[(Place, String)],
        instruments: &[Instrument],
    ) {
        match choice {
            MenuChoice::VideoPlace(index) => self.place_video(places[index].0.clone()),
            // The item after the places hides the chart.
            MenuChoice::ChartPlace(index) => {
                self.place_chart(places.get(index).map(|(place, _)| place.clone()));
            }
            MenuChoice::Command(MenuCommand::ToggleAutostart) => self.toggle_autostart(),
            MenuChoice::Instrument(index) => self.show_instrument(&instruments[index]),
            MenuChoice::Command(MenuCommand::VolumeUp) => self.change_volume(VOLUME_STEP),
            MenuChoice::Command(MenuCommand::VolumeDown) => self.change_volume(-VOLUME_STEP),
            _ => {}
        }
    }

    fn toggle_autostart(&self) {
        if autostart::is_enabled() {
            if let Err(error) = autostart::disable() {
                eprintln!("cannot disable the automatic start: {error}");
                self.report_autostart_failure();
            }
        } else {
            let controller = self.controller.0 as isize;
            autostart::enable(move || post(HWND(controller as _), AUTOSTART_FAILED));
        }
    }

    fn report_autostart_failure(&self) {
        self.tray
            .show_error("無法變更自動啟動", "請稍後從選單再試一次。");
    }

    /// Opens the menu once the tabs of the browsers are known. Asking for them can block.
    fn request_menu(&mut self) {
        let (sender, tabs) = channel();
        self.tabs = Some(tabs);
        let controller = self.controller.0 as isize;
        std::thread::spawn(move || {
            let tabs = follow::youtube_tabs().unwrap_or_else(|error| {
                eprintln!("cannot list the tabs: {error}");
                Vec::new()
            });
            // Fails when the menu did not wait any longer.
            let _ = sender.send(tabs);
            post(HWND(controller as _), TABS_LISTED);
        });
        // SAFETY: The controller window belongs to this thread and there is no callback.
        if unsafe {
            SetTimer(
                Some(self.controller),
                MENU_TIMER,
                MENU_DELAY_MILLISECONDS,
                None,
            )
        } == 0
        {
            eprintln!(
                "cannot limit the wait for the tabs: {}",
                Error::from_thread()
            );
        }
    }

    /// The tabs for the requested menu, or `None` when it should not open now.
    fn take_tabs(&mut self, is_late: bool) -> Option<Vec<(TabId, String)>> {
        let listed = self.tabs.as_ref()?.try_recv().ok();
        let tabs = listed.or_else(|| is_late.then(Vec::new))?;
        self.tabs = None;
        // SAFETY: As in `request_menu`. The timer may have ended already.
        let _ = unsafe { KillTimer(Some(self.controller), MENU_TIMER) };
        Some(tabs)
    }

    /// Returns whether the user wants to quit.
    fn open_menu(&mut self, mut tabs: Vec<(TabId, String)>) -> bool {
        let has_video = self
            .video
            .as_ref()
            .is_some_and(|video| !video.is_stopping());
        let places = placement::choices(&taskbar::screens());
        let mark = |current: &Place| {
            // Without the chosen screen the widget is on the primary one.
            let is_missing = !places.iter().any(|(place, _)| place == current);
            let monitor = current.monitor.clone().filter(|_| !is_missing);
            let current = Place {
                monitor,
                ..*current
            };
            let marked = places.iter();
            let marked = marked.map(|(place, text)| (text.clone(), *place == current));
            marked.collect::<Vec<_>>()
        };
        let video_places = mark(&self.video_place);
        let mut chart_places = match &self.chart_place {
            Some(place) => mark(place),
            None => places
                .iter()
                .map(|(_, text)| (text.clone(), false))
                .collect(),
        };
        chart_places.push(("不顯示".into(), self.chart_place.is_none()));
        let mut sources = preview::sources();
        let windows: Vec<_> = sources
            .iter()
            .map(|(source, title)| (title.clone(), Some(source) == self.previewed()))
            .collect();
        // The list may change while the menu is open.
        let instruments = self.fugle.instruments();
        let shown = self.shown_instrument();
        let submenus = Submenus {
            video_places,
            chart_places,
            tabs: tabs
                .iter()
                .map(|(tab, title)| {
                    (
                        preview::menu_text(title),
                        Some(tab) == self.followed.as_ref(),
                    )
                })
                .collect(),
            windows,
            instruments: instruments
                .iter()
                .map(|instrument| (instrument.name.to_string(), instrument.id == shown.id))
                .collect(),
        };
        let choice = tray::show_menu(
            self.controller,
            has_video,
            self.controls,
            self.overlay.as_ref().and_then(OverlayHost::browser),
            &submenus,
            self.previewed().is_some(),
            &mut |event| match event {
                MenuEvent::Adjustment(choice) => self.adjust(choice, &places, &instruments),
                MenuEvent::Message(TASKBAR_CHANGED | SETTINGS_CHANGED) => self.update(),
                MenuEvent::Message(_) => {}
            },
        )
        .unwrap_or_else(|error| {
            eprintln!("cannot show the menu: {error}");
            None
        });
        let command = match choice {
            Some(MenuChoice::Command(command)) => Some(command),
            Some(MenuChoice::Tab(index)) => {
                let tab = tabs.swap_remove(index).0;
                if self.followed.as_ref() != Some(&tab) {
                    self.play_video(VideoChoice::Follow(tab));
                }
                None
            }
            Some(MenuChoice::Window(index)) => {
                self.preview_window(sources.swap_remove(index).0);
                None
            }
            Some(choice) => {
                self.adjust(choice, &places, &instruments);
                None
            }
            None => None,
        };
        match command {
            Some(MenuCommand::PlayClipboard) => self.play_video(VideoChoice::Clipboard),
            Some(MenuCommand::TakeOver) => self.play_video(VideoChoice::TakeOver),
            Some(MenuCommand::TogglePlaying) => self.control_video(VideoCommand::TogglePlaying),
            Some(MenuCommand::ToggleMute) => self.control_video(VideoCommand::ToggleMute),
            Some(MenuCommand::CloseVideo) => self.close_video(),
            Some(MenuCommand::SetUpBrowser) => self.play_video(VideoChoice::SetUp),
            Some(MenuCommand::SetWatchlist) => self.fugle.show_watchlist_window(),
            Some(MenuCommand::SetKey) => self.fugle.show_key_window(),
            Some(MenuCommand::Quit) => return true,
            Some(
                command @ (MenuCommand::VolumeUp
                | MenuCommand::VolumeDown
                | MenuCommand::ToggleAutostart),
            ) => self.adjust(MenuChoice::Command(command), &places, &instruments),
            None => {}
        }
        // Catch up with the messages that were lost while the menu was open.
        self.remeasure();
        self.update_video();
        self.update_quotes();
        self.update();
        false
    }

    /// Hides the video at once. The browser closes in the background.
    fn close_video(&mut self) {
        self.stop_video();
        self.remeasure();
        self.update();
    }

    fn stop_video(&mut self) {
        if let Some(video) = &mut self.video {
            video.stop();
        }
        self.overlay = None;
        self.followed = None;
        self.controls = None;
    }
}

/// In seconds since 1970 in UTC.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

pub fn post(window: HWND, message: u32) {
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
        WM_CANCELMODE | WM_NCACTIVATE if wparam.0 == 0 && tray::should_stay_open() => {
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => post(window, SETTINGS_CHANGED),
        TRAY_ICON_USED if matches!(lparam.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => {
            post(window, OPEN_MENU);
        }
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
    if message == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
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

pub fn run(video: Option<VideoRequest>) -> Result<()> {
    let Some(_instance) = platform::claim_instance()? else {
        println!("BarLens is already running");
        platform::show_message("BarLens 已經在執行。請用通知區的圖示操作。");
        return Ok(());
    };
    overlay::register_class()?;
    // Declared before the controller, so that waiting for the browser happens after the controller
    // is gone. The watchdog would otherwise take the wait for a hang.
    let mut application;
    let controller = create_controller()?;
    let window = controller.0.0 as isize;
    application = Application {
        controller: controller.0,
        tray: TrayIcon::new(controller.0, TRAY_ICON_USED),
        renderer: Renderer::new()?,
        monitor: taskbar::monitor(controller.0, TASKBAR_CHANGED),
        taskbars: Taskbars::default(),
        host: None,
        instrument: platform::read_setting(INSTRUMENT_SETTING),
        wheel: Wheel::default(),
        calendar: holidays::load(Day::at(now())),
        fugle: Fugle::start(move || post(HWND(window as _), QUOTES_CHANGED)),
        provider: MarketProviderStatus::Unknown,
        video: video.map(|request| Video::play(request, None, controller.0, VIDEO_CHANGED)),
        overlay: None,
        chart_place: Place::load_chart(),
        video_place: Place::load_video(),
        video_area: None,
        followed: None,
        tabs: None,
        controls: None,
    };
    application.remeasure();
    for (timer, interval) in [
        (CHART_TIMER, CHART_INTERVAL_MILLISECONDS),
        (HOVER_TIMER, HOVER_INTERVAL_MILLISECONDS),
    ] {
        // SAFETY: The controller window belongs to this thread and there is no callback.
        if unsafe { SetTimer(Some(controller.0), timer, interval, None) } == 0 {
            return Err(Error::from_thread());
        }
    }
    autostart::update();
    holidays::keep_updated(move || post(HWND(window as _), HOLIDAYS_CHANGED));
    // Last, so that a slow start does not count as a hang.
    watchdog::start()?;
    let mut message = MSG::default();
    let outcome = loop {
        // SAFETY: `message` is a valid output pointer.
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => break Ok(()),
            -1 => break Err(Error::from_thread()),
            _ => {}
        }
        match message.message {
            TASKBAR_CHANGED | SETTINGS_CHANGED if message.hwnd == controller.0 => {
                application.update();
            }
            TASKBAR_RECREATED if message.hwnd == controller.0 => {
                println!("taskbar recreated");
                application.tray.restore();
                application.remeasure();
            }
            OPEN_MENU if message.hwnd == controller.0 => {
                application.request_menu();
            }
            TABS_LISTED if message.hwnd == controller.0 => {
                if let Some(tabs) = application.take_tabs(false)
                    && application.open_menu(tabs)
                {
                    break Ok(());
                }
            }
            WM_TIMER if message.hwnd == controller.0 && message.wParam.0 == MENU_TIMER => {
                let tabs = application.take_tabs(true);
                if tabs.is_some_and(|tabs| application.open_menu(tabs)) {
                    break Ok(());
                }
            }
            AUTOSTART_FAILED if message.hwnd == controller.0 => {
                application.report_autostart_failure();
            }
            HOLIDAYS_CHANGED if message.hwnd == controller.0 => {
                application.calendar = holidays::load(Day::at(now()));
                application.refresh_widget();
            }
            QUOTES_CHANGED if message.hwnd == controller.0 => application.update_quotes(),
            WM_INPUT if message.hwnd == controller.0 => {
                application.turn_wheel(wheel::turned(message.lParam).unwrap_or(0));
                // SAFETY: `message` was filled in by GetMessageW. Windows frees the input there.
                unsafe { DispatchMessageW(&message) };
            }
            WM_MOUSEWHEEL if application.is_widget(message.hwnd) => {
                application.turn_wheel(i32::from((message.wParam.0 >> 16) as i16));
            }
            VIDEO_CHANGED if message.hwnd == controller.0 => application.update_video(),
            VIDEO_CLICKED | CLOSE_VIDEO | WM_TIMER if application.is_overlay(message.hwnd) => {
                match message.message {
                    VIDEO_CLICKED => application.click_video(message.lParam),
                    CLOSE_VIDEO => application.close_video(),
                    _ => application.refresh_overlay(),
                }
            }
            WM_TIMER if message.hwnd == controller.0 && message.wParam.0 == CHART_TIMER => {
                application.refresh_widget();
            }
            WM_TIMER if message.hwnd == controller.0 && message.wParam.0 == HOVER_TIMER => {
                application.follow_pointer();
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
    };
    application.tray.remove();
    outcome
}
