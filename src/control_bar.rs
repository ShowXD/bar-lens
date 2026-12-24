//! The buttons below the enlarged video.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FW_NORMAL, FillRect,
    HDC, HGDIOBJ, InvalidateRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::{Result, w};

use crate::layout::{Rect, to_pixels};
use crate::overlay::client_area;
use crate::video::VideoControls;

pub const HEIGHT_DIP: i32 = 40;
const BUTTON_WIDTH_DIP: i32 = 44;
const SLIDER_WIDTH_DIP: i32 = 140;
const SLIDER_HEIGHT_DIP: i32 = 4;
const GLYPH_HEIGHT_DIP: i32 = 16;

const BACKGROUND: COLORREF = COLORREF(0x0020_2020);
const ENABLED: COLORREF = COLORREF(0x00ff_ffff);
const DISABLED: COLORREF = COLORREF(0x0070_7070);

// From the font Segoe Fluent Icons, which is part of Windows 11.
const PLAY: char = '\u{E768}';
const PAUSE: char = '\u{E769}';
const SOUND: char = '\u{E767}';
const MUTED: char = '\u{E74F}';
const CLOSE: char = '\u{E8BB}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Playing,
    Mute,
    Volume(u8),
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Bar {
    controls: Option<VideoControls>,
    dpi: u32,
}

thread_local! {
    /// What the window procedure paints. There is only one video window.
    static BAR: Cell<Option<Bar>> = const { Cell::new(None) };
}

/// Shows the bar with these values in `window`.
pub fn show(window: HWND, controls: Option<VideoControls>, dpi: u32) {
    let bar = Some(Bar { controls, dpi });
    if BAR.replace(bar) != bar {
        // SAFETY: The window belongs to this thread.
        let _ = unsafe { InvalidateRect(Some(window), None, true) };
    }
}

pub fn is_shown() -> bool {
    BAR.get().is_some()
}

pub fn hide() {
    BAR.set(None);
}

struct Layout {
    playing: Rect,
    mute: Rect,
    volume: Rect,
    close: Rect,
}

impl Layout {
    /// `width` and `height` are the size of the whole window, with the bar at its bottom.
    fn new(width: i32, height: i32, dpi: u32) -> Self {
        let button = to_pixels(BUTTON_WIDTH_DIP, dpi);
        let area = |left, width| Rect {
            left,
            top: height - to_pixels(HEIGHT_DIP, dpi),
            right: left + width,
            bottom: height,
        };
        Self {
            playing: area(0, button),
            mute: area(button, button),
            volume: area(2 * button, to_pixels(SLIDER_WIDTH_DIP, dpi)),
            close: area(width - button, button),
        }
    }

    fn control_at(&self, x: i32, y: i32) -> Option<Control> {
        let is_over = |area: &Rect| {
            (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y)
        };
        if is_over(&self.playing) {
            Some(Control::Playing)
        } else if is_over(&self.mute) {
            Some(Control::Mute)
        } else if is_over(&self.volume) {
            let steps = self.volume.width() - 1;
            Some(Control::Volume(
                ((x - self.volume.left) * 100 / steps.max(1)) as u8,
            ))
        } else if is_over(&self.close) {
            Some(Control::Close)
        } else {
            None
        }
    }
}

pub fn control_at(client: RECT, dpi: u32, x: i32, y: i32) -> Option<Control> {
    Layout::new(client.right, client.bottom, dpi).control_at(x, y)
}

/// Answers WM_PAINT. The thumbnail covers everything above the bar.
pub fn paint(window: HWND) {
    let mut paint = PAINTSTRUCT::default();
    // SAFETY: Called for WM_PAINT on the window's thread; `paint` outlives the pair of calls.
    unsafe {
        let canvas = BeginPaint(window, &mut paint);
        if let Some(bar) = BAR.get()
            && let Err(error) = draw(canvas, window, bar)
        {
            eprintln!("cannot draw the video controls: {error}");
        }
        let _ = EndPaint(window, &paint);
    }
}

fn draw(canvas: HDC, window: HWND, bar: Bar) -> Result<()> {
    let client = client_area(window)?;
    let layout = Layout::new(client.right, client.bottom, bar.dpi);
    let volume = bar.controls.and_then(|controls| controls.volume);
    let is_playing = bar.controls.is_some_and(|controls| controls.is_playing);
    let color = |is_enabled| if is_enabled { ENABLED } else { DISABLED };

    let whole = Rect {
        left: 0,
        right: client.right,
        ..layout.playing
    };
    fill(canvas, whole, BACKGROUND);
    let middle = (layout.volume.top + layout.volume.bottom) / 2;
    let thickness = to_pixels(SLIDER_HEIGHT_DIP, bar.dpi);
    let track = Rect {
        top: middle - thickness / 2,
        bottom: middle - thickness / 2 + thickness,
        ..layout.volume
    };
    fill(canvas, track, DISABLED);
    let level = track.width() * i32::from(volume.unwrap_or(0)) / 100;
    let filled = Rect {
        right: track.left + level,
        ..track
    };
    fill(canvas, filled, ENABLED);

    // SAFETY: The font name is static. The font is deselected and deleted before returning.
    unsafe {
        let font = CreateFontW(
            -to_pixels(GLYPH_HEIGHT_DIP, bar.dpi),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            Default::default(),
            Default::default(),
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0.into(),
            w!("Segoe Fluent Icons"),
        );
        let previous = SelectObject(canvas, font.into());
        SetBkMode(canvas, TRANSPARENT);
        for (glyph, area, is_enabled) in [
            (
                if is_playing { PAUSE } else { PLAY },
                layout.playing,
                bar.controls.is_some(),
            ),
            (
                if volume == Some(0) { MUTED } else { SOUND },
                layout.mute,
                volume.is_some(),
            ),
            (CLOSE, layout.close, true),
        ] {
            SetTextColor(canvas, color(is_enabled));
            let mut text = [glyph as u16];
            let mut area = to_native(area);
            DrawTextW(
                canvas,
                &mut text,
                &mut area,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        SelectObject(canvas, previous);
        let _ = DeleteObject(font.into());
    }
    Ok(())
}

fn fill(canvas: HDC, area: Rect, color: COLORREF) {
    // SAFETY: The brush is used only here and deleted once.
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(canvas, &to_native(area), brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

fn to_native(area: Rect) -> RECT {
    RECT {
        left: area.left,
        top: area.top,
        right: area.right,
        bottom: area.bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, y: i32) -> Option<Control> {
        Layout::new(480, 310, 96).control_at(x, y)
    }

    #[test]
    fn finds_the_control_under_the_pointer() {
        assert_eq!(at(10, 290), Some(Control::Playing));
        assert_eq!(at(50, 290), Some(Control::Mute));
        assert_eq!(at(470, 290), Some(Control::Close));
        assert_eq!(at(300, 290), None);
        assert_eq!(at(10, 269), None);
    }

    #[test]
    fn covers_the_whole_volume_range() {
        assert_eq!(at(88, 290), Some(Control::Volume(0)));
        assert_eq!(at(88 + 139, 290), Some(Control::Volume(100)));
    }
}
