//! The menu of the notification area icon.

use std::cell::Cell;
use std::ptr::null_mut;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBITMAP, InvalidateRect};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CheckMenuItem, CreatePopupMenu, DestroyMenu, FindWindowExW,
    GetCursorPos, GetForegroundWindow, GetMenuItemCount, GetMenuItemID, GetMenuState,
    GetWindowThreadProcessId, HHOOK, HMENU, MENU_ITEM_STATE, MENUINFO, MENUITEMINFOW,
    MF_BYPOSITION, MF_CHECKED, MF_GRAYED, MF_HILITE, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, MFS_DISABLED, MFS_ENABLED, MIIM_BITMAP, MIIM_ID, MIIM_STATE, MIIM_STRING,
    MIM_STYLE, MNS_CHECKORBMP, MSG, MSGF_MENU, MenuItemFromPoint, SM_CXSMICON, SetForegroundWindow,
    SetMenuInfo, SetMenuItemInfoW, SetWindowsHookExW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, UnhookWindowsHookEx, WH_MSGFILTER, WM_APP, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result, w};

use crate::autostart;
use crate::glyph::Glyph;
use crate::platform;
use crate::video::VideoControls;
use crate::wheel::Wheel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCommand {
    TakeOver = 1,
    PlayClipboard,
    TogglePlaying,
    ToggleMute,
    VolumeUp,
    VolumeDown,
    CloseVideo,
    SetUpBrowser,
    SetWatchlist,
    SetKey,
    ToggleAutostart,
    Quit,
}

/// The numbers are positions in the lists given to `show`.
pub enum MenuChoice {
    Command(MenuCommand),
    VideoPlace(usize),
    ChartPlace(usize),
    Tab(usize),
    Episode(usize),
    Window(usize),
    Instrument(usize),
}

/// What happens while the menu stays open.
pub enum MenuEvent {
    Adjustment(MenuChoice),
    /// A message of BarLens to the window of the menu, which would get lost otherwise.
    Message(u32),
}

/// The first identifier of the places. Smaller ones belong to `MenuCommand`.
const FIRST_VIDEO_PLACE: usize = 100;
const FIRST_CHART_PLACE: usize = 200;
const FIRST_INSTRUMENT: usize = 300;
const FIRST_TAB: usize = 600;
const FIRST_EPISODE: usize = 900;
const FIRST_WINDOW: usize = 1000;
/// The item below the episodes. No list is long enough to use this one.
const NEXT_PAGE: usize = FIRST_EPISODE - 1;
const EPISODES_PER_PAGE: usize = 10;
const RETURN_KEY: usize = 0x0d;
const PAGE_UP_KEY: usize = 0x21;
const PAGE_DOWN_KEY: usize = 0x22;

/// A text and whether it is the current choice.
pub type MenuItem = (String, bool);

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: The menu is owned and destroyed once.
        if let Err(error) = unsafe { DestroyMenu(self.0) } {
            eprintln!("cannot destroy the menu: {error}");
        }
    }
}

/// Keeps the menu from giving `&` and tabs a meaning. Titles and names come from others.
fn literal(text: &str) -> String {
    text.replace('&', "&&").replace('\t', " ")
}

/// Builds the menus and keeps the symbols, which have to outlive them.
struct MenuBuilder {
    glyphs: Vec<Glyph>,
    glyph_size: i32,
    is_light: bool,
    commands: Vec<MenuCommand>,
}

