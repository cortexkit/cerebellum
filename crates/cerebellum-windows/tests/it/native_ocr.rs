//! Opt-in measurement of Windows.Media.Ocr in this unpackaged test executable.

use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Foundation::Rect;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows_sys::Win32::Foundation::{GetLastError, APPMODEL_ERROR_NO_PACKAGE, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush,
    GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor, TextOutW, ANTIALIASED_QUALITY,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, CLR_INVALID, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, FW_NORMAL, HBITMAP, HDC, HFONT, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;

const WIDTH: i32 = 360;
const HEIGHT: i32 = 112;
const BYTE_COUNT: usize = (WIDTH * HEIGHT * 4) as usize;
const X: i32 = 32;
const Y: i32 = 28;

type ProbeResult<T> = Result<T, String>;

#[test]
#[ignore = "manual: opt-in: requires an installed Windows OCR recognizer"]
fn unpackaged_windows_media_ocr() {
    println!(
        "Windows.Media.Ocr synthetic probe arch={}",
        std::env::consts::ARCH
    );
    let start = Instant::now();
    let (send, receive) = mpsc::channel();
    // Initialize WinRT and use its objects on the same worker. A stalled call
    // cannot hold the test runner past the receive deadline.
    thread::Builder::new()
        .spawn(move || {
            let _ = send.send(probe());
        })
        .unwrap_or_else(|error| {
            panic!(
                "NOT VERIFIED: could not start OCR worker, Win32 code {:?}",
                error.raw_os_error()
            )
        });
    match receive.recv_timeout(Duration::from_secs(45)) {
        Ok(Ok(())) => println!("VERIFIED synthetic OCR elapsed={:?}", start.elapsed()),
        Ok(Err(reason)) => panic!("NOT VERIFIED after {:?}: {reason}", start.elapsed()),
        Err(error) => panic!(
            "NOT VERIFIED after {:?}: OCR worker {error}",
            start.elapsed()
        ),
    }
}

fn probe() -> ProbeResult<()> {
    let mut len = 0;
    // Pass no output buffer: only the status matters, never the package name.
    let status = unsafe { GetCurrentPackageFullName(&mut len, null_mut()) };
    if status != APPMODEL_ERROR_NO_PACKAGE {
        return Err(format!(
            "GetCurrentPackageFullName={status}, expected APPMODEL_ERROR_NO_PACKAGE"
        ));
    }
    println!("GetCurrentPackageFullName=APPMODEL_ERROR_NO_PACKAGE ({status})");

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // The guard is created after successful initialization on this thread.
            unsafe { RoUninitialize() };
        }
    }
    winrt("RoInitialize", unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)
    })?;
    let _apartment = Apartment;
    let engine = winrt(
        "TryCreateFromUserProfileLanguages",
        OcrEngine::TryCreateFromUserProfileLanguages(),
    )?;

    let (pixels, cells) = render_text()?;
    let (result, elapsed) = recognize(&engine, &pixels)?;
    let lines = winrt("Lines", result.Lines())?;
    let line_count = winrt("Lines.Size", lines.Size())?;
    if line_count != 1 {
        return Err(format!(
            "text image: lines={line_count}, expected one; OCR elapsed={elapsed:?}"
        ));
    }
    let line = winrt("Lines.GetAt", lines.GetAt(0))?;
    let text = winrt("Line.Text", line.Text())?.to_string_lossy();
    let words = winrt("Words", line.Words())?;
    let word_count = winrt("Words.Size", words.Size())?;
    println!(
        "text image: lines={line_count} text={text:?} words={word_count} OCR elapsed={elapsed:?}"
    );
    if text != "Save copy" || word_count != 2 {
        return Err("expected one line 'Save copy' containing two words".into());
    }
    let mut previous_right = 0.0;
    for (index, (expected, cell)) in ["Save", "copy"].into_iter().zip(cells).enumerate() {
        let word = winrt("Words.GetAt", words.GetAt(index as u32))?;
        let text = winrt("Word.Text", word.Text())?.to_string_lossy();
        let rect = winrt("BoundingRect", word.BoundingRect())?;
        println!("word {index}: {text:?} bounds={rect:?} expected_cell={cell:?}");
        if text != expected || !inside_cell(rect, cell) || rect.X < previous_right {
            return Err(format!(
                "word {index}: expected {expected:?} in its cell after the previous word"
            ));
        }
        previous_right = rect.X + rect.Width;
    }

    let white = vec![255; BYTE_COUNT];
    let (blank, elapsed) = recognize(&engine, &white)?;
    let blank_lines = winrt("blank Lines", blank.Lines())?;
    let line_count = winrt("blank Lines.Size", blank_lines.Size())?;
    let empty = winrt("blank Text", blank.Text())?.is_empty();
    println!("blank image: lines={line_count} empty_text={empty} OCR elapsed={elapsed:?}");
    if line_count != 0 || !empty {
        return Err("expected no text or lines on a white bitmap".into());
    }
    Ok(())
}

