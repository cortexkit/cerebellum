use zune_core::{colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

use crate::app_state::image::ReleasedImage;

const MAX_AXIS: u32 = 4096;
const MAX_PIXELS: u64 = 4_194_304;
const MAX_JPEG_BYTES: usize = 4 * 1024 * 1024;

/// A bounded copy of the exact released JPEG, ready to move into the worker.
pub struct PictureTextInput {
    jpeg: Vec<u8>,
    width: u32,
    height: u32,
}

/// Tightly packed, top-down BGRA8 in released-image orientation.
pub struct DecodedPicture {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl PictureTextInput {
    /// Validate the advertised dimensions and byte length before copying or submitting work.
    pub fn from_released(image: &ReleasedImage) -> Option<Self> {
        let (width, height) = (image.width_px, image.height_px);
        if !within_limits(image.jpeg.len(), width, height) {
            return None;
        }
        Some(Self {
            jpeg: image.jpeg.clone(),
            width,
            height,
        })
    }

    /// Verify that the JPEG is complete, then decode it for the recognition passes.
    pub fn decode(&self) -> Option<DecodedPicture> {
        decode(&self.jpeg, self.width, self.height)
    }
}

fn within_limits(len: usize, width: u32, height: u32) -> bool {
    (1..=MAX_AXIS).contains(&width)
        && (1..=MAX_AXIS).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
        && len <= MAX_JPEG_BYTES
}

/// Exercise the production decoder against JPEG bytes emitted by native encoders.
#[cfg(any(test, feature = "test-support"))]
pub fn check_released_jpeg(jpeg: &[u8], width: u32, height: u32) -> bool {
    within_limits(jpeg.len(), width, height) && decode(jpeg, width, height).is_some()
}

// Return the marker's offset, not the start of any fill preceding it. A segment
// payload can contain another JPEG; only count markers in the outer image.
fn first_eoi(bytes: &[u8]) -> Option<usize> {
    if bytes.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2;
    let mut in_scan = false;
    loop {
        if in_scan {
            while *bytes.get(at)? != 0xFF {
                at += 1;
            }
        }
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        while *bytes.get(at + 1)? == 0xFF {
            at += 1;
        }
        let marker = bytes[at + 1];
        let marker_at = at;
        at += 2;

        if in_scan && matches!(marker, 0x00 | 0xD0..=0xD7) {
            continue;
        }
        in_scan = false;
        match marker {
            0xD9 => return Some(marker_at),
            0x00 | 0xD8 => return None,
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]));
        at = at.checked_add(length)?;
        if length < 2 || at > bytes.len() {
            return None;
        }
        in_scan = marker == 0xDA;
    }
}

