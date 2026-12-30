//! Brings the widgets, the video, the quotes and the menu together on the UI thread.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, MSG, PostQuitMessage,
    RegisterWindowMessageW, TranslateMessage, WM_APP, WM_CANCELMODE, WM_CLOSE, WM_INPUT,
    WM_LBUTTONUP, WM_MOUSEWHEEL, WM_NCACTIVATE, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{Error, Result, w};

use crate::autostart;
use crate::chart::Card;
use crate::control_bar::Control;
use crate::fugle::Fugle;
use crate::history::HistoryReader;
use crate::holidays;
use crate::host::{self, EmbeddedHost, WidgetHost};
use crate::layout::Rect;
use crate::menu::{self, MenuChoice, MenuCommand, MenuEvent, Submenus};
use crate::overlay::{self, CLOSE_VIDEO, OverlayHost, Source, VIDEO_CLICKED};
use crate::picker::{
    self, Category, Choice, Entries, Entry, PICKER_CHOSEN, PICKER_CLOSED, PICKER_RELEASED, Picker,
};
use crate::placement::{self, Place};
use crate::platform::{self, post, start_timer};
use crate::preview::{self, SourceStatus, WindowSource};
use crate::quotes::{self, Instrument, MarketProviderStatus};
use crate::render::Renderer;
use crate::season::{Episode, Season};
use crate::sessions::{Calendar, Day};
use crate::tabs::{self, TabId};
use crate::taskbar::{self, TaskbarMonitor, Taskbars};
use crate::tray::TrayIcon;
use crate::video::{Video, VideoChoice, VideoCommand, VideoControls, VideoEvent, VideoRequest};
use crate::watchdog;
use crate::wheel::{self, Wheel};
use crate::window::{self, CONTROLLER_CLASS, Window};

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
const SEASON_CHANGED: u32 = WM_APP + 10;
const HISTORY_READ: u32 = WM_APP + 11;

const INSTRUMENT_SETTING: &str = "Instrument";
/// In percent.
const VOLUME_STEP: i8 = 10;
/// For one notch of the wheel.
const WHEEL_VOLUME_STEP: isize = 5;

