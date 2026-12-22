//! Synthetic picture text drawn into a memory DC; no user windows or display DC.

use std::mem::size_of;
use std::ptr::null_mut;

use windows::core::{w, Error, Result};
use windows::Win32::Foundation::E_FAIL;
use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush,
    GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor, TextOutW, ANTIALIASED_QUALITY,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, CLR_INVALID, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, FW_NORMAL, HBITMAP, HDC, HFONT, OUT_DEFAULT_PRECIS, TRANSPARENT,
};

pub(crate) const WIDTH: i32 = 800;
pub(crate) const HEIGHT: i32 = 400;
const BYTE_COUNT: usize = (WIDTH * HEIGHT * 4) as usize;
const LEFT: i32 = 420;
const TOP: i32 = 160;
const BOX_WIDTH: i32 = 240;
const BOX_HEIGHT: i32 = 58;
const BORDER: i32 = 2;

#[derive(Default)]
struct MemoryGdi {
    dc: HDC,
    bitmap: HBITMAP,
    font: HFONT,
}

impl Drop for MemoryGdi {
    fn drop(&mut self) {
        // Deleting this memory DC deselects its bitmap and font.
        unsafe {
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
        }
    }
}

/// Draw the 800×400 outlined "Save copy" fixture as tightly packed BGRA8.
pub fn picture_text_fixture_bgra() -> Result<Vec<u8>> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: WIDTH,
            biHeight: -HEIGHT,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let phrase: Vec<u16> = "Save copy".encode_utf16().collect();
    // The DIB has WIDTH * 4 bytes per row. Its pointer stays live until the
    // guard drops the bitmap, and CPU access never overlaps GDI drawing.
    unsafe {
        let mut gdi = MemoryGdi {
            dc: CreateCompatibleDC(null_mut()),
            ..Default::default()
        };
        gdi_ok(!gdi.dc.is_null(), "CreateCompatibleDC")?;
        let mut bits = null_mut();
        gdi.bitmap = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        gdi_ok(!gdi.bitmap.is_null() && !bits.is_null(), "CreateDIBSection")?;
        bits.cast::<u8>().write_bytes(255, BYTE_COUNT);
        draw_outline(std::slice::from_raw_parts_mut(bits.cast(), BYTE_COUNT));
        gdi_ok(
            !SelectObject(gdi.dc, gdi.bitmap).is_null(),
            "SelectObject(bitmap)",
        )?;
        draw_label(&mut gdi, &phrase)?;
        gdi_ok(GdiFlush() != 0, "GdiFlush")?;
        let mut pixels = std::slice::from_raw_parts(bits.cast::<u8>(), BYTE_COUNT).to_vec();
        // BI_RGB leaves the high byte undefined; return opaque BGRA to callers.
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        Ok(pixels)
    }
}

fn draw_outline(pixels: &mut [u8]) {
    for y in 0..BOX_HEIGHT {
        for x in 0..BOX_WIDTH {
            if !(BORDER..BOX_WIDTH - BORDER).contains(&x)
                || !(BORDER..BOX_HEIGHT - BORDER).contains(&y)
            {
                let offset = (((TOP + y) * WIDTH + LEFT + x) * 4) as usize;
                pixels[offset..offset + 3].fill(0);
            }
        }
    }
}

unsafe fn draw_label(gdi: &mut MemoryGdi, phrase: &[u16]) -> Result<()> {
    gdi.font = CreateFontW(
        -32,
        0,
        0,
        0,
        FW_NORMAL as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.into(),
        OUT_DEFAULT_PRECIS.into(),
        CLIP_DEFAULT_PRECIS.into(),
        ANTIALIASED_QUALITY.into(),
        DEFAULT_PITCH.into(),
        w!("Arial").as_ptr(),
    );
    gdi_ok(!gdi.font.is_null(), "CreateFontW")?;
    gdi_ok(
        !SelectObject(gdi.dc, gdi.font).is_null(),
        "SelectObject(font)",
    )?;
    gdi_ok(SetBkMode(gdi.dc, TRANSPARENT as i32) != 0, "SetBkMode")?;
    gdi_ok(SetTextColor(gdi.dc, 0) != CLR_INVALID, "SetTextColor")?;

    let len = phrase.len() as i32;
    let mut size = SIZE::default();
    gdi_ok(
        GetTextExtentPoint32W(gdi.dc, phrase.as_ptr(), len, &mut size) != 0,
        "GetTextExtentPoint32W",
    )?;
    gdi_ok(
        (1..=BOX_WIDTH - 2 * BORDER).contains(&size.cx)
            && (1..=BOX_HEIGHT - 2 * BORDER).contains(&size.cy),
        "The fixture label does not fit its outline",
    )?;
    let x = LEFT + (BOX_WIDTH - size.cx) / 2;
    let y = TOP + (BOX_HEIGHT - size.cy) / 2;
    gdi_ok(
        TextOutW(gdi.dc, x, y, phrase.as_ptr(), len) != 0,
        "TextOutW",
    )
}

fn gdi_ok(ok: bool, operation: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::new(E_FAIL, operation))
    }
}