impl MenuBuilder {
    fn menu() -> Result<Menu> {
        let style = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_STYLE,
            // Check marks and symbols share one column.
            dwStyle: MNS_CHECKORBMP,
            ..Default::default()
        };
        // SAFETY: The menu is owned, and `style` outlives the call.
        unsafe {
            let menu = Menu(CreatePopupMenu()?);
            SetMenuInfo(menu.0, &style)?;
            Ok(menu)
        }
    }

    fn separator(menu: &Menu) -> Result<()> {
        // SAFETY: The menu exists.
        unsafe { AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null()) }
    }

    /// Adds `items` with identifiers from `first` and a line after every `group_size`.
    fn choices(menu: &Menu, items: &[MenuItem], first: usize, group_size: usize) -> Result<()> {
        for (index, (text, is_chosen)) in items.iter().enumerate() {
            if index > 0 && index % group_size == 0 {
                Self::separator(menu)?;
            }
            let flags = if *is_chosen { MF_CHECKED } else { MF_STRING };
            // SAFETY: The text outlives the call, which copies it.
            unsafe { AppendMenuW(menu.0, flags, first + index, &HSTRING::from(literal(text)))? };
        }
        Ok(())
    }

    /// Adds a text that cannot be chosen.
    fn note(menu: &Menu, text: &str) -> Result<()> {
        // SAFETY: The text outlives the call, which copies it.
        unsafe { AppendMenuW(menu.0, MF_GRAYED, 0, &HSTRING::from(text)) }
    }

    fn command(
        &mut self,
        menu: &Menu,
        command: MenuCommand,
        symbol: char,
        text: PCWSTR,
    ) -> Result<()> {
        // SAFETY: The text is static.
        unsafe { AppendMenuW(menu.0, MF_STRING, command as usize, text)? };
        self.commands.push(command);
        self.add_symbol(menu, symbol);
        Ok(())
    }

    /// A command that is on or off. The check mark takes the place of the symbol.
    fn switch(
        &mut self,
        menu: &Menu,
        command: MenuCommand,
        is_on: bool,
        symbol: char,
        text: PCWSTR,
    ) -> Result<()> {
        if !is_on {
            return self.command(menu, command, symbol, text);
        }
        // SAFETY: The text is static.
        unsafe { AppendMenuW(menu.0, MF_CHECKED, command as usize, text)? };
        self.commands.push(command);
        Ok(())
    }

    /// Hands `submenu` over to `menu`, which destroys it.
    fn submenu(&mut self, menu: &Menu, submenu: Menu, symbol: char, text: PCWSTR) -> Result<HMENU> {
        // SAFETY: Both menus exist and the text is static.
        unsafe {
            let state = if GetMenuItemCount(Some(submenu.0)) == 0 {
                MF_GRAYED
            } else {
                MF_STRING
            };
            AppendMenuW(menu.0, MF_POPUP | state, submenu.0.0 as usize, text)?;
        }
        let handle = submenu.0;
        std::mem::forget(submenu);
        self.add_symbol(menu, symbol);
        Ok(handle)
    }

    /// Puts `symbol` beside the last item.
    fn add_symbol(&mut self, menu: &Menu, symbol: char) {
        let Some(symbol) = self.symbol(symbol) else {
            return;
        };
        // SAFETY: The menu exists.
        let last = unsafe { GetMenuItemCount(Some(menu.0)) } - 1;
        if let Err(error) = set_symbol(menu.0, last as u32, symbol) {
            eprintln!("cannot add a symbol to the menu: {error}");
        }
    }

    /// The menu also works without it.
    fn symbol(&mut self, symbol: char) -> Option<HBITMAP> {
        let glyph = Glyph::new(symbol, self.glyph_size, self.is_light)
            .inspect_err(|error| eprintln!("cannot draw a symbol of the menu: {error}"))
            .ok()?;
        let bitmap = glyph.0;
        self.glyphs.push(glyph);
        Some(bitmap)
    }
}

/// What the item with this identifier adjusts, for items that leave the menu open.
fn adjustment(identifier: usize) -> Option<MenuChoice> {
    const VOLUME_UP: usize = MenuCommand::VolumeUp as usize;
    const VOLUME_DOWN: usize = MenuCommand::VolumeDown as usize;
    const AUTOSTART: usize = MenuCommand::ToggleAutostart as usize;
    match identifier {
        VOLUME_UP => Some(MenuChoice::Command(MenuCommand::VolumeUp)),
        VOLUME_DOWN => Some(MenuChoice::Command(MenuCommand::VolumeDown)),
        AUTOSTART => Some(MenuChoice::Command(MenuCommand::ToggleAutostart)),
        FIRST_VIDEO_PLACE..FIRST_CHART_PLACE => {
            Some(MenuChoice::VideoPlace(identifier - FIRST_VIDEO_PLACE))
        }
        FIRST_CHART_PLACE..FIRST_INSTRUMENT => {
            Some(MenuChoice::ChartPlace(identifier - FIRST_CHART_PLACE))
        }
        FIRST_INSTRUMENT..FIRST_TAB => Some(MenuChoice::Instrument(identifier - FIRST_INSTRUMENT)),
        _ => None,
    }
}

