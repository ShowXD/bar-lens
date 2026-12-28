//! The notification area icon with its menu, and the clipboard text the menu refers to.

use std::cell::Cell;
use std::ptr::null_mut;

use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, InvalidateRect};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CheckMenuItem, CreateIconFromResourceEx, CreatePopupMenu,
    DestroyIcon, DestroyMenu, FindWindowExW, GetCursorPos, GetMenuItemCount, GetMenuItemID,
    GetMenuState, HHOOK, HICON, HMENU, LR_DEFAULTCOLOR, MF_BYCOMMAND, MF_BYPOSITION, MF_CHECKED,
    MF_GRAYED, MF_HILITE, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MSGF_MENU,
    MenuItemFromPoint, SetForegroundWindow, SetWindowsHookExW, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, UnhookWindowsHookEx, WH_MSGFILTER, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

use crate::autostart;
use crate::video::VideoControls;

const ICON_ID: u32 = 1;
const ICON_SIZE: i32 = 32;
const ICON_FORMAT_VERSION: u32 = 0x0003_0000;
/// Longer than any video link; protects against copying a huge text for nothing.
const MAXIMUM_TEXT_LENGTH: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCommand {
    TakeOver = 1,
    Follow,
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

pub enum MenuChoice {
    Command(MenuCommand),
    /// The index into the places given to `show_menu`.
    Place(usize),
    /// The index into the windows given to `show_menu`.
    Window(usize),
    /// The index into the instruments given to `show_menu`.
    Instrument(usize),
}

/// The first identifier of the places. Smaller ones belong to `MenuCommand`.
const FIRST_PLACE: usize = 100;
const FIRST_INSTRUMENT: usize = 200;
const FIRST_WINDOW: usize = 1000;
const RETURN_KEY: usize = 0x0d;

/// A text and whether it is the current choice.
pub type MenuItem = (String, bool);

pub struct TrayIcon {
    window: HWND,
    message: u32,
}

impl TrayIcon {
    /// Explorer posts `message` to `window` when the user uses the icon.
    pub fn new(window: HWND, message: u32) -> Self {
        let icon = Self { window, message };
        icon.restore();
        icon
    }

    /// Adds the icon. Explorer forgets it when it restarts.
    pub fn restore(&self) {
        let mut data = self.data(NIF_ICON | NIF_MESSAGE | NIF_TIP);
        data.uCallbackMessage = self.message;
        copy_text(&mut data.szTip, "BarLens");
        match create_icon() {
            // Explorer keeps its own copy, so the icon can be destroyed afterwards.
            Ok(icon) => {
                data.hIcon = icon;
                self.send(NIM_ADD, &data);
                // SAFETY: The icon is owned and destroyed once.
                if let Err(error) = unsafe { DestroyIcon(icon) } {
                    eprintln!("cannot destroy the tray icon: {error}");
                }
            }
            Err(error) => eprintln!("cannot create the tray icon: {error}"),
        }
    }

    /// Must run while the window still exists. Otherwise the icon stays until it is hovered.
    pub fn remove(&self) {
        self.send(NIM_DELETE, &self.data(Default::default()));
    }

    /// Shows a notification, which does not take the keyboard focus.
    pub fn show_error(&self, title: &str, text: &str) {
        let mut data = self.data(NIF_INFO);
        data.dwInfoFlags = NIIF_WARNING;
        copy_text(&mut data.szInfoTitle, title);
        copy_text(&mut data.szInfo, text);
        self.send(NIM_MODIFY, &data);
    }

    fn data(&self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: ICON_ID,
            uFlags: flags,
            ..Default::default()
        }
    }

    fn send(&self, action: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) {
        // SAFETY: `data` is initialized with its size and outlives the call.
        if !unsafe { Shell_NotifyIconW(action, data) }.as_bool() {
            eprintln!("the notification area rejected the request {}", action.0);
        }
    }
}

/// The color of an icon pixel as blue, green, red and alpha: a white line on a blue square.
fn icon_pixel(x: i32, y: i32) -> [u8; 4] {
    const LINE: [(i32, i32); 4] = [(5, 22), (13, 12), (19, 19), (27, 8)];
    let is_on_line = LINE.windows(2).any(|ends| {
        let [(start_x, start_y), (end_x, end_y)] = [ends[0], ends[1]];
        let line_y = start_y + (end_y - start_y) * (x - start_x) / (end_x - start_x);
        (start_x..=end_x).contains(&x) && (y - line_y).abs() <= 2
    });
    if is_on_line {
        [255, 255, 255, 255]
    } else {
        [212, 120, 0, 255]
    }
}

