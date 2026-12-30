//! The buttons below the expanded video, and on the small one while the pointer is above it.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    EndPaint, FF_DONTCARE, FW_NORMAL, FillRect, HDC, HGDIOBJ, InvalidateRect, PAINTSTRUCT,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::{PCWSTR, Result, w};

use crate::anigamer::Prompt;
use crate::layout::{Rect, to_pixels};
use crate::video::VideoControls;
use crate::window::client_area;

pub const HEIGHT_DIP: i32 = 40;
pub const PROMPT_HEIGHT_DIP: i32 = 16;
const PROMPT_TEXT_HEIGHT_DIP: i32 = 12;
const BUTTON_WIDTH_DIP: i32 = 44;
const VOLUME_WIDTH_DIP: i32 = 80;
const PROGRESS_MARGIN_DIP: i32 = 16;
const SLIDER_HEIGHT_DIP: i32 = 4;
const GLYPH_HEIGHT_DIP: i32 = 16;

const BACKGROUND: COLORREF = COLORREF(0x0020_2020);
const ENABLED: COLORREF = COLORREF(0x00ff_ffff);
const DISABLED: COLORREF = COLORREF(0x0070_7070);
const PROGRESS: COLORREF = COLORREF(0x00ff_c260);

// From the font Segoe Fluent Icons, which is part of Windows 11.
const PLAY: &str = "\u{E768}";
const PAUSE: &str = "\u{E769}";
const SOUND: &str = "\u{E767}";
const MUTED: &str = "\u{E74F}";
const CLOSE: &str = "\u{E8BB}";
const EXPAND: &str = "\u{E740}";
const SHRINK: &str = "\u{E73F}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Playing,
    Mute,
    Volume(u8),
    /// In thousandths of the video.
    Progress(u16),
    Prompt(Prompt),
    ToggleSize,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Bar {
    controls: Option<VideoControls>,
    style: Style,
    dpi: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Nothing but the prompt.
    Prompt,
    /// The buttons cover the small picture.
    Small,
    /// The bar is below the picture.
    Expanded,
}

thread_local! {
    /// What the window procedure paints. There is only one video window.
    static BAR: Cell<Option<Bar>> = const { Cell::new(None) };
}