/// The menu with the episodes, which shows some of them at a time.
struct EpisodePages<'a> {
    menu: HMENU,
    episodes: &'a [MenuItem],
    page: usize,
    wheel: Wheel,
}

impl<'a> EpisodePages<'a> {
    fn new(menu: &Menu, episodes: &'a [MenuItem]) -> Result<Self> {
        let first_page = &episodes[..episodes.len().min(EPISODES_PER_PAGE)];
        MenuBuilder::choices(menu, first_page, FIRST_EPISODE, usize::MAX)?;
        let pages = Self {
            menu: menu.0,
            episodes,
            page: 0,
            wheel: Wheel::default(),
        };
        if pages.count() > 1 {
            MenuBuilder::separator(menu)?;
            let text = HSTRING::from(pages.label());
            // SAFETY: The text outlives the call, which copies it.
            unsafe { AppendMenuW(menu.0, MF_STRING, NEXT_PAGE, &text)? };
        }
        Ok(pages)
    }

    fn count(&self) -> usize {
        self.episodes.len().div_ceil(EPISODES_PER_PAGE)
    }

    /// As wide as the widest episode, because Windows does not resize an open menu.
    fn label(&self) -> String {
        let label = format!(
            "下一頁（{}／{}，可用滾輪換頁）",
            self.page + 1,
            self.count()
        );
        let widths = self.episodes.iter().map(|(text, _)| text_width(text));
        let missing = widths.max().unwrap_or(0).saturating_sub(text_width(&label));
        label + &"\u{3000}".repeat(missing.div_ceil(2))
    }

    /// Turns the page if `message` asks for it. Returns whether the menu must not see it.
    fn handle(&mut self, message: &MSG) -> bool {
        let steps = match message.message {
            WM_MOUSEWHEEL => {
                // SAFETY: The menu exists while it is on the screen.
                if unsafe { MenuItemFromPoint(None, self.menu, message.pt) } < 0 {
                    return false;
                }
                self.wheel.turn(i32::from((message.wParam.0 >> 16) as i16))
            }
            WM_KEYDOWN if highlighted_item(self.menu).is_some() => match message.wParam.0 {
                PAGE_UP_KEY => -1,
                PAGE_DOWN_KEY => 1,
                _ => return false,
            },
            _ => return false,
        };
        let page = self.page.saturating_add_signed(steps);
        self.show(page.min(self.count().saturating_sub(1)));
        true
    }

    fn show_next(&mut self) {
        self.show((self.page + 1) % self.count());
    }

    fn show(&mut self, page: usize) {
        if page == self.page {
            return;
        }
        self.page = page;
        let first = page * EPISODES_PER_PAGE;
        for row in 0..EPISODES_PER_PAGE {
            let (text, state) = match self.episodes.get(first + row) {
                Some((text, _)) => (literal(text), MFS_ENABLED),
                None => (String::new(), MFS_DISABLED),
            };
            set_item(self.menu, row, FIRST_EPISODE + first + row, &text, state);
        }
        // Below the line.
        let row = EPISODES_PER_PAGE + 1;
        set_item(self.menu, row, NEXT_PAGE, &self.label(), MFS_ENABLED);
        repaint_menus();
    }
}

/// About how many Latin letters fit into the space of `text`.
fn text_width(text: &str) -> usize {
    text.chars()
        .map(|character| if character.is_ascii() { 1 } else { 2 })
        .sum()
}

