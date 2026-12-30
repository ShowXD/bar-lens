use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DASH_STYLE_DASH, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
use windows::core::{PCWSTR, Result, w};

use crate::chart::{Card, Icon, Point, Trend, free_place};

const TEXT_FONT: PCWSTR = w!("Segoe UI Variable");
const ICON_FONT: PCWSTR = w!("Segoe Fluent Icons");
const STALE_OPACITY: f32 = 0.45;
/// Keeps the texts readable on top of the chart.
const LINE_OPACITY: f32 = 0.8;
const HOVERED_LINE_OPACITY: f32 = 0.5;
const OUTLINE_OPACITY: f32 = 0.5;
const TEXT_LINE_HEIGHT: f32 = 15.0;
const NAME_SIZE: f32 = 11.0;
const PRICE_SIZE: f32 = 13.0;
/// For the date of a holiday and the like.
const NOTE_SIZE: f32 = 8.0;

/// As 0xRRGGBB.
struct Colors {
    up: u32,
    down: u32,
    neutral: u32,
    /// Close to the taskbar, around the texts.
    outline: u32,
}

/// Taiwan shows rising prices in red and falling ones in green.
const DARK: Colors = Colors {
    up: 0xff6b6b,
    down: 0x4cc38a,
    neutral: 0xffffff,
    outline: 0x101010,
};
const LIGHT: Colors = Colors {
    up: 0xc42b1c,
    down: 0x0f7b0f,
    neutral: 0x1a1a1a,
    outline: 0xf0f0f0,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    pub is_light: bool,
    pub is_hovered: bool,
}

pub struct Renderer {
    direct2d: ID2D1Factory,
    direct_write: IDWriteFactory,
    /// Where the texts were last. There is only one widget.
    text_place: Cell<Option<Point>>,
}

/// A generous estimate, which is enough to keep the text off the chart.
fn text_width(text: &str, size: f32) -> f32 {
    let widths = text.chars().map(|character| match character {
        '.' | ',' | ' ' => 0.3,
        _ if character.is_ascii() => 0.6,
        _ => 1.0,
    });
    widths.sum::<f32>() * size
}

