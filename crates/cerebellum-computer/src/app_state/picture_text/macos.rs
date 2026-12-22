use cerebellum_macos::{detect_picture_rectangles, recognize_picture_text, VisionQuad};

use super::contract::{
    OutlinePass, Pass, PictureTextPasses, RawLine, RawLineGeometry, RawQuad, TextPass,
};

pub(super) struct VisionPasses;

impl PictureTextPasses for VisionPasses {
    fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass> {
        let Some(pass) = recognize_picture_text(bgra, width, height) else {
            return Pass::Unavailable;
        };
        Pass::Completed(TextPass {
            lines: pass
                .lines
                .into_iter()
                .map(|line| RawLine {
                    label: line.label,
                    geometry: RawLineGeometry::MacQuad(raw_quad(line.quad)),
                })
                .collect(),
            offered_over_cap: pass.offered_over_cap,
            oversized_labels_skipped: pass.oversized_labels_skipped,
            text_angle_deg: None,
        })
    }

    fn outlines(&self, bgra: &[u8], width: u32, height: u32) -> OutlinePass {
        match detect_picture_rectangles(bgra, width, height) {
            Some(quads) => OutlinePass::Completed(quads.into_iter().map(raw_quad).collect()),
            None => OutlinePass::Failed,
        }
    }
}

// Keep Vision's named corners; geometry flips y when it converts to pixels.
fn raw_quad(quad: VisionQuad) -> RawQuad {
    RawQuad {
        top_left: quad.top_left,
        top_right: quad.top_right,
        bottom_right: quad.bottom_right,
        bottom_left: quad.bottom_left,
    }
}

#[cfg(test)]
mod tests {
    use cerebellum_macos::encode_scaled_jpeg;

    use super::super::check_released_jpeg;

    #[test]
    fn strict_decoder_accepts_native_jpeg_at_full_size_and_downscaled() {
        const WIDTH: usize = 800;
        const HEIGHT: usize = 400;
        let mut bgra = vec![255; WIDTH * HEIGHT * 4];
        for y in 160..218 {
            for x in 420..660 {
                if !(162..216).contains(&y) || !(422..658).contains(&x) {
                    let offset = (y * WIDTH + x) * 4;
                    bgra[offset..offset + 3].fill(0);
                }
            }
        }

        for (width, height) in [(800, 400), (400, 200)] {
            let jpeg = encode_scaled_jpeg(&bgra, WIDTH, HEIGHT, width, height)
                .expect("encode synthetic BGRA with the system encoder");
            assert!(
                check_released_jpeg(&jpeg, width as u32, height as u32),
                "the released-image decoder rejected the {width}x{height} system JPEG"
            );
        }
    }
}