fn set_item(menu: HMENU, row: usize, identifier: usize, text: &str, state: MENU_ITEM_STATE) {
    let mut text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_STRING | MIIM_ID | MIIM_STATE,
        fState: state,
        wID: identifier as u32,
        dwTypeData: PWSTR(text.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: The text ends with 0 and outlives the call, which copies it.
    if let Err(error) = unsafe { SetMenuItemInfoW(menu, row as u32, true, &info) } {
        eprintln!("cannot change an item of the menu: {error}");
    }
}

fn highlighted_item(menu: HMENU) -> Option<u32> {
    // SAFETY: A stale menu only makes the calls fail.
    unsafe {
        (0..GetMenuItemCount(Some(menu)).max(0) as u32)
            .find(|index| GetMenuState(menu, *index, MF_BYPOSITION) & MF_HILITE.0 != 0)
    }
}

/// The menu on the screen. Windows closes a menu with every choice, so choices that should leave
/// it open are taken out of the menu's own message loop.
struct OpenMenu<'a> {
    window: HWND,
    /// The menus with choices that leave them open. Submenus come before the menu they belong to,
    /// where their item is highlighted as well.
    adjustable: [HMENU; 6],
    episodes: Option<EpisodePages<'a>>,
    /// What the item shows without a check mark.
    autostart_symbol: Option<HBITMAP>,
    on_event: &'a mut dyn FnMut(MenuEvent),
    /// Whether the menu does not know that a mouse button is down.
    has_hidden_press: bool,
}

impl OpenMenu<'_> {
    /// Returns whether the menu must not see `message`.
    fn handle(&mut self, message: &MSG) -> bool {
        if message.hwnd == self.window && (WM_APP..0xc000).contains(&message.message) {
            (self.on_event)(MenuEvent::Message(message.message));
            return false;
        }
        if let Some(episodes) = &mut self.episodes
            && episodes.handle(message)
        {
            return true;
        }
        // A menu that sees only one half of a click does not close any more.
        if matches!(message.message, WM_LBUTTONUP | WM_RBUTTONUP) {
            return std::mem::take(&mut self.has_hidden_press);
        }
        let is_press = matches!(
            message.message,
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
        );
        // SAFETY: The menus exist while they are on the screen.
        let chosen = self.adjustable.into_iter().find_map(|menu| unsafe {
            let index = match message.message {
                _ if is_press => u32::try_from(MenuItemFromPoint(None, menu, message.pt)).ok(),
                WM_KEYDOWN if message.wParam.0 == RETURN_KEY => highlighted_item(menu),
                _ => None,
            }?;
            Some((menu, index))
        });
        let Some((menu, index)) = chosen else {
            return false;
        };
        // SAFETY: As above.
        let (identifier, state) = unsafe {
            (
                GetMenuItemID(menu, index as i32),
                GetMenuState(menu, index, MF_BYPOSITION),
            )
        };
        if state & MF_GRAYED.0 != 0 {
            return false;
        }
        if identifier as usize == NEXT_PAGE
            && let Some(episodes) = &mut self.episodes
        {
            episodes.show_next();
            self.has_hidden_press = is_press;
            return true;
        }
        let Some(choice) = adjustment(identifier as usize) else {
            return false;
        };
        match choice {
            MenuChoice::Command(MenuCommand::ToggleAutostart) => {
                let is_on = state & MF_CHECKED.0 == 0;
                check(menu, index, is_on);
                let symbol = self.autostart_symbol.filter(|_| !is_on);
                if let Err(error) = set_symbol(menu, index, symbol.unwrap_or_default()) {
                    eprintln!("cannot change the symbol of a menu item: {error}");
                }
            }
            MenuChoice::Command(_) => {}
            // One of several.
            _ => {
                // SAFETY: As above.
                let count = unsafe { GetMenuItemCount(Some(menu)) } as u32;
                for other in 0..count {
                    check(menu, other, other == index);
                }
            }
        }
        repaint_menus();
        (self.on_event)(MenuEvent::Adjustment(choice));
        self.has_hidden_press = is_press;
        true
    }
}

fn check(menu: HMENU, index: u32, is_checked: bool) {
    let state = if is_checked { MF_CHECKED } else { MF_UNCHECKED };
    // SAFETY: A stale menu only makes the call fail.
    unsafe { CheckMenuItem(menu, index, (MF_BYPOSITION | state).0) };
}