fn create_icon() -> Result<HICON> {
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: ICON_SIZE,
        // An icon counts the rows of its color and its mask bitmap together.
        biHeight: ICON_SIZE * 2,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    // SAFETY: The header consists of integers without padding.
    let header = unsafe {
        std::slice::from_raw_parts(
            (&raw const header).cast::<u8>(),
            size_of::<BITMAPINFOHEADER>(),
        )
    };
    let mut resource = header.to_vec();
    // Bitmap rows run from bottom to top.
    for y in (0..ICON_SIZE).rev() {
        for x in 0..ICON_SIZE {
            resource.extend(icon_pixel(x, y));
        }
    }
    // The mask has one bit per pixel. Zero leaves the transparency to the alpha channel.
    resource.resize(resource.len() + (ICON_SIZE * ICON_SIZE / 8) as usize, 0);
    // SAFETY: `resource` holds a complete icon of the given size; the version is a constant.
    unsafe {
        CreateIconFromResourceEx(
            &resource,
            true,
            ICON_FORMAT_VERSION,
            ICON_SIZE,
            ICON_SIZE,
            LR_DEFAULTCOLOR,
        )
    }
}

/// Copies as much of `text` as fits and keeps the terminating zero.
fn copy_text(target: &mut [u16], text: &str) {
    let last = target.len() - 1;
    for (unit, slot) in text.encode_utf16().zip(&mut target[..last]) {
        *slot = unit;
    }
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: The menu is owned and destroyed once.
        if let Err(error) = unsafe { DestroyMenu(self.0) } {
            eprintln!("cannot destroy the menu: {error}");
        }
    }
}

/// Adds `items` below `text`, with identifiers from `first` and a line after every `group_size`.
fn append_submenu(
    menu: &Menu,
    text: PCWSTR,
    items: &[MenuItem],
    first: usize,
    group_size: usize,
) -> Result<HMENU> {
    // SAFETY: The strings are static or outlive the calls, which copy them.
    unsafe {
        let submenu = Menu(CreatePopupMenu()?);
        for (index, (text, is_chosen)) in items.iter().enumerate() {
            if index > 0 && index % group_size == 0 {
                AppendMenuW(submenu.0, MF_SEPARATOR, 0, PCWSTR::null())?;
            }
            let flags = if *is_chosen { MF_CHECKED } else { MF_STRING };
            AppendMenuW(submenu.0, flags, first + index, &HSTRING::from(text))?;
        }
        let state = if items.is_empty() {
            MF_GRAYED
        } else {
            MF_STRING
        };
        AppendMenuW(menu.0, MF_POPUP | state, submenu.0.0 as usize, text)?;
        // The menu now owns the submenu and destroys it.
        let handle = submenu.0;
        std::mem::forget(submenu);
        Ok(handle)
    }
}

/// What the item with this identifier adjusts, for items that leave the menu open.
fn adjustment(identifier: usize) -> Option<MenuChoice> {
    const VOLUME_UP: usize = MenuCommand::VolumeUp as usize;
    const VOLUME_DOWN: usize = MenuCommand::VolumeDown as usize;
    match identifier {
        VOLUME_UP => Some(MenuChoice::Command(MenuCommand::VolumeUp)),
        VOLUME_DOWN => Some(MenuChoice::Command(MenuCommand::VolumeDown)),
        FIRST_INSTRUMENT..FIRST_WINDOW => {
            Some(MenuChoice::Instrument(identifier - FIRST_INSTRUMENT))
        }
        _ => None,
    }
}

/// The menu on the screen. Windows closes a menu with every choice, so choices that should leave
/// it open are taken out of the menu's own message loop.
struct OpenMenu<'a> {
    main: HMENU,
    instruments: HMENU,
    adjust: &'a mut dyn FnMut(MenuChoice),
    /// Whether the menu does not know that a mouse button is down.
    has_hidden_press: bool,
}