fn decode(jpeg: &[u8], width: u32, height: u32) -> Option<DecodedPicture> {
    #[cfg(test)]
    tests::count(|counts| counts.walk_entries += 1);
    let eoi = first_eoi(jpeg).filter(|at| at + 2 == jpeg.len());
    #[cfg(test)]
    if eoi.is_none() {
        tests::count(|counts| counts.walk_rejections += 1);
    }
    eoi?;

    let options = DecoderOptions::new_safe()
        .set_max_width(MAX_AXIS as usize)
        .set_max_height(MAX_AXIS as usize)
        .set_strict_mode(true)
        .jpeg_set_max_scans(32)
        .jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(jpeg, options);
    #[cfg(test)]
    tests::count(|counts| counts.decode_headers += 1);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    if (u32::from(info.width), u32::from(info.height)) != (width, height)
        || decoder.get_output_colorspace() != Some(ColorSpace::BGRA)
    {
        return None;
    }

    let dimensions = (usize::from(info.width), usize::from(info.height));
    let packed_size = dimensions.0.checked_mul(dimensions.1)?.checked_mul(4)?;
    let size = decoder.output_buffer_size()?;
    if size != packed_size {
        return None;
    }
    let mut bgra = vec![0; size];
    #[cfg(test)]
    tests::count(|counts| counts.decode_into += 1);
    decoder.decode_into(&mut bgra).ok()?;
    if decoder.dimensions() != Some(dimensions)
        || decoder.get_output_colorspace() != Some(ColorSpace::BGRA)
    {
        return None;
    }
    Some(DecodedPicture {
        bgra,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use jpeg_encoder::{ColorType, Encoder};

    use super::*;
    use crate::app_state::image::ImageMapping;
    use crate::app_state::picture_text::{
        read_picture_text_with, OutlinePass, Pass, PictureTextPasses, TextPass,
    };

    #[derive(Debug, Default, PartialEq, Eq)]
    pub(super) struct DecodeCounts {
        pub(super) walk_entries: u32,
        pub(super) walk_rejections: u32,
        pub(super) decode_headers: u32,
        pub(super) decode_into: u32,
    }

    thread_local! {
        static COUNTS: Cell<DecodeCounts> = const { Cell::new(DecodeCounts {
            walk_entries: 0, walk_rejections: 0, decode_headers: 0, decode_into: 0,
        }) };
    }

    pub(super) fn count(update: impl FnOnce(&mut DecodeCounts)) {
        COUNTS.with(|counts| {
            let mut current = counts.take();
            update(&mut current);
            counts.set(current);
        });
    }

    const WALK_REJECTED: DecodeCounts = DecodeCounts {
        walk_entries: 1,
        walk_rejections: 1,
        decode_headers: 0,
        decode_into: 0,
    };
    const HEADER_ONLY: DecodeCounts = DecodeCounts {
        walk_entries: 1,
        walk_rejections: 0,
        decode_headers: 1,
        decode_into: 0,
    };
    const BODY_ATTEMPTED: DecodeCounts = DecodeCounts {
        decode_into: 1,
        ..HEADER_ONLY
    };

    fn encode(width: u16, height: u16, rgb: &[u8], progressive: bool) -> Vec<u8> {
        let mut jpeg = Vec::new();
        let mut encoder = Encoder::new(&mut jpeg, 90);
        encoder.set_progressive(progressive);
        encoder.encode(rgb, width, height, ColorType::Rgb).unwrap();
        jpeg
    }

    fn solid_jpeg(width: u16, height: u16, progressive: bool) -> Vec<u8> {
        let rgb = vec![48; usize::from(width) * usize::from(height) * 3];
        encode(width, height, &rgb, progressive)
    }

    fn released(jpeg: Vec<u8>, width_px: u32, height_px: u32) -> ReleasedImage {
        ReleasedImage {
            window_id: "8".to_owned(),
            window_frame: [0.0, 0.0, f64::from(width_px), f64::from(height_px)],
            jpeg,
            width_px,
            height_px,
            mapping: ImageMapping {
                window_origin_x: 0.0,
                window_origin_y: 0.0,
                crop_origin_x: 0.0,
                crop_origin_y: 0.0,
                scale: 0.5,
                backing_scale: 1.0,
                desktop_per_image_y: None,
            },
        }
    }

    fn test_decode(image: &ReleasedImage) -> (Option<DecodedPicture>, DecodeCounts) {
        COUNTS.with(Cell::take);
        let result = PictureTextInput::from_released(image).and_then(|input| input.decode());
        (result, COUNTS.with(Cell::take))
    }

    #[test]
    fn dimension_limits_precede_the_walk_and_decoder() {
        for (in_limit, over_limit) in [
            ((1, 1), (0, 1)),
            ((1, 1), (1, 0)),
            ((4096, 1), (4097, 1)),
            ((1, 4096), (1, 4097)),
            ((2048, 2048), (1985, 2113)), // 4,194,304 vs. 4,194,305 pixels
        ] {
            let mut image = released(
                solid_jpeg(in_limit.0 as u16, in_limit.1 as u16, false),
                in_limit.0,
                in_limit.1,
            );
            let (decoded, counts) = test_decode(&image);
            assert!(decoded.is_some(), "in-limit dimensions {in_limit:?}");
            assert_eq!(counts, BODY_ATTEMPTED);

            (image.width_px, image.height_px) = over_limit;
            let (decoded, counts) = test_decode(&image);
            assert!(decoded.is_none(), "over-limit dimensions {over_limit:?}");
            assert_eq!(counts, DecodeCounts::default());
        }
    }

    fn pad_with_comments(jpeg: &[u8], size: usize) -> Vec<u8> {
        let mut padded = Vec::with_capacity(size);
        padded.extend_from_slice(&jpeg[..2]);
        let mut remaining = size - jpeg.len();
        let max_segment = usize::from(u16::MAX) + 2;
        while remaining != 0 {
            let segment = if remaining > max_segment {
                max_segment.min(remaining - 4)
            } else {
                remaining
            };
            padded.extend_from_slice(&[0xFF, 0xFE]);
            padded.extend_from_slice(&u16::try_from(segment - 2).unwrap().to_be_bytes());
            padded.resize(padded.len() + segment - 4, 0xA5);
            remaining -= segment;
        }
        padded.extend_from_slice(&jpeg[2..]);
        assert_eq!(padded.len(), size);
        padded
    }

    #[test]
    fn jpeg_byte_limit_precedes_the_walk_and_decoder() {
        let jpeg = solid_jpeg(16, 16, false);
        let image = released(pad_with_comments(&jpeg, 4_194_304), 16, 16);
        let (decoded, counts) = test_decode(&image);
        assert!(decoded.is_some());
        assert_eq!(counts, BODY_ATTEMPTED);

        let image = released(pad_with_comments(&jpeg, 4_194_305), 16, 16);
        let (decoded, counts) = test_decode(&image);
        assert!(decoded.is_none());
        assert_eq!(counts, DecodeCounts::default());
    }

    #[test]
    fn incomplete_or_trailing_jpeg_never_enters_the_decoder() {
        let jpeg = solid_jpeg(32, 24, false);
        let mut oversized_segment = jpeg.clone();
        oversized_segment.splice(2..2, [0xFF, 0xFE, 0xFF, 0xFF]);
        let mut trailing = jpeg.clone();
        trailing.extend_from_slice(&[1, 2, 0xFF, 0xD9]);
        for (name, broken) in [
            ("cut in half", jpeg[..jpeg.len() / 2].to_vec()),
            ("missing EOI", jpeg[..jpeg.len() - 2].to_vec()),
            ("segment too long", oversized_segment),
            ("trailing bytes and a second EOI", trailing),
        ] {
            let (decoded, counts) = test_decode(&released(broken, 32, 24));
            assert!(decoded.is_none(), "{name}");
            assert_eq!(counts, WALK_REJECTED, "{name}");
        }
    }

    #[test]
    fn corrupt_entropy_reaches_strict_body_decode_and_fails() {
        let mut jpeg = solid_jpeg(32, 24, false);
        let sos = jpeg
            .windows(2)
            .position(|pair| pair == [0xFF, 0xDA])
            .unwrap();
        let length = usize::from(u16::from_be_bytes([jpeg[sos + 2], jpeg[sos + 3]]));
        let entropy_start = sos + 2 + length;
        let eoi = jpeg.len() - 2;
        // An all-ones prefix is not a valid JPEG Huffman code. Stuff each FF
        // so the structural walk sees data, not a new marker.
        jpeg.splice(entropy_start..eoi, [0xFF, 0x00].repeat(16));
        let (decoded, counts) = test_decode(&released(jpeg, 32, 24));
        assert!(decoded.is_none());
        assert_eq!(counts, BODY_ATTEMPTED);
    }

    #[test]
    fn payload_eoi_progressive_scans_and_final_fill_still_decode() {
        let jpeg = solid_jpeg(32, 24, false);
        let mut embedded_eoi = jpeg.clone();
        embedded_eoi.splice(2..2, [0xFF, 0xFE, 0, 6, 0xFF, 0xD9, 1, 2]);
        let progressive = solid_jpeg(32, 24, true);
        assert!(
            progressive
                .windows(2)
                .filter(|pair| *pair == [0xFF, 0xDA])
                .count()
                > 2
        );
        let mut filled = jpeg;
        filled.insert(filled.len() - 2, 0xFF);

        let eoi = filled.len() - 2;
        let mut trailing = filled.clone();
        trailing.extend_from_slice(&[1, 2, 0xFF, 0xD9]);
        assert_eq!(first_eoi(&filled), Some(eoi));
        assert_eq!(first_eoi(&trailing), Some(eoi));
        let (decoded, counts) = test_decode(&released(trailing, 32, 24));
        assert!(decoded.is_none());
        assert_eq!(counts, WALK_REJECTED);

        for jpeg in [embedded_eoi, progressive, filled] {
            let (decoded, counts) = test_decode(&released(jpeg, 32, 24));
            assert!(decoded.is_some());
            assert_eq!(counts, BODY_ATTEMPTED);
        }
    }

    #[test]
    fn stuffed_bytes_and_restart_markers_keep_the_walk_in_entropy_data() {
        // The walk checks segment boundaries, not the contents of the scan header.
        let scan = [
            0xFF, 0xD8, 0xFF, 0xDA, 0, 2, 0xFF, 0x00, 0x9A, 0xFF, 0xD0, 0x01, 0xFF, 0xD7, 0x02,
            0xFF, 0xD9,
        ];
        assert_eq!(first_eoi(&scan), Some(15));
    }

    #[test]
    fn header_mismatch_never_decodes_the_body() {
        let mut image = released(solid_jpeg(32, 24, false), 32, 25);
        let (decoded, counts) = test_decode(&image);
        assert!(decoded.is_none());
        assert_eq!(counts, HEADER_ONLY);

        image.height_px = 24;
        let (decoded, counts) = test_decode(&image);
        assert!(decoded.is_some());
        assert_eq!(counts, BODY_ATTEMPTED);
        assert!(check_released_jpeg(&image.jpeg, 32, 24));
        assert!(!check_released_jpeg(&image.jpeg, 32, 25));
    }

    #[test]
    fn pass_sees_packed_top_down_bgra_instead_of_exif_orientation() {
        const WIDTH: u16 = 45;
        const HEIGHT: u16 = 35;
        let mut rgb = Vec::new();
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                rgb.extend_from_slice(match (y < 16, x < 24) {
                    (true, true) => &[230, 15, 20],
                    (true, false) => &[20, 220, 25],
                    (false, true) => &[20, 15, 230],
                    (false, false) => &[26, 26, 26],
                });
            }
        }
        let mut jpeg = encode(WIDTH, HEIGHT, &rgb, false);
        // APP1 EXIF, little-endian TIFF, one SHORT tag: orientation = 6 (rotate 90°).
        jpeg.splice(
            2..2,
            [
                0xFF, 0xE1, 0, 34, b'E', b'x', b'i', b'f', 0, 0, b'I', b'I', 42, 0, 8, 0, 0, 0, 1,
                0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
            ],
        );
        let image = released(jpeg, u32::from(WIDTH), u32::from(HEIGHT));
        let input = PictureTextInput::from_released(&image).unwrap();
        let decoded = input
            .decode()
            .expect("decode with EXIF orientation present");

        struct CheckLayout;

        impl PictureTextPasses for CheckLayout {
            fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass> {
                assert_eq!((width, height), (u32::from(WIDTH), u32::from(HEIGHT)));
                assert_eq!(bgra.len(), usize::from(WIDTH) * usize::from(HEIGHT) * 4);
                assert!(bgra.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));

                let at = |x, y| {
                    let start = (y * usize::from(WIDTH) + x) * 4;
                    &bgra[start..start + 4]
                };
                for (x, y, dominant) in [(7, 7, 2), (36, 7, 1), (7, 27, 0)] {
                    let pixel = at(x, y);
                    assert!(pixel[dominant] > 170, "wrong dominant channel at {x},{y}");
                    for (channel, &value) in pixel[..3].iter().enumerate() {
                        if channel != dominant {
                            assert!(value < 70, "unexpected channel at {x},{y}");
                        }
                    }
                }
                assert!(at(36, 27)[..3].iter().all(|&value| value < 60));
                Pass::Completed(TextPass {
                    lines: Vec::new(),
                    offered_over_cap: false,
                    oversized_labels_skipped: 0,
                    text_angle_deg: None,
                })
            }

            fn outlines(&self, _: &[u8], _: u32, _: u32) -> OutlinePass {
                OutlinePass::NotRun
            }
        }

        let facts = read_picture_text_with(
            &CheckLayout,
            &decoded.bgra,
            decoded.width,
            decoded.height,
            &|| true,
        );
        assert!(matches!(facts.text, Pass::Completed(_)));
    }
}