fn repaint_menus() {
    let mut window = None;
    // SAFETY: Only repaints. A stale window ends the search.
    unsafe {
        while let Ok(next) = FindWindowExW(None, window, w!("#32768"), None) {
            let _ = InvalidateRect(Some(next), None, true);
            window = Some(next);
        }
    }
}

/// Null removes the symbol.
fn set_symbol(menu: HMENU, index: u32, symbol: HBITMAP) -> Result<()> {
    let info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_BITMAP,
        hbmpItem: symbol,
        ..Default::default()
    };
    // SAFETY: A stale menu only makes the call fail. `MenuBuilder` keeps the bitmap longer than
    // the menu.
    unsafe { SetMenuItemInfoW(menu, index, true, &info) }
}

thread_local! {
    /// Null unless `MenuFilter` exists.
    static OPEN_MENU: Cell<*mut OpenMenu<'static>> = const { Cell::new(null_mut()) };
    /// The browser that plays the video while the menu is open.
    static BROWSER: Cell<Option<HWND>> = const { Cell::new(None) };
}

/// Whether the open menu lost the keyboard focus only to the browser, which needs it for a moment
/// to change the volume. Windows would close the menu.
pub fn should_stay_open() -> bool {
    // SAFETY: Validates the handles and returns 0 for a stale one. The browser can bring another of
    // its windows to the front than the one with the video.
    BROWSER.get().is_some_and(|browser| unsafe {
        let thread = GetWindowThreadProcessId(browser, None);
        thread != 0 && GetWindowThreadProcessId(GetForegroundWindow(), None) == thread
    })
}

/// Lets `OpenMenu` see the messages of this thread's menu.
struct MenuFilter(HHOOK);

impl MenuFilter {
    /// # Safety
    ///
    /// `menu` has to outlive the filter and must not be used otherwise meanwhile.
    unsafe fn new(menu: *mut OpenMenu) -> Result<Self> {
        // SAFETY: The hook is limited to this thread and removed on drop.
        let hook = unsafe {
            SetWindowsHookExW(
                WH_MSGFILTER,
                Some(filter_message),
                None,
                GetCurrentThreadId(),
            )?
        };
        OPEN_MENU.set(menu.cast());
        Ok(Self(hook))
    }
}

impl Drop for MenuFilter {
    fn drop(&mut self) {
        OPEN_MENU.set(null_mut());
        // SAFETY: The hook is removed once.
        if let Err(error) = unsafe { UnhookWindowsHookEx(self.0) } {
            eprintln!("cannot stop watching the menu: {error}");
        }
    }
}

