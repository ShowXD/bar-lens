use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
use windows::core::{Result, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
    pub is_light: bool,
}

pub struct Renderer {
    direct2d: ID2D1Factory,
    direct_write: IDWriteFactory,
}

/// A memory DC with a 32-bit bitmap selected into it.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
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
            })
        }
    }

    /// Draws the fixed test pattern and presents it on the layered `window`.
    pub fn present(&self, window: HWND, appearance: Appearance) -> Result<()> {
        let Appearance { width, height, .. } = appearance;
        let canvas = Canvas::new(width, height)?;
        self.draw(&canvas, appearance)?;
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

    fn draw(&self, canvas: &Canvas, appearance: Appearance) -> Result<()> {
        let (width, height) = (appearance.width as f32, appearance.height as f32);
        let scale = appearance.dpi as f32 / 96.0;
        let shade = if appearance.is_light { 0.1 } else { 1.0 };
        let color = |opacity| D2D1_COLOR_F {
            r: shade,
            g: shade,
            b: shade,
            a: opacity,
        };
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            // Drawing is rare and tiny; software rendering avoids loading a GPU driver.
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            // Coordinates below are already physical pixels.
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let bounds = RECT {
            left: 0,
            top: 0,
            right: appearance.width,
            bottom: appearance.height,
        };
        let label: Vec<u16> = "TEST".encode_utf16().collect();
        let chart_left = 48.0 * scale;
        // Fractions of the chart area; a fixed shape that cannot be mistaken for market data.
        let shape = [(0.0, 0.7), (0.25, 0.3), (0.5, 0.7), (0.75, 0.3), (1.0, 0.7)];
        // shortcut: borrows the point type from D2D1_ELLIPSE because naming Vector2 needs a direct
        // windows-numerics dependency; add it when the real chart arrives in Phase 3.
        let point = |x, y| {
            let mut ellipse = D2D1_ELLIPSE::default();
            ellipse.point.x = x;
            ellipse.point.y = y;
            ellipse.point
        };
        let points =
            shape.map(|(x, y)| point(chart_left + x * (width - chart_left - scale), y * height));

        // SAFETY: The render target is bound to `canvas`, which outlives this call.
        unsafe {
            let target = self.direct2d.CreateDCRenderTarget(&properties)?;
            target.BindDC(canvas.dc, &bounds)?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let format = self.direct_write.CreateTextFormat(
                w!("Segoe UI Variable"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                12.0 * scale,
                w!("en-us"),
            )?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let foreground = target.CreateSolidColorBrush(&color(1.0), None)?;
            let baseline = target.CreateSolidColorBrush(&color(0.4), None)?;

            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F::default()));
            target.DrawText(
                &label,
                &format,
                &D2D_RECT_F {
                    left: 4.0 * scale,
                    top: 0.0,
                    right: chart_left,
                    bottom: height,
                },
                &foreground,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            let middle = height / 2.0;
            target.DrawLine(
                point(chart_left, middle),
                point(width, middle),
                &baseline,
                scale,
                None,
            );
            for pair in points.windows(2) {
                target.DrawLine(pair[0], pair[1], &foreground, 1.5 * scale, None);
            }
            target.EndDraw(None, None)
        }
    }
}