fn recognize(engine: &OcrEngine, pixels: &[u8]) -> ProbeResult<(OcrResult, Duration)> {
    let writer = winrt("DataWriter", DataWriter::new())?;
    winrt("WriteBytes", writer.WriteBytes(pixels))?;
    let buffer = winrt("DetachBuffer", writer.DetachBuffer())?;
    // A 32-bit BI_RGB DIB has BGR byte order and does not define the alpha byte.
    let bitmap = winrt(
        "SoftwareBitmap",
        SoftwareBitmap::CreateWithAlpha(
            BitmapPixelFormat::Bgra8,
            WIDTH,
            HEIGHT,
            BitmapAlphaMode::Ignore,
        ),
    )?;
    winrt("CopyFromBuffer", bitmap.CopyFromBuffer(&buffer))?;
    let start = Instant::now();
    let operation = winrt("RecognizeAsync", engine.RecognizeAsync(&bitmap))?;
    let result = winrt("RecognizeAsync completion", operation.join())?;
    Ok((result, start.elapsed()))
}

fn winrt<T>(operation: &str, result: windows::core::Result<T>) -> ProbeResult<T> {
    result.map_err(|error| format!("{operation}: HRESULT 0x{:08X}", error.code().0 as u32))
}

fn inside_cell(rect: Rect, cell: Rect) -> bool {
    // OCR boxes fit the ink, not the font metrics. Allow a small overhang at
    // the cell edges without accepting a box outside the bitmap.
    let margin = 4.0;
    let right = rect.X + rect.Width;
    let bottom = rect.Y + rect.Height;
    rect.Width > 0.0
        && rect.Height > 0.0
        && rect.X >= 0.0
        && rect.Y >= 0.0
        && right <= WIDTH as f32
        && bottom <= HEIGHT as f32
        && rect.X >= cell.X - margin
        && rect.Y >= cell.Y - margin
        && right <= cell.X + cell.Width + margin
        && bottom <= cell.Y + cell.Height + margin
}

#[derive(Default)]
struct MemoryGdi {
    dc: HDC,
    bitmap: HBITMAP,
    font: HFONT,
}

impl Drop for MemoryGdi {
    fn drop(&mut self) {
        // Deleting the DC releases its selections before we delete the objects.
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

fn render_text() -> ProbeResult<(Vec<u8>, [Rect; 2])> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: WIDTH,
            biHeight: -HEIGHT, // Top-down rows match the WinRT bitmap.
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let phrase: Vec<u16> = "Save copy".encode_utf16().collect();
    // All handles belong to this worker. No window or display DC is acquired.
    unsafe {
        let mut gdi = MemoryGdi {
            dc: CreateCompatibleDC(null_mut()),
            ..Default::default()
        };
        gdi_ok(!gdi.dc.is_null(), "CreateCompatibleDC")?;
        let mut bits = null_mut();
        gdi.bitmap = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if gdi.bitmap.is_null() || bits.is_null() {
            return Err(format!(
                "CreateDIBSection failed: Win32 code {}",
                GetLastError()
            ));
        }
        // Fill every byte with white, including the reserved high byte that GDI
        // need not write. The DIB is not yet selected into the DC.
        bits.cast::<u8>().write_bytes(255, BYTE_COUNT);
        gdi_ok(
            !SelectObject(gdi.dc, gdi.bitmap).is_null(),
            "SelectObject(bitmap)",
        )?;
        gdi.font = CreateFontW(
            -40,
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

        let extent = |text: &[u16]| -> ProbeResult<SIZE> {
            let mut size = SIZE::default();
            gdi_ok(
                GetTextExtentPoint32W(gdi.dc, text.as_ptr(), text.len() as i32, &mut size) != 0,
                "GetTextExtentPoint32W",
            )?;
            Ok(size)
        };
        let save = extent(&phrase[..4])?;
        let prefix = extent(&phrase[..5])?;
        let full = extent(&phrase)?;
        let cell = |left: i32, width: i32| Rect {
            X: (X + left) as f32,
            Y: Y as f32,
            Width: width as f32,
            Height: full.cy as f32,
        };
        gdi_ok(
            TextOutW(gdi.dc, X, Y, phrase.as_ptr(), phrase.len() as i32) != 0,
            "TextOutW",
        )?;
        gdi_ok(GdiFlush() != 0, "GdiFlush")?;
        // The flushed 32-bit DIB has exactly WIDTH * 4 bytes per row and is
        // still owned by the guard while we copy its initialized pixels.
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), BYTE_COUNT).to_vec();
        Ok((
            pixels,
            [cell(0, save.cx), cell(prefix.cx, full.cx - prefix.cx)],
        ))
    }
}

fn gdi_ok(ok: bool, operation: &str) -> ProbeResult<()> {
    ok.then_some(())
        .ok_or_else(|| format!("{operation} returned a GDI failure value"))
}