/// Shows the bar with these values in `window`.
pub fn show(window: HWND, controls: Option<VideoControls>, style: Style, dpi: u32) {
    let bar = Some(Bar {
        controls,
        style,
        dpi,
    });
    if BAR.replace(bar) != bar {
        // SAFETY: The window belongs to this thread.
        let _ = unsafe { InvalidateRect(Some(window), None, false) };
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
    /// Missing when BarLens plays no sound itself.
    sound: Option<Sound>,
    /// Missing for live streams.
    progress: Option<Rect>,
    shrink: Rect,
    close: Rect,
}

struct Sound {
    mute: Rect,
    volume: Rect,
}

impl Layout {
    /// `width` and `height` are the size of the whole window, with the bar at its bottom.
    fn new(width: i32, height: i32, controls: Option<VideoControls>, dpi: u32) -> Self {
        let button = to_pixels(BUTTON_WIDTH_DIP, dpi);
        let area = |left, width| Rect {
            left,
            top: height - to_pixels(HEIGHT_DIP, dpi),
            right: left + width,
            bottom: height,
        };
        let sound = controls
            .is_none_or(|controls| controls.has_sound)
            .then(|| Sound {
                mute: area(button, button),
                volume: area(2 * button, to_pixels(VOLUME_WIDTH_DIP, dpi)),
            });
        let margin = to_pixels(PROGRESS_MARGIN_DIP, dpi);
        let left = sound.as_ref().map_or(button, |sound| sound.volume.right) + margin;
        Self {
            playing: area(0, button),
            sound,
            progress: controls
                .and_then(|controls| controls.progress)
                .map(|_| area(left, width - 2 * button - margin - left)),
            shrink: area(width - 2 * button, button),
            close: area(width - button, button),
        }
    }

    fn control_at(&self, x: i32, y: i32) -> Option<Control> {
        let is_over = |area: &Rect| {
            (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y)
        };
        if is_over(&self.playing) {
            Some(Control::Playing)
        } else if let Some(sound) = &self.sound
            && is_over(&sound.mute)
        {
            Some(Control::Mute)
        } else if let Some(sound) = &self.sound
            && is_over(&sound.volume)
        {
            Some(Control::Volume(share(&sound.volume, x, 100) as u8))
        } else if let Some(progress) = &self.progress
            && is_over(progress)
        {
            Some(Control::Progress(share(progress, x, 1000) as u16))
        } else if is_over(&self.shrink) {
            Some(Control::ToggleSize)
        } else if is_over(&self.close) {
            Some(Control::Close)
        } else {
            None
        }
    }
}

/// The buttons on the small picture, which all have the same size.
fn small_buttons(client: RECT, controls: Option<VideoControls>) -> Vec<(Control, Rect)> {
    let mut buttons = vec![Control::Playing, Control::Mute, Control::ToggleSize];
    if controls.is_some_and(|controls| !controls.has_sound) {
        buttons.remove(1);
    }
    let count = buttons.len() as i32;
    let area = |index: i32| Rect {
        left: client.right * index / count,
        top: 0,
        right: client.right * (index + 1) / count,
        bottom: client.bottom,
    };
    (0..)
        .zip(buttons)
        .map(|(index, button)| (button, area(index)))
        .collect()
}

pub fn small_control_at(client: RECT, controls: Option<VideoControls>, x: i32) -> Option<Control> {
    small_buttons(client, controls)
        .into_iter()
        .find(|(_, area)| (area.left..area.right).contains(&x))
        .map(|(control, _)| control)
}

/// Where `x` is on the slider, from 0 to `maximum`.
fn share(slider: &Rect, x: i32, maximum: i32) -> i32 {
    (x - slider.left) * maximum / (slider.width() - 1).max(1)
}

pub fn control_at(
    client: RECT,
    controls: Option<VideoControls>,
    dpi: u32,
    x: i32,
    y: i32,
) -> Option<Control> {
    Layout::new(client.right, client.bottom, controls, dpi).control_at(x, y)
}

/// Answers WM_PAINT. The thumbnail covers everything above the bar, and lets the buttons on the
/// small picture show through.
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
    let bar_top = if bar.style == Style::Expanded {
        client.bottom - to_pixels(HEIGHT_DIP, bar.dpi)
    } else {
        client.bottom
    };
    if let Some(prompt) = bar.controls.and_then(|controls| controls.prompt) {
        let area = Rect {
            left: 0,
            top: bar_top - to_pixels(PROMPT_HEIGHT_DIP, bar.dpi),
            right: client.right,
            bottom: bar_top,
        };
        fill(canvas, area, PROGRESS);
        let height = to_pixels(PROMPT_TEXT_HEIGHT_DIP, bar.dpi);
        let font = w!("Microsoft JhengHei UI");
        draw_text(canvas, area, font, height, BACKGROUND, prompt.text());
    }
    let font = w!("Segoe Fluent Icons");
    let height = to_pixels(GLYPH_HEIGHT_DIP, bar.dpi);
    if bar.style == Style::Small {
        let whole = Rect {
            left: 0,
            top: 0,
            right: client.right,
            bottom: client.bottom,
        };
        fill(canvas, whole, COLORREF(0));
        for (control, area) in small_buttons(client, bar.controls) {
            let is_playing = bar.controls.is_some_and(|controls| controls.is_playing);
            let is_silent = bar.controls.and_then(|controls| controls.volume) == Some(0);
            let glyph = match control {
                Control::Playing if is_playing => PAUSE,
                Control::Playing => PLAY,
                Control::Mute if is_silent => MUTED,
                Control::Mute => SOUND,
                _ => EXPAND,
            };
            draw_text(canvas, area, font, height, ENABLED, glyph);
        }
        if let Some(volume) = bar.controls.and_then(|controls| controls.volume) {
            let top = client.bottom - to_pixels(SLIDER_HEIGHT_DIP, bar.dpi);
            let track = Rect { top, ..whole };
            fill(canvas, track, DISABLED);
            let right = client.right * i32::from(volume) / 100;
            fill(canvas, Rect { right, ..track }, PROGRESS);
        }
    }
    if bar.style != Style::Expanded {
        return Ok(());
    }
    let layout = Layout::new(client.right, client.bottom, bar.controls, bar.dpi);
    let volume = bar.controls.and_then(|controls| controls.volume);
    let is_playing = bar.controls.is_some_and(|controls| controls.is_playing);
    let color = |is_enabled| if is_enabled { ENABLED } else { DISABLED };

    let whole = Rect {
        left: 0,
        right: client.right,
        ..layout.playing
    };
    fill(canvas, whole, BACKGROUND);
    let thickness = to_pixels(SLIDER_HEIGHT_DIP, bar.dpi);
    let draw_slider = |area: Rect, level: i32, maximum: i32, color: COLORREF| {
        let top = (area.top + area.bottom - thickness) / 2;
        let track = Rect {
            top,
            bottom: top + thickness,
            ..area
        };
        fill(canvas, track, DISABLED);
        let filled = Rect {
            right: track.left + track.width() * level / maximum,
            ..track
        };
        fill(canvas, filled, color);
    };
    if let Some(sound) = &layout.sound {
        draw_slider(sound.volume, volume.unwrap_or(0).into(), 100, ENABLED);
    }
    if let Some(area) = layout.progress {
        let progress = bar.controls.and_then(|controls| controls.progress);
        draw_slider(area, progress.unwrap_or(0).into(), 1000, PROGRESS);
    }

    let playing = (
        if is_playing { PAUSE } else { PLAY },
        layout.playing,
        bar.controls.is_some(),
    );
    let mute = layout.sound.as_ref().map(|sound| {
        (
            if volume == Some(0) { MUTED } else { SOUND },
            sound.mute,
            volume.is_some(),
        )
    });
    let shrink = (SHRINK, layout.shrink, true);
    let close = (CLOSE, layout.close, true);
    for (glyph, area, is_enabled) in [Some(playing), mute, Some(shrink), Some(close)]
        .into_iter()
        .flatten()
    {
        draw_text(canvas, area, font, height, color(is_enabled), glyph);
    }
    Ok(())
}