impl OpenMenu<'_> {
    /// Returns whether the menu must not see `message`.
    fn handle(&mut self, message: &MSG) -> bool {
        // A menu that sees only one half of a click does not close any more.
        if matches!(message.message, WM_LBUTTONUP | WM_RBUTTONUP) {
            return std::mem::take(&mut self.has_hidden_press);
        }
        let is_press = matches!(
            message.message,
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
        );
        // Submenus can cover a part of the main menu.
        let menus = [self.instruments, self.main];
        // SAFETY: Both menus exist while they are on the screen.
        let chosen = menus.into_iter().find_map(|menu| unsafe {
            let index = match message.message {
                _ if is_press => u32::try_from(MenuItemFromPoint(None, menu, message.pt)).ok(),
                WM_KEYDOWN if message.wParam.0 == RETURN_KEY => (0..GetMenuItemCount(Some(menu))
                    as u32)
                    .find(|index| GetMenuState(menu, *index, MF_BYPOSITION) & MF_HILITE.0 != 0),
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
        let Some(choice) = adjustment(identifier as usize) else {
            return false;
        };
        if matches!(choice, MenuChoice::Instrument(_)) {
            self.check_instrument(identifier);
        }
        (self.adjust)(choice);
        self.has_hidden_press = is_press;
        true
    }

    fn check_instrument(&self, identifier: u32) {
        // SAFETY: The menu exists while it is on the screen. Only its windows are repainted.
        unsafe {
            for index in 0..GetMenuItemCount(Some(self.instruments)) {
                let item = GetMenuItemID(self.instruments, index);
                let state = if item == identifier {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
                CheckMenuItem(self.instruments, item, (MF_BYCOMMAND | state).0);
            }
            let mut window = None;
            while let Ok(next) = FindWindowExW(None, window, w!("#32768"), None) {
                let _ = InvalidateRect(Some(next), None, true);
                window = Some(next);
            }
        }
    }
}

thread_local! {
    /// Null unless `MenuFilter` exists.
    static OPEN_MENU: Cell<*mut OpenMenu<'static>> = const { Cell::new(null_mut()) };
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
    pub places: Vec<MenuItem>,
    pub windows: Vec<MenuItem>,
    pub instruments: Vec<MenuItem>,
}

/// Shows the menu at the pointer and waits for the choice. Windows keeps dispatching messages to
/// window procedures meanwhile, but messages meant for the caller's message loop get lost.
/// `adjust` gets the choices that leave the menu open.
pub fn show_menu(
    window: HWND,
    has_video: bool,
    is_following: bool,
    controls: Option<VideoControls>,
    submenus: &Submenus,
    is_previewing: bool,
    adjust: &mut dyn FnMut(MenuChoice),
) -> Result<Option<MenuChoice>> {
    let following = if is_following { MF_CHECKED } else { MF_STRING };
    let closing = if has_video || is_previewing {
        MF_STRING
    } else {
        MF_GRAYED
    };
    let playing = if controls.is_some() {
        MF_STRING
    } else {
        MF_GRAYED
    };
    let volume = controls.and_then(|controls| controls.volume);
    let starting = if autostart::is_enabled() {
        MF_CHECKED
    } else {
        MF_STRING
    };
    let sound = if volume.is_some() {
        MF_STRING
    } else {
        MF_GRAYED
    };
    let entries = [
        (
            MenuCommand::TakeOver,
            MF_STRING,
            w!("播放瀏覽器目前的影片(&B)"),
        ),
        (MenuCommand::Follow, following, w!("跟隨瀏覽器播放(&F)")),
        (
            MenuCommand::PlayClipboard,
            MF_STRING,
            w!("播放剪貼簿中的網址(&P)"),
        ),
        (
            MenuCommand::TogglePlaying,
            playing,
            if controls.is_some_and(|controls| !controls.is_playing) {
                w!("繼續播放(&U)")
            } else {
                w!("暫停(&U)")
            },
        ),
        (
            MenuCommand::ToggleMute,
            sound,
            if volume == Some(0) {
                w!("取消靜音(&M)")
            } else {
                w!("靜音(&M)")
            },
        ),
        (MenuCommand::VolumeUp, sound, w!("音量加大(&I)")),
        (MenuCommand::VolumeDown, sound, w!("音量減小(&D)")),
        (
            MenuCommand::CloseVideo,
            closing,
            if is_previewing {
                w!("結束預覽(&C)")
            } else {
                w!("關閉影片(&C)")
            },
        ),
        (
            MenuCommand::SetUpBrowser,
            MF_STRING,
            w!("設定影片瀏覽器(&S)"),
        ),
        (MenuCommand::SetWatchlist, MF_STRING, w!("設定自選股票(&E)")),
        (MenuCommand::SetKey, MF_STRING, w!("設定 Fugle 金鑰(&K)")),
        (
            MenuCommand::ToggleAutostart,
            starting,
            w!("開機時自動啟動(&A)"),
        ),
        (MenuCommand::Quit, MF_STRING, w!("結束 BarLens(&X)")),
    ];
    // SAFETY: The strings are static, `menu` outlives the calls and `window` belongs to this thread.
    let choice = unsafe {
        let menu = Menu(CreatePopupMenu()?);
        let mut instruments = HMENU::default();
        for (command, flags, text) in entries {
            if matches!(
                command,
                MenuCommand::TogglePlaying | MenuCommand::SetUpBrowser
            ) {
                AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null())?;
            }
            if command == MenuCommand::SetUpBrowser {
                append_submenu(
                    &menu,
                    w!("預覽視窗(&W)"),
                    &submenus.windows,
                    FIRST_WINDOW,
                    usize::MAX,
                )?;
                append_submenu(&menu, w!("顯示位置(&L)"), &submenus.places, FIRST_PLACE, 2)?;
                instruments = append_submenu(
                    &menu,
                    w!("走勢圖商品(&Q)"),
                    &submenus.instruments,
                    FIRST_INSTRUMENT,
                    usize::MAX,
                )?;
            }
            AppendMenuW(menu.0, flags, command as usize, text)?;
        }
        let mut pointer = POINT::default();
        GetCursorPos(&mut pointer)?;
        // Otherwise a click elsewhere would not close the menu.
        let _ = SetForegroundWindow(window);
        let mut open = OpenMenu {
            main: menu.0,
            instruments,
            adjust,
            has_hidden_press: false,
        };
        let _filter = MenuFilter::new(&mut open)?;
        TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pointer.x,
            pointer.y,
            None,
            window,
            None,
        )
    };
    if let Some(index) = (choice.0 as usize).checked_sub(FIRST_WINDOW) {
        return Ok(Some(MenuChoice::Window(index)));
    }
    // Chosen with the letter of the item, or by dragging the mouse to it.
    if let Some(choice) = adjustment(choice.0 as usize) {
        return Ok(Some(choice));
    }
    if let Some(place) = (choice.0 as usize).checked_sub(FIRST_PLACE) {
        return Ok(Some(MenuChoice::Place(place)));
    }
    let chosen = entries
        .iter()
        .find(|(command, ..)| *command as i32 == choice.0);
    Ok(chosen.map(|(command, ..)| MenuChoice::Command(*command)))
}

struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: Only constructed after OpenClipboard succeeded on this thread.
        if let Err(error) = unsafe { CloseClipboard() } {
            eprintln!("cannot close the clipboard: {error}");
        }
    }
}

/// The text on the clipboard, or `None` when it holds something else. The program that owns the
/// clipboard may have to produce the text first, so the UI thread must not call this.
pub fn clipboard_text() -> Result<Option<String>> {
    // SAFETY: The clipboard stays open until `_clipboard` is dropped, which keeps the memory valid.
    // Reading stops at the size of the memory block.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0.into()).is_err() {
            return Ok(None);
        }
        OpenClipboard(None)?;
        let _clipboard = Clipboard;
        let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0.into())?.0);
        let text = GlobalLock(memory).cast::<u16>();
        if text.is_null() {
            return Err(Error::from_thread());
        }
        let length = (GlobalSize(memory) / size_of::<u16>()).min(MAXIMUM_TEXT_LENGTH);
        let units = std::slice::from_raw_parts(text, length);
        let end = units.iter().position(|unit| *unit == 0).unwrap_or(length);
        let text = String::from_utf16_lossy(&units[..end]);
        // Reports an error when the lock count reaches zero, which is the normal case.
        let _ = GlobalUnlock(memory);
        Ok(Some(text))
    }
}