/// Rows go from top to bottom.
fn bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A memory DC with a 32-bit bitmap selected into it.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Result<Self> {
        let info = bitmap_info(width, height);
        // SAFETY: `info` describes a valid 32-bit DIB; every handle is released here or in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut pixels = std::ptr::null_mut();
            match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0) {
                Ok(bitmap) => Ok(Self {
                    dc,
                    bitmap,
                    previous: SelectObject(dc, bitmap.into()),
                }),
                Err(error) => {
                    let _ = DeleteDC(dc);
                    Err(error)
                }
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: Handles are owned by this value and the bitmap is deselected before deletion.
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

impl Renderer {
    pub fn new() -> Result<Self> {
        // SAFETY: Factory creation has no preconditions; both stay on the UI thread.
        unsafe {
            Ok(Self {
                direct2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                direct_write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                text_place: Cell::new(None),
            })
        }
    }

    /// Draws `card` and presents it on the layered `window`.
    pub fn present(&self, window: HWND, appearance: Appearance, card: &Card) -> Result<()> {
        let Appearance { width, height, .. } = appearance;
        let canvas = Canvas::new(width, height)?;
        self.draw(&canvas, appearance, card)?;
        let size = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: `window` is our layered window and all pointers outlive the call.
        unsafe {
            UpdateLayeredWindow(
                window,
                None,
                None,
                Some(&size),
                Some(canvas.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
    }

    fn draw(&self, canvas: &Canvas, appearance: Appearance, card: &Card) -> Result<()> {
        let scale = appearance.dpi as f32 / 96.0;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            // Drawing is rare and tiny; software rendering avoids loading a GPU driver.
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            // Scales all coordinates below, which are in DIP.
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            ..Default::default()
        };
        let bounds = RECT {
            left: 0,
            top: 0,
            right: appearance.width,
            bottom: appearance.height,
        };
        // SAFETY: The render target is bound to `canvas`, which outlives this call.
        unsafe {
            let target = self.direct2d.CreateDCRenderTarget(&properties)?;
            target.BindDC(canvas.dc, &bounds)?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.BeginDraw();
            // Windows sends the mouse through pixels without any color. See `catch_mouse`.
            target.Clear(Some(&D2D1_COLOR_F {
                a: 1.0 / 255.0,
                ..Default::default()
            }));
            let drawn = self.draw_card(&target, appearance, card);
            // Has to follow BeginDraw in any case.
            target.EndDraw(None, None)?;
            drawn
        }
    }

    fn draw_card(
        &self,
        target: &ID2D1RenderTarget,
        appearance: Appearance,
        card: &Card,
    ) -> Result<()> {
        let to_dip = |pixels: i32| pixels as f32 * 96.0 / appearance.dpi as f32;
        let (width, height) = (to_dip(appearance.width), to_dip(appearance.height));
        let opacity = if card.is_stale { STALE_OPACITY } else { 1.0 };
        let brush = |color: u32, opacity: f32| {
            let channel = |shift: u32| (color >> shift & 0xff) as f32 / 255.0;
            let color = D2D1_COLOR_F {
                r: channel(16),
                g: channel(8),
                b: channel(0),
                a: opacity,
            };
            // SAFETY: `color` outlives the call.
            unsafe { target.CreateSolidColorBrush(&color, None) }
        };
        let colors = if appearance.is_light { &LIGHT } else { &DARK };
        let neutral = brush(colors.neutral, 1.0)?;
        let color_of = |trend| match trend {
            Trend::Up => colors.up,
            Trend::Down => colors.down,
            Trend::Neutral => colors.neutral,
        };
        let line_opacity = if appearance.is_hovered {
            HOVERED_LINE_OPACITY
        } else {
            LINE_OPACITY
        };
        let trend_brush = |trend| brush(color_of(trend), line_opacity * opacity);
        let (up, down, flat) = (
            trend_brush(Trend::Up)?,
            trend_brush(Trend::Down)?,
            trend_brush(Trend::Neutral)?,
        );
        let brush_of = |trend| match trend {
            Trend::Up => &up,
            Trend::Down => &down,
            Trend::Neutral => &flat,
        };

        let chart = D2D_RECT_F {
            left: 2.0,
            top: 4.0,
            right: width - 2.0,
            bottom: height - 4.0,
        };
        let mut banner = D2D_RECT_F {
            top: 1.0,
            bottom: 12.0,
            ..chart
        };
        if let Some(icon) = card.icon {
            let glyph = match icon {
                Icon::Disconnected => "\u{F384}",
                Icon::Warning => "\u{E7BA}",
            };
            self.draw_text(
                target,
                glyph,
                ICON_FONT,
                10.0,
                banner,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                &neutral,
            )?;
            banner.right -= 13.0;
        }
        if card.is_mock {
            self.draw_text(
                target,
                "MOCK",
                TEXT_FONT,
                8.0,
                banner,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                &neutral,
            )?;
        }
        if let Some(note) = &card.note {
            let area = D2D_RECT_F {
                top: height - 12.0,
                bottom: height - 1.0,
                ..chart
            };
            self.draw_text(
                target,
                note,
                TEXT_FONT,
                NOTE_SIZE,
                area,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                &neutral,
            )?;
        }

        // Naming the point type would need a direct dependency on windows-numerics.
        let place = |position: Point| {
            let mut ellipse = D2D1_ELLIPSE::default();
            ellipse.point.x = chart.left + position.x as f32 * (chart.right - chart.left);
            ellipse.point.y = chart.top + position.y as f32 * (chart.bottom - chart.top);
            ellipse.point
        };
        // SAFETY: All interfaces belong to this thread.
        unsafe {
            if card.has_reference {
                let dashed = self.direct2d.CreateStrokeStyle(
                    &D2D1_STROKE_STYLE_PROPERTIES {
                        dashStyle: D2D1_DASH_STYLE_DASH,
                        ..Default::default()
                    },
                    None,
                )?;
                let [left, right] = [0.0, 1.0].map(|x| place(Point { x, y: 0.5 }));
                target.DrawLine(left, right, &brush(colors.neutral, 0.4)?, 1.0, &dashed);
            }
            for line in &card.lines {
                target.DrawLine(
                    place(line.from),
                    place(line.to),
                    brush_of(line.trend),
                    1.3,
                    None,
                );
            }
        }

        let (first, second) = card.texts(appearance.is_hovered);
        let outline = brush(colors.outline, OUTLINE_OPACITY * opacity)?;
        // The same place for both, so that the texts stay where they are under the pointer.
        let block = [card.texts(false), card.texts(true)]
            .into_iter()
            .flat_map(|(first, second)| [(first, NAME_SIZE), (second, PRICE_SIZE)])
            .map(|(text, size)| text_width(text, size))
            .fold(0.0, f32::max)
            .min(chart.right - chart.left);
        let share = |x: f32, y: f32| Point {
            x: f64::from((x - chart.left) / (chart.right - chart.left)),
            y: f64::from((y - chart.top) / (chart.bottom - chart.top)),
        };
        let mut taken = Vec::new();
        let banner_width = chart.right - banner.right + if card.is_mock { 25.0 } else { 0.0 };
        if banner_width > 0.0 {
            let left = chart.right - banner_width;
            taken.push((share(left, 0.0), share(width, banner.bottom)));
        }
        if let Some(note) = &card.note {
            let left = chart.right - text_width(note, NOTE_SIZE);
            taken.push((share(left, height - 12.0), share(width, height)));
        }
        let size = (
            f64::from(block / (chart.right - chart.left)),
            f64::from(2.0 * TEXT_LINE_HEIGHT / (chart.bottom - chart.top)),
        );
        let position = free_place(&card.lines, &taken, size, self.text_place.get());
        self.text_place.set(Some(position));
        let position = place(position);
        for (text, size, color, top) in [
            (first, NAME_SIZE, colors.neutral, position.y),
            (
                second,
                PRICE_SIZE,
                color_of(card.trend),
                position.y + TEXT_LINE_HEIGHT,
            ),
        ] {
            let draw = |x: f32, y: f32, brush| {
                let area = D2D_RECT_F {
                    left: position.x + x,
                    top: top + y,
                    right: position.x + block + x,
                    bottom: top + TEXT_LINE_HEIGHT + y,
                };
                let alignment = DWRITE_TEXT_ALIGNMENT_CENTER;
                self.draw_text(target, text, TEXT_FONT, size, area, alignment, brush)
            };
            for x in [-1.0, 0.0, 1.0] {
                for y in [-1.0, 0.0, 1.0] {
                    draw(x, y, &outline)?;
                }
            }
            draw(0.0, 0.0, &brush(color, opacity)?)?;
        }
        Ok(())
    }

    /// Draws one line, centered vertically.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a plain property of the text"
    )]
    fn draw_text(
        &self,
        target: &ID2D1RenderTarget,
        text: &str,
        font: PCWSTR,
        size: f32,
        area: D2D_RECT_F,
        alignment: DWRITE_TEXT_ALIGNMENT,
        brush: &ID2D1SolidColorBrush,
    ) -> Result<()> {
        let text: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: The font names are static, and all interfaces belong to this thread.
        unsafe {
            let format = self.direct_write.CreateTextFormat(
                font,
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-tw"),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            format.SetTextAlignment(alignment)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            target.DrawText(
                &text,
                &format,
                &area,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Gdi::{GetDC, GetDIBits, ReleaseDC};

    use super::*;
    use crate::chart::Line;

    /// Blue, green, red and alpha of every pixel, from top to bottom.
    fn pixels(canvas: &Canvas, width: i32, height: i32) -> Vec<[u8; 4]> {
        let mut info = bitmap_info(width, height);
        let mut pixels = vec![[0u8; 4]; (width * height) as usize];
        // SAFETY: `pixels` has the size that `info` describes. The bitmap may stay selected,
        // because Direct2D has finished drawing.
        unsafe {
            let screen = GetDC(None);
            let lines = GetDIBits(
                screen,
                canvas.bitmap,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, screen);
            assert_eq!(lines, height);
        }
        pixels
    }

    fn cards() -> Vec<Card> {
        let line = |from: (f64, f64), to: (f64, f64), trend| Line {
            from: Point {
                x: from.0,
                y: from.1,
            },
            to: Point { x: to.0, y: to.1 },
            trend,
        };
        let open = Card {
            name: "台積電".into(),
            code: "2330".into(),
            price: Some("10,084.00".into()),
            change: Some("▲ 0.84%".into()),
            trend: Trend::Up,
            lines: vec![
                line((0.0, 0.5), (0.1, 0.9), Trend::Down),
                line((0.1, 0.9), (0.2, 0.5), Trend::Down),
                line((0.2, 0.5), (0.35, 0.1), Trend::Up),
                line((0.35, 0.1), (0.6, 0.3), Trend::Up),
            ],
            has_reference: true,
            note: None,
            icon: None,
            is_stale: false,
            is_mock: true,
        };
        let stale = Card {
            is_stale: true,
            ..open.clone()
        };
        let disconnected = Card {
            icon: Some(Icon::Disconnected),
            ..open.clone()
        };
        let warning = Card {
            icon: Some(Icon::Warning),
            note: Some("時段未知".into()),
            ..open.clone()
        };
        let holiday = Card {
            price: Some("9,950.00".into()),
            change: Some("▼ 0.50%".into()),
            trend: Trend::Down,
            note: Some("12/24".into()),
            ..open.clone()
        };
        let before_open = Card {
            price: None,
            change: None,
            trend: Trend::Neutral,
            lines: Vec::new(),
            ..open.clone()
        };
        vec![open, stale, disconnected, warning, holiday, before_open]
    }

    /// Set `BARLENS_GALLERY` to a file name to look at the result.
    #[test]
    fn draws_every_state() {
        let renderer = Renderer::new().unwrap();
        let (columns, rows) = (6, 6);
        let (cell_width, cell_height) = (200, 76);
        let mut gallery = vec![[0u8; 4]; (columns * cell_width * rows * cell_height) as usize];
        let styles = [
            (false, 120, 96, false),
            (false, 120, 96, true),
            (true, 120, 96, false),
            (true, 120, 96, true),
            (false, 96, 96, true),
            (false, 120, 144, true),
        ];
        for (column, (is_light, width_dip, dpi, is_hovered)) in styles.into_iter().enumerate() {
            for (row, card) in cards().iter().enumerate() {
                let appearance = Appearance {
                    width: width_dip * dpi as i32 / 96,
                    height: 48 * dpi as i32 / 96,
                    dpi,
                    is_light,
                    is_hovered,
                };
                let canvas = Canvas::new(appearance.width, appearance.height).unwrap();
                renderer.draw(&canvas, appearance, card).unwrap();
                let pixels = pixels(&canvas, appearance.width, appearance.height);
                assert!(pixels.iter().any(|pixel| pixel[3] > 100));
                let colors = if is_light { &LIGHT } else { &DARK };
                let has_color = |color: u32| {
                    let color = color.to_le_bytes();
                    pixels
                        .iter()
                        .any(|pixel| pixel[..3] == color[..3] && pixel[3] == 255)
                };
                for (trend, color) in [(Trend::Up, colors.up), (Trend::Down, colors.down)] {
                    let is_bright = card.trend == trend && !card.is_stale;
                    assert_eq!(has_color(color), is_bright, "{row} {column}");
                }
                let background = if is_light { 235 } else { 32 };
                for y in 0..cell_height {
                    for x in 0..cell_width {
                        let pixel = if x < appearance.width && y < appearance.height {
                            pixels[(y * appearance.width + x) as usize]
                        } else {
                            [0; 4]
                        };
                        let blend = |channel: u8| {
                            channel.saturating_add(
                                (background * (255 - i32::from(pixel[3])) / 255) as u8,
                            )
                        };
                        let left = column as i32 * cell_width + x;
                        let top = row as i32 * cell_height + y;
                        gallery[(top * columns * cell_width + left) as usize] =
                            [blend(pixel[0]), blend(pixel[1]), blend(pixel[2]), 255];
                    }
                }
            }
        }
        if let Ok(path) = std::env::var("BARLENS_GALLERY") {
            save(&path, &gallery, columns * cell_width, rows * cell_height);
        }
    }

    fn save(path: &str, pixels: &[[u8; 4]], width: i32, height: i32) {
        let size = 54 + pixels.len() * 4;
        let mut file = b"BM".to_vec();
        for value in [
            size as i32,
            0,
            54,
            40,
            width,
            -height,
            32 << 16 | 1,
            0,
            0,
            0,
            0,
            0,
            0,
        ] {
            file.extend(value.to_le_bytes());
        }
        file.extend(pixels.iter().flatten());
        std::fs::write(path, file).unwrap();
    }
}