/// Draws one line in the middle of `area`.
pub fn draw_text(canvas: HDC, area: Rect, font: PCWSTR, height: i32, color: COLORREF, text: &str) {
    draw_line(canvas, area, font, height, color, text, DT_CENTER);
}

/// Draws one line at the side of `area` that `alignment` names.
pub fn draw_line(
    canvas: HDC,
    area: Rect,
    font: PCWSTR,
    height: i32,
    color: COLORREF,
    text: &str,
    alignment: DRAW_TEXT_FORMAT,
) {
    let mut text: Vec<u16> = text.encode_utf16().collect();
    let mut area = to_native(area);
    // SAFETY: Callers pass static font names. The font is deselected and deleted before returning.
    unsafe {
        let font = CreateFontW(
            -height,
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
            font,
        );
        let previous = SelectObject(canvas, font.into());
        SetBkMode(canvas, TRANSPARENT);
        SetTextColor(canvas, color);
        DrawTextW(
            canvas,
            &mut text,
            &mut area,
            alignment | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(canvas, previous);
        let _ = DeleteObject(font.into());
    }
}

pub fn fill(canvas: HDC, area: Rect, color: COLORREF) {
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

    fn at(has_sound: bool, progress: Option<u16>, x: i32, y: i32) -> Option<Control> {
        let controls = VideoControls {
            is_playing: true,
            has_sound,
            volume: None,
            progress,
            prompt: None,
        };
        Layout::new(480, 310, Some(controls), 96).control_at(x, y)
    }

    #[test]
    fn finds_the_control_under_the_pointer() {
        assert_eq!(at(true, Some(0), 10, 290), Some(Control::Playing));
        assert_eq!(at(true, Some(0), 50, 290), Some(Control::Mute));
        assert_eq!(at(true, Some(0), 400, 290), Some(Control::ToggleSize));
        assert_eq!(at(true, Some(0), 470, 290), Some(Control::Close));
        assert_eq!(at(true, Some(0), 175, 290), None);
        assert_eq!(at(true, Some(0), 10, 269), None);
    }

    #[test]
    fn covers_the_whole_range_of_the_sliders() {
        assert_eq!(at(true, Some(0), 88, 290), Some(Control::Volume(0)));
        assert_eq!(at(true, Some(0), 167, 290), Some(Control::Volume(100)));
        assert_eq!(at(true, Some(0), 184, 290), Some(Control::Progress(0)));
        assert_eq!(at(true, Some(0), 375, 290), Some(Control::Progress(1000)));
    }

    #[test]
    fn finds_the_buttons_on_the_small_picture() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 85,
            bottom: 48,
        };
        let controls = |has_sound| VideoControls {
            is_playing: true,
            has_sound,
            volume: None,
            progress: None,
            prompt: None,
        };
        let at = |has_sound, x| small_control_at(client, Some(controls(has_sound)), x);
        assert_eq!(at(true, 0), Some(Control::Playing));
        assert_eq!(at(true, 42), Some(Control::Mute));
        assert_eq!(at(true, 84), Some(Control::ToggleSize));
        assert_eq!(at(false, 41), Some(Control::Playing));
        assert_eq!(at(false, 42), Some(Control::ToggleSize));
    }

    #[test]
    fn leaves_out_what_does_not_work() {
        assert_eq!(at(true, None, 300, 290), None);
        assert_eq!(at(false, Some(0), 50, 290), None);
        assert_eq!(at(false, Some(0), 60, 290), Some(Control::Progress(0)));
    }
}
