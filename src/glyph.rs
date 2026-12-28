//! Symbols of the icon font of Windows as bitmaps for menu items.

use windows::Win32::Foundation::COLORREF;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_NOCLIP,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FW_NORMAL, GdiFlush, HBITMAP,
    HDC, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::{Error, Result, w};

pub struct Glyph(pub HBITMAP);

impl Drop for Glyph {
    fn drop(&mut self) {
        // SAFETY: The bitmap is owned and deleted once.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

struct MemoryContext(HDC);

impl Drop for MemoryContext {
    fn drop(&mut self) {
        // SAFETY: The context is owned and deleted once.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

impl Glyph {
    /// Draws `symbol` into a square of `size` pixels, dark for a light menu and the other way
    /// around.
    pub fn new(symbol: char, size: i32, is_light: bool) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut area = RECT {
            left: 0,
            top: 0,
            right: size,
            bottom: size,
        };
        let mut text: Vec<u16> = symbol.encode_utf16(&mut [0; 2]).to_vec();
        // SAFETY: All handles are released here or by their owners, and none is deleted while it
        // is selected. The pixels belong to the bitmap and are 32 bits each.
        unsafe {
            let context = MemoryContext(CreateCompatibleDC(None));
            let mut pixels = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(context.0), &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
            let glyph = Self(bitmap);
            let font = CreateFontW(
                -size,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe Fluent Icons"),
            );
            if font.is_invalid() {
                return Err(Error::from_thread());
            }
            let previous_bitmap = SelectObject(context.0, bitmap.into());
            let previous_font = SelectObject(context.0, font.into());
            SetBkMode(context.0, TRANSPARENT);
            SetTextColor(context.0, COLORREF(0x00ff_ffff));
            DrawTextW(
                context.0,
                &mut text,
                &mut area,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
            );
            SelectObject(context.0, previous_font);
            SelectObject(context.0, previous_bitmap);
            let _ = DeleteObject(font.into());
            // GDI may still be drawing.
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts_mut(pixels.cast(), (size * size) as usize);
            for pixel in pixels {
                *pixel = colored(*pixel, is_light);
            }
            Ok(glyph)
        }
    }
}

/// GDI leaves the alpha channel alone. How white it drew a pixel says how opaque it has to be.
fn colored(drawn: u32, is_light: bool) -> u32 {
    let opacity = drawn & 0xff;
    let color = if is_light { 0x20 } else { 0xff };
    let premultiplied = color * opacity / 0xff;
    opacity << 24 | premultiplied << 16 | premultiplied << 8 | premultiplied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_brightness_into_opacity() {
        assert_eq!(colored(0x0000_0000, true), 0);
        assert_eq!(colored(0x00ff_ffff, false), 0xffff_ffff);
        assert_eq!(colored(0x00ff_ffff, true), 0xff20_2020);
        assert_eq!(colored(0x0080_8080, false), 0x8080_8080);
    }
}
