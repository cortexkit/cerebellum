//! Raw Windows.Media.Ocr readings from an in-memory BGRA picture.

use crate::dll_search::require_registered_class;
use windows::core::Result;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::S_OK;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

const MAX_AXIS: u32 = 4096;
const MAX_PIXELS: usize = 4_194_304;
const MAX_LINES: u32 = 128;
const MAX_LABEL_BYTES: usize = 512;
const MAX_WORDS: u32 = 64;

pub struct OcrTextPass {
    pub lines: Vec<OcrLine>,
    pub offered_over_cap: bool,
    pub oversized_labels_skipped: u32,
    pub text_angle_deg: Option<f64>,
}

pub struct OcrLine {
    pub label: String,
    pub words: Vec<OcrWordRect>,
}

pub struct OcrWordRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self> {
        // A thread already initialized in a different mode fails here and
        // must not run RoUninitialize for this attempt.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // The synchronous reader keeps the guard on the initializing thread.
        unsafe { RoUninitialize() };
    }
}

/// Recognize tightly packed top-down BGRA8 on the calling blocking worker.
/// Missing language support or any native failure returns no pass.
pub fn recognize_picture_text(bgra: &[u8], width: u32, height: u32) -> Option<OcrTextPass> {
    if !(1..=MAX_AXIS).contains(&width) || !(1..=MAX_AXIS).contains(&height) {
        return None;
    }
    let pixels = width as usize * height as usize;
    if pixels > MAX_PIXELS || bgra.len() != pixels * 4 {
        return None;
    }

    let _apartment = Apartment::enter().ok()?;
    require_registered_class::<OcrEngine>().ok()?;
    require_registered_class::<DataWriter>().ok()?;
    require_registered_class::<SoftwareBitmap>().ok()?;
    let max_dimension = OcrEngine::MaxImageDimension().ok()?;
    if width > max_dimension || height > max_dimension {
        return None;
    }
    // The pinned binding returns an error for a successful null engine, too.
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().ok()?;
    let writer = DataWriter::new().ok()?;
    writer.WriteBytes(bgra).ok()?;
    let buffer = writer.DetachBuffer().ok()?;
    let bitmap = SoftwareBitmap::CreateWithAlpha(
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
        BitmapAlphaMode::Ignore,
    )
    .ok()?;
    bitmap.CopyFromBuffer(&buffer).ok()?;
    let result = engine.RecognizeAsync(&bitmap).ok()?.join().ok()?;
    read_facts(&result).ok()
}

fn read_facts(result: &OcrResult) -> Result<OcrTextPass> {
    let text_angle_deg = match result.TextAngle() {
        Ok(angle) => Some(angle.Value()?),
        // windows-core maps a successful null IReference to Error::empty().
        Err(error) if error.code() == S_OK => None,
        Err(error) => return Err(error),
    };
    let offered = result.Lines()?;
    let offered_count = offered.Size()?;
    let count = offered_count.min(MAX_LINES);
    let mut lines = Vec::with_capacity(count as usize);
    let mut oversized_labels_skipped = 0;
    for index in 0..count {
        let line = offered.GetAt(index)?;
        let Some(label) = bounded_label(&line.Text()?) else {
            oversized_labels_skipped += 1;
            continue;
        };
        let words = line.Words()?;
        let word_count = words.Size()?;
        let words = if word_count > MAX_WORDS {
            Vec::new()
        } else {
            (0..word_count)
                .map(|index| {
                    let rect = words.GetAt(index)?.BoundingRect()?;
                    Ok(OcrWordRect {
                        x: f64::from(rect.X),
                        y: f64::from(rect.Y),
                        width: f64::from(rect.Width),
                        height: f64::from(rect.Height),
                    })
                })
                .collect::<Result<Vec<_>>>()?
        };
        lines.push(OcrLine { label, words });
    }
    Ok(OcrTextPass {
        lines,
        offered_over_cap: offered_count > MAX_LINES,
        oversized_labels_skipped,
        text_angle_deg,
    })
}

fn bounded_label(wide: &[u16]) -> Option<String> {
    // Measure the raw text as UTF-8 without allocating a proportional copy of
    // an oversized HSTRING. Whitespace counts towards the same byte limit.
    let mut label = String::new();
    for scalar in char::decode_utf16(wide.iter().copied()) {
        let scalar = scalar.unwrap_or(char::REPLACEMENT_CHARACTER);
        if label.len() + scalar.len_utf8() > MAX_LABEL_BYTES {
            return None;
        }
        label.push(scalar);
    }
    Some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_label_limit_counts_utf8_bytes_and_whitespace() {
        let at_limit = "é".repeat(256);
        let over_limit = format!("{at_limit} ");
        let label = |text: &str| bounded_label(&text.encode_utf16().collect::<Vec<_>>());
        assert_eq!(label(&at_limit), Some(at_limit));
        assert_eq!(label(&over_limit), None);
        assert_eq!(label(&" ".repeat(513)), None);
    }
}