const RETRY_TIMER: usize = 1;
const RETRY_DELAY_MILLISECONDS: u32 = 1000;
const CHART_TIMER: usize = 2;
const CHART_INTERVAL_MILLISECONDS: u32 = 10_000;
const HOVER_TIMER: usize = 3;
const HOVER_INTERVAL_MILLISECONDS: u32 = 200;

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
    /// The window in which the user chooses a video.
    picker: Option<Picker>,
    /// Where the tabs for the picker arrive.
    tabs: Option<Receiver<Entries>>,
    season: Season,
    // Its drop waits for the browser as well.
    history: Option<HistoryReader>,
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
            if let Err(error) = start_timer(self.controller, RETRY_TIMER, RETRY_DELAY_MILLISECONDS)
            {
                eprintln!("cannot schedule a retry: {error}");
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
            && let Err(error) = host.redraw(&self.renderer, card)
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
        if self
            .overlay
            .as_mut()
            .is_some_and(OverlayHost::follow_pointer)
        {
            self.refresh_overlay();
        }
        let is_hovered = self.host.as_ref().is_some_and(EmbeddedHost::is_hovered);
        // Then only the window below the pointer hears of the wheel.
        let is_blocked = is_hovered && platform::is_raw_input_blocked();
        self.wheel
            .listen(self.controller, is_hovered && !is_blocked);
        if let Some(host) = &mut self.host {
            host.catch_mouse(is_blocked);
        }
        if let Some(host) = &self.host
            && host.looks_hovered() == Some(!is_hovered)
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
        let reusable = self.host.take().filter(|host| host.is_on(taskbar.window));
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
        // Both use the browser of BarLens. The next video waits for them.
        let mut previous = (self.video.take(), self.history.take());
        if let Some(video) = &mut previous.0 {
            video.stop();
        }
        if let Some(history) = &mut previous.1 {
            history.stop();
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
        matches!(&self.host, Some(host) if host.window() == window)
    }

    fn is_picker(&self, window: HWND) -> bool {
        matches!(&self.picker, Some(picker) if picker.window() == window)
    }

    fn is_overlay(&self, window: HWND) -> bool {
        matches!(&self.overlay, Some(overlay) if overlay.window() == window)
    }

    fn click_video(&mut self, position: LPARAM) {
        if let Some(source) = self.previewed() {
            if source.status() == SourceStatus::Closed {
                self.open_picker(Some(Category::Windows));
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
            Some(Control::Prompt(prompt)) => self.control_video(VideoCommand::Answer(prompt)),
            Some(Control::Close) => self.close_video(),
            Some(Control::ToggleSize) | None => self.refresh_overlay(),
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
            if let Some(overlay) = &mut self.overlay {
                overlay.set_controls(*controls);
            }
            self.control_video(command);
            self.refresh_overlay();
        }
    }

    /// Turning the wheel away from the user makes the video louder.
    fn turn_wheel_on_video(&mut self, amount: i32) {
        let steps = -self.wheel.turn(amount) * WHEEL_VOLUME_STEP;
        if steps != 0 {
            self.change_volume(steps.clamp(-100, 100) as i8);
        }
    }

    /// Follows a choice that needs nothing but the lists of the menu.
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
            MenuChoice::Instrument(index) => self.show_instrument(&instruments[index]),
            MenuChoice::Command(command) => self.follow_command(command),
        }
    }

    fn follow_command(&mut self, command: MenuCommand) {
        match command {
            MenuCommand::PlayClipboard => self.play_video(VideoChoice::Clipboard),
            MenuCommand::TakeOver => self.play_video(VideoChoice::TakeOver),
            MenuCommand::ChooseVideo => self.open_picker(None),
            MenuCommand::TogglePlaying => self.control_video(VideoCommand::TogglePlaying),
            MenuCommand::ToggleMute => self.control_video(VideoCommand::ToggleMute),
            MenuCommand::VolumeUp => self.change_volume(VOLUME_STEP),
            MenuCommand::VolumeDown => self.change_volume(-VOLUME_STEP),
            MenuCommand::CloseVideo => self.close_video(),
            MenuCommand::SetUpBrowser => self.play_video(VideoChoice::SetUp),
            MenuCommand::ToggleAutostart => self.toggle_autostart(),
            MenuCommand::SetWatchlist => self.fugle.show_watchlist_window(),
            MenuCommand::SetKey => self.fugle.show_key_window(),
            // `open_menu` reports it.
            MenuCommand::Quit => {}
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

    /// Shows the window with the choices, which arrive while it is open.
    fn open_picker(&mut self, category: Option<Category>) {
        if self.picker.is_none() {
            match Picker::open() {
                Ok(picker) => {
                    self.picker = Some(picker);
                    self.offer_history("讀取動畫瘋帳號的觀看紀錄（約 10 秒）".into());
                }
                Err(error) => {
                    eprintln!("cannot show the choices: {error}");
                    self.tray.show_error("無法選擇影片", &error.message());
                    return;
                }
            }
        }
        self.season.request();
        self.request_tabs();
        self.list_season();
        self.list_windows();
        if let Some(picker) = &self.picker {
            picker.show(category);
        }
    }

    /// Asks the browsers in the background, because one that hangs would block.
    fn request_tabs(&mut self) {
        let (sender, tabs) = channel();
        self.tabs = Some(tabs);
        let controller = self.controller.0 as isize;
        let followed = self.followed.clone();
        std::thread::spawn(move || {
            let tabs = tabs::video_tabs().map_err(|error| {
                eprintln!("cannot list the tabs: {error}");
                "無法讀取瀏覽器的分頁"
            });
            let entry = |(tab, title)| Entry {
                text: title,
                detail: String::new(),
                is_current: Some(&tab) == followed.as_ref(),
                choice: Choice::Tab(tab),
            };
            let entries = tabs.and_then(|tabs| {
                if tabs.is_empty() {
                    return Err("瀏覽器中沒有 YouTube 或 Twitch 的分頁");
                }
                Ok(tabs.into_iter().map(entry).collect())
            });
            // Fails when a later request has replaced this one.
            let _ = sender.send(entries);
            post(HWND(controller as _), TABS_LISTED);
        });
    }

    fn list_tabs(&mut self) {
        if let Some(entries) = self.tabs.as_ref().and_then(|tabs| tabs.try_recv().ok()) {
            self.tabs = None;
            if let Some(picker) = &self.picker {
                picker.set_entries(Category::Tabs, entries);
            }
        }
    }

    fn list_season(&mut self) {
        if let Some(picker) = &self.picker {
            let episodes = self.season.episodes();
            let entries = episodes.map(|episodes| episodes.iter().map(episode_entry).collect());
            picker.set_entries(Category::Season, entries);
        }
    }

    /// Shows nothing but an entry that reads the history.
    fn offer_history(&self, text: String) {
        if let Some(picker) = &self.picker {
            let entry = Entry {
                text,
                detail: String::new(),
                is_current: false,
                choice: Choice::ReadHistory,
            };
            picker.set_entries(Category::History, Ok(vec![entry]));
        }
    }

    fn read_history(&mut self) {
        if matches!(&self.video, Some(video) if !video.is_stopping()) {
            self.offer_history("影片播放中無法讀取，請先關閉影片。按這裡重試".into());
            return;
        }
        let previous = self.history.take();
        self.history = Some(HistoryReader::start(
            previous,
            self.controller,
            HISTORY_READ,
        ));
        if let Some(picker) = &self.picker {
            picker.set_entries(Category::History, Err("讀取中…"));
        }
    }

    fn list_history(&mut self) {
        let Some(outcome) = self.history.as_ref().and_then(HistoryReader::outcome) else {
            return;
        };
        // The worker has nothing left to do, so dropping it does not block.
        self.history = None;
        match outcome {
            Ok(episodes) => {
                if let Some(picker) = &self.picker {
                    let entries = episodes.iter().map(episode_entry).collect();
                    picker.set_entries(Category::History, Ok(entries));
                }
            }
            Err(error) => {
                eprintln!("cannot read the history: {error}");
                self.offer_history(format!("{}按這裡重試", error.message()));
            }
        }
    }

    fn list_windows(&self) {
        if let Some(picker) = &self.picker {
            let entry = |(source, title)| Entry {
                text: title,
                detail: String::new(),
                is_current: Some(&source) == self.previewed(),
                choice: Choice::Window(source),
            };
            let entries = preview::sources().into_iter().map(entry).collect();
            picker.set_entries(Category::Windows, Ok(entries));
        }
    }

    fn close_picker(&mut self) {
        self.picker = None;
        if let Some(history) = &mut self.history {
            history.stop();
        }
    }

    fn follow_choice(&mut self) {
        let choice = self.picker.as_ref().and_then(Picker::take_choice);
        if choice == Some(Choice::ReadHistory) {
            self.read_history();
            return;
        }
        self.close_picker();
        match choice {
            Some(Choice::Episode(link)) => self.play_video(VideoChoice::Link(link)),
            Some(Choice::Tab(tab)) if self.followed.as_ref() != Some(&tab) => {
                self.play_video(VideoChoice::Follow(tab));
            }
            Some(Choice::Window(source)) => self.preview_window(source),
            _ => return,
        }
        self.remeasure();
        self.update();
    }

    /// Returns whether the user wants to quit.
    fn open_menu(&mut self) -> bool {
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
        // The list may change while the menu is open.
        let instruments = self.fugle.instruments();
        let shown = self.shown_instrument();
        let submenus = Submenus {
            video_places,
            chart_places,
            instruments: instruments
                .iter()
                .map(|instrument| (instrument.name.to_string(), instrument.id == shown.id))
                .collect(),
        };
        let choice = menu::show(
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
        match choice {
            Some(MenuChoice::Command(MenuCommand::Quit)) => return true,
            Some(choice) => self.adjust(choice, &places, &instruments),
            None => {}
        }
        self.catch_up();
        false
    }

    /// Makes up for the messages that got lost while Windows ran a message loop of its own.
    fn catch_up(&mut self) {
        self.list_tabs();
        self.list_history();
        self.remeasure();
        self.update_video();
        self.update_quotes();
        self.update();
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

fn episode_entry(episode: &Episode) -> Entry {
    Entry {
        text: episode.text.clone(),
        detail: episode.detail.clone(),
        is_current: false,
        choice: Choice::Episode(episode.link.clone()),
    }
}

/// In seconds since 1970 in UTC.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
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
        WM_CANCELMODE | WM_NCACTIVATE if wparam.0 == 0 && menu::should_stay_open() => {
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

pub fn run(video: Option<VideoRequest>) -> Result<()> {
    let Some(_instance) = platform::claim_instance()? else {
        println!("BarLens is already running");
        platform::show_message("BarLens 已經在執行。請用通知區的圖示操作。");
        return Ok(());
    };
    window::register_class(CONTROLLER_CLASS, controller_procedure)?;
    host::register_class()?;
    overlay::register_class()?;
    picker::register_class()?;
    // Declared before the controller, so that waiting for the browser happens after the controller
    // is gone. The watchdog would otherwise take the wait for a hang.
    let mut application;
    // Not a message-only window, because those do not receive the TaskbarCreated broadcast.
    let controller = Window::new(
        CONTROLLER_CLASS,
        WS_EX_TOOLWINDOW,
        WS_POPUP,
        Rect::default(),
        None,
    )?;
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
        video: video.map(|request| Video::play(request, (), controller.0, VIDEO_CHANGED)),
        overlay: None,
        chart_place: Place::load_chart(),
        video_place: Place::load_video(),
        video_area: None,
        followed: None,
        picker: None,
        tabs: None,
        season: Season::new(controller.0, SEASON_CHANGED),
        history: None,
        controls: None,
    };
    application.remeasure();
    for (timer, interval) in [
        (CHART_TIMER, CHART_INTERVAL_MILLISECONDS),
        (HOVER_TIMER, HOVER_INTERVAL_MILLISECONDS),
    ] {
        start_timer(controller.0, timer, interval)?;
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
                if application.open_menu() {
                    break Ok(());
                }
            }
            TABS_LISTED if message.hwnd == controller.0 => application.list_tabs(),
            SEASON_CHANGED if message.hwnd == controller.0 => application.list_season(),
            HISTORY_READ if message.hwnd == controller.0 => application.list_history(),
            PICKER_CHOSEN if application.is_picker(message.hwnd) => application.follow_choice(),
            PICKER_CLOSED if application.is_picker(message.hwnd) => application.close_picker(),
            PICKER_RELEASED if application.is_picker(message.hwnd) => application.catch_up(),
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
            WM_MOUSEWHEEL if application.is_overlay(message.hwnd) => {
                application.turn_wheel_on_video(i32::from((message.wParam.0 >> 16) as i16));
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
                application.season.keep_updated(now());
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
