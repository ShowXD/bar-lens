//! The window in which the user chooses what to play or to preview.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_RIGHT, DeleteDC, DeleteObject, EndPaint, GetMonitorInfoW, HDC, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetCursorPos, IDC_ARROW, LoadCursorW, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER,
    SetCursor, SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCLBUTTONDOWN, WM_NCRBUTTONUP,
    WM_PAINT, WM_SETCURSOR, WM_SYSCOMMAND, WS_CAPTION, WS_POPUP, WS_SYSMENU,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use crate::control_bar::{draw_line, fill};
use crate::layout::{Rect, to_pixels};
use crate::platform::{is_light_taskbar, post};
use crate::preview::WindowSource;
use crate::tabs::TabId;
use crate::wheel::Wheel;
use crate::window::{self, Window, client_area, to_rect};

/// Posted to the window itself.
pub const PICKER_CHOSEN: u32 = WM_APP + 32;
pub const PICKER_CLOSED: u32 = WM_APP + 33;
/// The user has moved the window or used its menu. Windows ran a message loop of its own meanwhile,
/// in which the messages for BarLens got lost.
pub const PICKER_RELEASED: u32 = WM_APP + 34;

const CLASS: PCWSTR = w!("BarLensPicker");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0);
const TEXT_FONT: PCWSTR = w!("Microsoft JhengHei UI");
const SYMBOL_FONT: PCWSTR = w!("Segoe Fluent Icons");
const CHECK_MARK: &str = "\u{E73E}";

const ROWS: usize = 10;
const WIDTH_DIP: i32 = 620;
const HEADER_HEIGHT_DIP: i32 = 44;
const CATEGORY_WIDTH_DIP: i32 = 136;
const ROW_HEIGHT_DIP: i32 = 36;
const MARGIN_DIP: i32 = 12;
const MARK_WIDTH_DIP: i32 = 24;
const DETAIL_WIDTH_DIP: i32 = 130;
const TEXT_HEIGHT_DIP: i32 = 14;
const LINE_HEIGHT_DIP: i32 = 3;

const TAB_KEY: usize = 0x09;
const RETURN_KEY: usize = 0x0d;
const ESCAPE_KEY: usize = 0x1b;
const PAGE_UP_KEY: usize = 0x21;
const PAGE_DOWN_KEY: usize = 0x22;
const LEFT_KEY: usize = 0x25;
const UP_KEY: usize = 0x26;
const RIGHT_KEY: usize = 0x27;
const DOWN_KEY: usize = 0x28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Season,
    History,
    Tabs,
    Windows,
}