unsafe extern "system" fn filter_message(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == MSGF_MENU as i32 {
        // Taken out for the call, so that a nested one cannot use it too.
        let menu = OPEN_MENU.replace(null_mut());
        // SAFETY: `MenuFilter` guarantees that a menu that is not null is valid. Windows passes a
        // valid message with this code.
        if let Some(open) = unsafe { menu.as_mut() } {
            let is_handled = open.handle(unsafe { &*(lparam.0 as *const MSG) });
            OPEN_MENU.set(menu);
            if is_handled {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: Forwards the unmodified arguments received from the system.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// The choices of the submenus.
pub struct Submenus {
    pub video_places: Vec<MenuItem>,
    /// The last one hides the chart.
    pub chart_places: Vec<MenuItem>,
    /// The YouTube and Twitch tabs of the browsers.
    pub tabs: Vec<MenuItem>,
    /// The episodes of this season on 動畫瘋, or why there are none.
    pub season: std::result::Result<Vec<MenuItem>, &'static str>,
    pub windows: Vec<MenuItem>,
    pub instruments: Vec<MenuItem>,
}

/// Shows the menu at the pointer and waits for the choice. Windows keeps dispatching messages to
/// window procedures meanwhile, but messages meant for the caller's message loop get lost.
/// `on_event` gets the choices that leave the menu open.
pub fn show(
    window: HWND,
    has_video: bool,
    controls: Option<VideoControls>,
    browser: Option<HWND>,
    submenus: &Submenus,
    is_previewing: bool,
    on_event: &mut dyn FnMut(MenuEvent),
) -> Result<Option<MenuChoice>> {
    let is_light = platform::is_light_taskbar();
    platform::set_menu_theme(is_light);
    // SAFETY: The window belongs to this thread.
    let glyph_size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(window)) };
    // Declared before the menus, so that it outlives them.
    let mut builder = MenuBuilder {
        glyphs: Vec::new(),
        glyph_size,
        is_light,
        commands: Vec::new(),
    };
    let menu = MenuBuilder::menu()?;

    let instruments = MenuBuilder::menu()?;
    MenuBuilder::choices(
        &instruments,
        &submenus.instruments,
        FIRST_INSTRUMENT,
        usize::MAX,
    )?;
    let instruments = builder.submenu(&menu, instruments, '\u{E9D2}', w!("走勢圖(&Q)"))?;

    let video = MenuBuilder::menu()?;
    builder.command(
        &video,
        MenuCommand::TakeOver,
        '\u{E768}',
        w!("播放瀏覽器目前的影片(&B)"),
    )?;
    let tabs = MenuBuilder::menu()?;
    MenuBuilder::choices(&tabs, &submenus.tabs, FIRST_TAB, usize::MAX)?;
    builder.submenu(&video, tabs, '\u{E895}', w!("跟隨瀏覽器分頁(&F)"))?;
    builder.command(
        &video,
        MenuCommand::PlayClipboard,
        '\u{E77F}',
        w!("播放剪貼簿中的網址(&P)"),
    )?;
    let season = MenuBuilder::menu()?;
    let episodes = match &submenus.season {
        Ok(episodes) => Some(EpisodePages::new(&season, episodes)?),
        Err(reason) => {
            MenuBuilder::note(&season, reason)?;
            None
        }
    };
    let anigamer = MenuBuilder::menu()?;
    let season = builder.submenu(&anigamer, season, '\u{E787}', w!("本季新番(&N)"))?;
    builder.submenu(&video, anigamer, '\u{E8B2}', w!("動畫瘋(&A)"))?;
    let windows = MenuBuilder::menu()?;
    MenuBuilder::choices(&windows, &submenus.windows, FIRST_WINDOW, usize::MAX)?;
    builder.submenu(&video, windows, '\u{E7C4}', w!("預覽視窗(&W)"))?;
    if has_video || is_previewing {
        MenuBuilder::separator(&video)?;
    }
    if let Some(controls) = controls {
        let (symbol, text) = if controls.is_playing {
            ('\u{E769}', w!("暫停(&U)"))
        } else {
            ('\u{E768}', w!("繼續播放(&U)"))
        };
        builder.command(&video, MenuCommand::TogglePlaying, symbol, text)?;
        if let Some(volume) = controls.volume {
            let (symbol, text) = if volume == 0 {
                ('\u{E767}', w!("取消靜音(&M)"))
            } else {
                ('\u{E74F}', w!("靜音(&M)"))
            };
            builder.command(&video, MenuCommand::ToggleMute, symbol, text)?;
            builder.command(
                &video,
                MenuCommand::VolumeUp,
                '\u{E995}',
                w!("音量加大(&I)"),
            )?;
            builder.command(
                &video,
                MenuCommand::VolumeDown,
                '\u{E993}',
                w!("音量減小(&D)"),
            )?;
        }
    }
    if has_video || is_previewing {
        let text = if is_previewing {
            w!("結束預覽(&C)")
        } else {
            w!("關閉影片(&C)")
        };
        builder.command(&video, MenuCommand::CloseVideo, '\u{E711}', text)?;
    }
    let video = builder.submenu(&menu, video, '\u{E714}', w!("影片(&V)"))?;
    MenuBuilder::separator(&menu)?;

    let settings = MenuBuilder::menu()?;
    builder.command(
        &settings,
        MenuCommand::SetWatchlist,
        '\u{E728}',
        w!("自選股票(&E)…"),
    )?;
    builder.command(
        &settings,
        MenuCommand::SetKey,
        '\u{E8D7}',
        w!("Fugle 金鑰(&K)…"),
    )?;
    builder.command(
        &settings,
        MenuCommand::SetUpBrowser,
        '\u{E774}',
        w!("影片瀏覽器(&B)…"),
    )?;
    let places = MenuBuilder::menu()?;
    MenuBuilder::choices(&places, &submenus.chart_places, FIRST_CHART_PLACE, 2)?;
    let chart_places = builder.submenu(&settings, places, '\u{E9D2}', w!("走勢圖位置(&C)"))?;
    let places = MenuBuilder::menu()?;
    MenuBuilder::choices(&places, &submenus.video_places, FIRST_VIDEO_PLACE, 2)?;
    let video_places = builder.submenu(&settings, places, '\u{E90E}', w!("影片位置(&L)"))?;
    builder.switch(
        &settings,
        MenuCommand::ToggleAutostart,
        autostart::is_enabled(),
        '\u{E7E8}',
        w!("開機時自動啟動(&A)"),
    )?;
    let autostart_symbol = builder.symbol('\u{E7E8}');
    let settings = builder.submenu(&menu, settings, '\u{E713}', w!("設定(&S)"))?;
    builder.command(&menu, MenuCommand::Quit, '\u{E711}', w!("結束 BarLens(&X)"))?;

    // SAFETY: `menu` and `open` outlive the calls, and `window` belongs to this thread.
    let choice = unsafe {
        let mut pointer = POINT::default();
        GetCursorPos(&mut pointer)?;
        // Otherwise a click elsewhere would not close the menu.
        let _ = SetForegroundWindow(window);
        let mut open = OpenMenu {
            window,
            adjustable: [
                chart_places,
                video_places,
                settings,
                instruments,
                season,
                video,
            ],
            episodes,
            autostart_symbol,
            on_event,
            has_hidden_press: false,
        };
        let _filter = MenuFilter::new(&mut open)?;
        BROWSER.set(browser);
        let choice = TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pointer.x,
            pointer.y,
            None,
            window,
            None,
        );
        BROWSER.set(None);
        choice
    };
    // Only by dragging the mouse to it.
    if choice.0 as usize == NEXT_PAGE {
        return Ok(None);
    }
    if let Some(index) = (choice.0 as usize).checked_sub(FIRST_WINDOW) {
        return Ok(Some(MenuChoice::Window(index)));
    }
    // Chosen with the letter of the item, or by dragging the mouse to it.
    if let Some(choice) = adjustment(choice.0 as usize) {
        return Ok(Some(choice));
    }
    if let Some(index) = (choice.0 as usize).checked_sub(FIRST_EPISODE) {
        return Ok(Some(MenuChoice::Episode(index)));
    }
    if let Some(index) = (choice.0 as usize).checked_sub(FIRST_TAB) {
        return Ok(Some(MenuChoice::Tab(index)));
    }
    let mut commands = builder.commands.into_iter();
    let chosen = commands.find(|command| *command as i32 == choice.0);
    Ok(chosen.map(MenuChoice::Command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_texts_literal() {
        assert_eq!(literal("R&D\tplan"), "R&&D plan");
    }

    #[test]
    fn turns_the_pages_of_episodes() {
        let episodes: Vec<MenuItem> = (0..23)
            .map(|index| (format!("第{index}集"), false))
            .collect();
        let menu = MenuBuilder::menu().unwrap();
        let mut pages = EpisodePages::new(&menu, &episodes).unwrap();
        // SAFETY: The menu exists.
        let identifier = |row| unsafe { GetMenuItemID(menu.0, row) } as usize;
        let is_empty = |row| unsafe { GetMenuState(menu.0, row, MF_BYPOSITION) } & MF_GRAYED.0 != 0;
        assert_eq!(identifier(9), FIRST_EPISODE + 9);
        assert_eq!(identifier(11), NEXT_PAGE);
        pages.show_next();
        pages.show_next();
        assert_eq!(identifier(2), FIRST_EPISODE + 22);
        assert!(!is_empty(2) && is_empty(3));
        assert_eq!(identifier(11), NEXT_PAGE);
        pages.show_next();
        assert_eq!(identifier(0), FIRST_EPISODE);
        assert!(!is_empty(3));
    }
}