/// In the order of `Category`.
const CATEGORIES: [(Category, &str); 4] = [
    (Category::Season, "本季新番"),
    (Category::History, "觀看紀錄"),
    (Category::Tabs, "跟隨瀏覽器分頁"),
    (Category::Windows, "預覽視窗"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The link to an episode.
    Episode(String),
    /// Leaves the window open.
    ReadHistory,
    Tab(TabId),
    Window(WindowSource),
}

pub struct Entry {
    pub text: String,
    /// Shown at the right. A long `text` does not displace it.
    pub detail: String,
    /// Whether BarLens shows it already.
    pub is_current: bool,
    pub choice: Choice,
}

/// The entries of a category, or what to say instead.
pub type Entries = std::result::Result<Vec<Entry>, &'static str>;

struct Colors {
    background: COLORREF,
    selection: COLORREF,
    text: COLORREF,
    detail: COLORREF,
    accent: COLORREF,
}

const DARK: Colors = Colors {
    background: COLORREF(0x0020_2020),
    selection: COLORREF(0x003d_3d3d),
    text: COLORREF(0x00ff_ffff),
    detail: COLORREF(0x00b0_b0b0),
    accent: COLORREF(0x00ff_c260),
};
const LIGHT: Colors = Colors {
    background: COLORREF(0x00f9_f9f9),
    selection: COLORREF(0x00e5_e5e5),
    text: COLORREF(0x001a_1a1a),
    detail: COLORREF(0x0060_6060),
    accent: COLORREF(0x00b8_5f00),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Category(usize),
    Entry(usize),
}

struct View {
    is_light: bool,
    /// In the order of `CATEGORIES`.
    lists: [Entries; CATEGORIES.len()],
    category: usize,
    page: usize,
    /// The entry under the pointer or chosen with the keyboard.
    selected: Option<usize>,
    /// Where the mouse button went down.
    pressed: Option<Target>,
    /// Windows also reports movements when only the window below the pointer changed.
    pointer: Option<LPARAM>,
    wheel: Wheel,
    chosen: Option<Choice>,
}

thread_local! {
    /// What the window procedure uses. There is only one picker.
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

impl View {
    fn new(is_light: bool) -> Self {
        Self {
            is_light,
            lists: [const { Err("載入中…") }; CATEGORIES.len()],
            category: 0,
            page: 0,
            selected: None,
            pressed: None,
            pointer: None,
            wheel: Wheel::default(),
            chosen: None,
        }
    }

    fn entries(&self) -> &[Entry] {
        self.lists[self.category].as_deref().unwrap_or_default()
    }

    fn pages(&self) -> usize {
        self.entries().len().div_ceil(ROWS).max(1)
    }

    fn set_entries(&mut self, category: usize, entries: Entries) {
        self.lists[category] = entries;
        if category == self.category {
            self.page = self.page.min(self.pages() - 1);
            // They may mean another entry now.
            self.selected = None;
            self.pressed = None;
        }
    }

    fn show_category(&mut self, category: usize) {
        if category != self.category {
            self.category = category;
            self.page = 0;
            self.selected = None;
            self.pressed = None;
        }
    }

    /// The selection stays in its row.
    fn turn_page(&mut self, steps: isize) {
        let last = self.pages() - 1;
        self.page = self.page.saturating_add_signed(steps).min(last);
        let count = self.entries().len();
        self.selected = self
            .selected
            .map(|selected| (self.page * ROWS + selected % ROWS).min(count - 1));
    }

    fn move_selection(&mut self, step: isize) {
        let Some(last) = self.entries().len().checked_sub(1) else {
            return;
        };
        let selected = match self.selected {
            Some(selected) => selected.saturating_add_signed(step).min(last),
            None => self.page * ROWS,
        };
        self.selected = Some(selected);
        self.page = selected / ROWS;
    }

    fn target_at(&self, x: i32, y: i32, dpi: u32) -> Option<Target> {
        let header = to_pixels(HEADER_HEIGHT_DIP, dpi);
        if y < header {
            let index = usize::try_from(x / to_pixels(CATEGORY_WIDTH_DIP, dpi)).ok()?;
            return (index < CATEGORIES.len()).then_some(Target::Category(index));
        }
        let row = ((y - header) / to_pixels(ROW_HEIGHT_DIP, dpi)) as usize;
        let index = self.page * ROWS + row;
        (row < ROWS && index < self.entries().len()).then_some(Target::Entry(index))
    }

    /// Returns whether something was chosen.
    fn choose(&mut self, index: usize) -> bool {
        self.chosen = self.entries().get(index).map(|entry| entry.choice.clone());
        self.chosen.is_some()
    }

    fn press_key(&mut self, window: HWND, key: usize) {
        let count = CATEGORIES.len();
        match key {
            ESCAPE_KEY => post(window, PICKER_CLOSED),
            RETURN_KEY => {
                if self.selected.is_some_and(|selected| self.choose(selected)) {
                    post(window, PICKER_CHOSEN);
                }
            }
            RIGHT_KEY | TAB_KEY => self.show_category((self.category + 1) % count),
            LEFT_KEY => self.show_category((self.category + count - 1) % count),
            UP_KEY => self.move_selection(-1),
            DOWN_KEY => self.move_selection(1),
            PAGE_UP_KEY => self.turn_page(-1),
            PAGE_DOWN_KEY => self.turn_page(1),
            _ => {}
        }
    }

    /// Handles the messages of the mouse and the keyboard.
    fn handle(&mut self, window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) {
        // SAFETY: The window belongs to this thread.
        let dpi = unsafe { GetDpiForWindow(window) };
        // Signed, and only a position in the window for the messages that use it.
        let (x, y) = (lparam.0 as i16, (lparam.0 >> 16) as i16);
        let target = self.target_at(x.into(), y.into(), dpi);
        let before = (self.category, self.page, self.selected);
        match message {
            WM_KEYDOWN => self.press_key(window, wparam.0),
            WM_MOUSEWHEEL => {
                let steps = self.wheel.turn(i32::from((wparam.0 >> 16) as i16));
                self.turn_page(steps);
            }
            WM_MOUSEMOVE if self.pointer.replace(lparam) != Some(lparam) => {
                self.selected = match target {
                    Some(Target::Entry(index)) => Some(index),
                    _ => None,
                };
            }
            WM_LBUTTONDOWN => self.pressed = target,
            WM_LBUTTONUP if self.pressed.take() == target => match target {
                Some(Target::Category(index)) => self.show_category(index),
                Some(Target::Entry(index)) if self.choose(index) => post(window, PICKER_CHOSEN),
                _ => {}
            },
            _ => {}
        }
        if (self.category, self.page, self.selected) != before {
            repaint(window);
        }
    }

    fn draw(&self, canvas: HDC, client: Rect, dpi: u32) {
        let colors = if self.is_light { &LIGHT } else { &DARK };
        let pixels = |dip| to_pixels(dip, dpi);
        let write = |area, font, color, text: &str, alignment| {
            let height = pixels(TEXT_HEIGHT_DIP);
            draw_line(canvas, area, font, height, color, text, alignment);
        };
        fill(canvas, client, colors.background);
        let margin = pixels(MARGIN_DIP);
        let header = Rect {
            bottom: pixels(HEADER_HEIGHT_DIP),
            ..client
        };
        let width = pixels(CATEGORY_WIDTH_DIP);
        for (index, (_, name)) in CATEGORIES.iter().enumerate() {
            let left = index as i32 * width;
            let area = Rect {
                left,
                right: left + width,
                ..header
            };
            let is_shown = index == self.category;
            let color = if is_shown { colors.text } else { colors.detail };
            write(area, TEXT_FONT, color, name, DT_CENTER);
            if is_shown {
                let line = Rect {
                    left: area.left + margin,
                    top: area.bottom - pixels(LINE_HEIGHT_DIP),
                    right: area.right - margin,
                    ..area
                };
                fill(canvas, line, colors.accent);
            }
        }
        if self.pages() > 1 {
            let area = Rect {
                left: CATEGORIES.len() as i32 * width,
                right: header.right - margin,
                ..header
            };
            let text = format!("{} / {}", self.page + 1, self.pages());
            write(area, TEXT_FONT, colors.detail, &text, DT_RIGHT);
        }

        let row_area = |row: usize| {
            let top = header.bottom + row as i32 * pixels(ROW_HEIGHT_DIP);
            Rect {
                top,
                bottom: top + pixels(ROW_HEIGHT_DIP),
                ..client
            }
        };
        let note = match &self.lists[self.category] {
            Err(reason) => Some(*reason),
            Ok(entries) if entries.is_empty() => Some("沒有可以選擇的項目"),
            Ok(_) => None,
        };
        if let Some(note) = note {
            write(row_area(0), TEXT_FONT, colors.detail, note, DT_CENTER);
        }
        let first = self.page * ROWS;
        let entries = self.entries().iter().enumerate().skip(first).take(ROWS);
        for (row, (index, entry)) in entries.enumerate() {
            let area = row_area(row);
            if self.selected == Some(index) {
                fill(canvas, area, colors.selection);
            }
            let mark = Rect {
                left: area.left + margin / 2,
                right: area.left + margin / 2 + pixels(MARK_WIDTH_DIP),
                ..area
            };
            if entry.is_current {
                write(mark, SYMBOL_FONT, colors.accent, CHECK_MARK, DT_CENTER);
            }
            let mut text = Rect {
                left: mark.right + margin / 2,
                right: area.right - margin,
                ..area
            };
            if !entry.detail.is_empty() {
                let detail = Rect {
                    left: text.right - pixels(DETAIL_WIDTH_DIP),
                    ..text
                };
                let alignment = DT_RIGHT | DT_END_ELLIPSIS;
                write(detail, TEXT_FONT, colors.detail, &entry.detail, alignment);
                text.right = detail.left;
            }
            let alignment = DT_LEFT | DT_END_ELLIPSIS;
            write(text, TEXT_FONT, colors.text, &entry.text, alignment);
        }
    }
}

/// The open window.
pub struct Picker(Window);

impl Drop for Picker {
    fn drop(&mut self) {
        VIEW.set(None);
    }
}

impl Picker {
    /// Shows the window in the middle of the screen with the pointer.
    pub fn open() -> Result<Self> {
        let is_light = is_light_taskbar();
        let mut pointer = POINT::default();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: Both are valid output pointers.
        unsafe {
            GetCursorPos(&mut pointer)?;
            let nearest = MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(nearest, &mut monitor).ok()?;
        }
        let work = to_rect(monitor.rcWork);
        let (x, y) = ((work.left + work.right) / 2, (work.top + work.bottom) / 2);
        // Its place decides its DPI, which decides its size.
        let place = Rect {
            left: x,
            top: y,
            right: x,
            bottom: y,
        };
        let window = Window::new(CLASS, WINDOW_EX_STYLE::default(), STYLE, place, None)?;
        let picker = Self(window);
        VIEW.set(Some(View::new(is_light)));
        let window = picker.window();
        let is_dark = BOOL::from(!is_light);
        // SAFETY: The window belongs to this thread. The attribute is a `BOOL`.
        unsafe {
            SetWindowTextW(window, w!("選擇影片"))?;
            // The title bar stays light when this fails.
            let _ = DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const is_dark).cast(),
                size_of::<BOOL>() as u32,
            );
            let (width, height) = window_size(GetDpiForWindow(window))?;
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(
                window,
                None,
                x - width / 2,
                y - height / 2,
                width,
                height,
                flags,
            )?;
        }
        Ok(picker)
    }

    pub fn window(&self) -> HWND {
        self.0.0
    }

    /// Brings the window to the front, with this category unless it is `None`.
    pub fn show(&self, category: Option<Category>) {
        if let Some(category) = category {
            self.change(|view| view.show_category(category as usize));
        }
        // SAFETY: The window belongs to this thread. Windows may refuse to give it the focus.
        unsafe {
            let _ = ShowWindow(self.window(), SW_SHOW);
            let _ = SetForegroundWindow(self.window());
        }
    }

    pub fn set_entries(&self, category: Category, entries: Entries) {
        self.change(|view| view.set_entries(category as usize, entries));
    }

    pub fn take_choice(&self) -> Option<Choice> {
        VIEW.with_borrow_mut(|view| view.as_mut()?.chosen.take())
    }

    fn change(&self, change: impl FnOnce(&mut View)) {
        VIEW.with_borrow_mut(|view| view.as_mut().map(change));
        repaint(self.window());
    }
}

pub fn register_class() -> Result<()> {
    window::register_class(CLASS, picker_procedure)
}

/// Includes the title bar and the borders.
fn window_size(dpi: u32) -> Result<(i32, i32)> {
    let height = HEADER_HEIGHT_DIP + ROWS as i32 * ROW_HEIGHT_DIP + MARGIN_DIP / 2;
    let mut area = RECT {
        right: to_pixels(WIDTH_DIP, dpi),
        bottom: to_pixels(height, dpi),
        ..Default::default()
    };
    // SAFETY: `area` is valid for reading and writing.
    unsafe { AdjustWindowRectExForDpi(&mut area, STYLE, false, WINDOW_EX_STYLE::default(), dpi) }?;
    Ok((area.right - area.left, area.bottom - area.top))
}

fn repaint(window: HWND) {
    // SAFETY: The window belongs to this thread.
    let _ = unsafe { InvalidateRect(Some(window), None, false) };
}

/// Draws in memory first, because the user would see a window that is only half drawn.
fn paint(window: HWND) {
    let mut paint = PAINTSTRUCT::default();
    // SAFETY: Called for WM_PAINT on the window's thread; `paint` outlives the pair of calls. The
    // bitmap is deselected before both it and its canvas are deleted once.
    unsafe {
        let canvas = BeginPaint(window, &mut paint);
        match client_area(window) {
            Ok(client) => VIEW.with_borrow(|view| {
                if let Some(view) = view {
                    let (width, height) = (client.right, client.bottom);
                    let memory = CreateCompatibleDC(Some(canvas));
                    let bitmap = CreateCompatibleBitmap(canvas, width, height);
                    let previous = SelectObject(memory, bitmap.into());
                    view.draw(memory, to_rect(client), GetDpiForWindow(window));
                    if let Err(error) =
                        BitBlt(canvas, 0, 0, width, height, Some(memory), 0, 0, SRCCOPY)
                    {
                        eprintln!("cannot show the choices: {error}");
                    }
                    SelectObject(memory, previous);
                    let _ = DeleteObject(bitmap.into());
                    let _ = DeleteDC(memory);
                }
            }),
            Err(error) => eprintln!("cannot draw the choices: {error}"),
        }
        let _ = EndPaint(window, &paint);
    }
}

unsafe extern "system" fn picker_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    /// The pointer is above the content.
    const CONTENT: isize = 1;
    match message {
        WM_PAINT => paint(window),
        // `paint` covers everything.
        WM_ERASEBKGND => return LRESULT(1),
        WM_CLOSE => post(window, PICKER_CLOSED),
        WM_KEYDOWN | WM_MOUSEWHEEL | WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
            VIEW.with_borrow_mut(|view| {
                if let Some(view) = view {
                    view.handle(window, message, wparam, lparam);
                }
            });
        }
        // The class has no cursor.
        WM_SETCURSOR if lparam.0 & 0xffff == CONTENT => {
            // SAFETY: Loads a cursor of the system, which needs no cleanup.
            unsafe {
                if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(arrow));
                }
            }
            return LRESULT(1);
        }
        WM_DPICHANGED => {
            // SAFETY: Windows passes the suggested area with this message.
            let place = unsafe { *(lparam.0 as *const RECT) };
            let moved = window_size(wparam.0 as u16 as u32).and_then(|(width, height)| {
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                // SAFETY: The window belongs to this thread.
                unsafe { SetWindowPos(window, None, place.left, place.top, width, height, flags) }
            });
            if let Err(error) = moved {
                eprintln!("cannot resize the window with the choices: {error}");
            }
            repaint(window);
        }
        _ => {
            // SAFETY: Forwards the unmodified arguments received from the system.
            let result = unsafe { DefWindowProcW(window, message, wparam, lparam) };
            // These return once the user has finished.
            if matches!(
                message,
                WM_NCLBUTTONDOWN | WM_NCRBUTTONUP | WM_CONTEXTMENU | WM_SYSCOMMAND
            ) {
                post(window, PICKER_RELEASED);
            }
            return result;
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(count: usize) -> View {
        let entry = |index: usize| Entry {
            text: index.to_string(),
            detail: String::new(),
            is_current: false,
            choice: Choice::Episode(index.to_string()),
        };
        let mut view = View::new(false);
        view.set_entries(0, Ok((0..count).map(entry).collect()));
        view
    }

    #[test]
    fn orders_the_categories() {
        for (index, (category, _)) in CATEGORIES.iter().enumerate() {
            assert_eq!(*category as usize, index);
        }
    }

    #[test]
    fn turns_pages() {
        let mut view = view(23);
        view.turn_page(-1);
        assert_eq!((view.page, view.pages()), (0, 3));
        view.selected = Some(7);
        view.turn_page(1);
        assert_eq!((view.page, view.selected), (1, Some(17)));
        // The last page is shorter.
        view.turn_page(5);
        assert_eq!((view.page, view.selected), (2, Some(22)));
        let mut empty = self::view(0);
        empty.turn_page(1);
        empty.move_selection(1);
        assert_eq!((empty.page, empty.selected), (0, None));
    }

    #[test]
    fn moves_the_selection_across_pages() {
        let mut view = view(12);
        view.move_selection(1);
        assert_eq!(view.selected, Some(0));
        view.move_selection(-1);
        assert_eq!(view.selected, Some(0));
        view.selected = Some(9);
        view.move_selection(1);
        assert_eq!((view.page, view.selected), (1, Some(10)));
        view.move_selection(5);
        assert_eq!(view.selected, Some(11));
    }

    #[test]
    fn finds_what_is_below_the_pointer() {
        let mut view = view(12);
        let row = |row: i32| HEADER_HEIGHT_DIP + row * ROW_HEIGHT_DIP + 1;
        let categories = [0, CATEGORY_WIDTH_DIP, 4 * CATEGORY_WIDTH_DIP];
        assert_eq!(
            categories.map(|x| view.target_at(x, 0, 96)),
            [Some(Target::Category(0)), Some(Target::Category(1)), None]
        );
        assert_eq!(view.target_at(5, row(9), 96), Some(Target::Entry(9)));
        assert_eq!(view.target_at(5, row(10), 96), None);
        view.turn_page(1);
        assert_eq!(view.target_at(5, row(1), 96), Some(Target::Entry(11)));
        assert_eq!(view.target_at(5, row(2), 96), None);
    }

    #[test]
    fn forgets_the_selection_with_the_list() {
        let mut view = view(23);
        view.turn_page(2);
        view.move_selection(1);
        view.pressed = Some(Target::Entry(20));
        view.set_entries(2, Ok(Vec::new()));
        assert_eq!(view.selected, Some(20));
        view.set_entries(0, Err("無法取得"));
        assert_eq!((view.page, view.selected, view.pressed), (0, None, None));
        assert!(!view.choose(0));
    }
}
