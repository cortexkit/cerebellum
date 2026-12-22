use cerebellum_windows::{recognize_picture_text, OcrTextPass};

use super::contract::{
    OutlinePass, Pass, PictureTextPasses, RawLine, RawLineGeometry, RawRect, TextPass,
};

pub(super) struct OcrPasses;

impl PictureTextPasses for OcrPasses {
    fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass> {
        match recognize_picture_text(bgra, width, height) {
            Some(pass) => Pass::Completed(raw_text_pass(pass)),
            None => Pass::Unavailable,
        }
    }

    fn outlines(&self, _bgra: &[u8], _width: u32, _height: u32) -> OutlinePass {
        OutlinePass::NotRun
    }
}

fn raw_text_pass(pass: OcrTextPass) -> TextPass {
    TextPass {
        lines: pass
            .lines
            .into_iter()
            .map(|line| RawLine {
                label: line.label,
                geometry: RawLineGeometry::WindowsWords(
                    line.words
                        .into_iter()
                        .map(|rect| RawRect {
                            x: rect.x,
                            y: rect.y,
                            width: rect.width,
                            height: rect.height,
                        })
                        .collect(),
                ),
            })
            .collect(),
        offered_over_cap: pass.offered_over_cap,
        oversized_labels_skipped: pass.oversized_labels_skipped,
        text_angle_deg: pass.text_angle_deg,
    }
}

#[cfg(test)]
mod tests {
    use cerebellum_windows::{OcrLine, OcrWordRect};

    use super::*;

    #[test]
    fn preserves_raw_word_rects_and_pass_metadata() {
        let pass = raw_text_pass(OcrTextPass {
            lines: vec![OcrLine {
                label: "Save copy".to_owned(),
                words: vec![
                    OcrWordRect {
                        x: 16.25,
                        y: 33.5,
                        width: 52.75,
                        height: 24.0,
                    },
                    OcrWordRect {
                        x: 80.0,
                        y: 34.0,
                        width: -1.0,
                        height: 23.0,
                    },
                ],
            }],
            offered_over_cap: true,
            oversized_labels_skipped: 2,
            text_angle_deg: Some(-0.25),
        });
        assert!(pass.offered_over_cap);
        assert_eq!(pass.oversized_labels_skipped, 2);
        assert_eq!(pass.text_angle_deg, Some(-0.25));
        let [line] = &pass.lines[..] else {
            panic!("expected one recognized line");
        };
        assert_eq!(line.label, "Save copy");
        let RawLineGeometry::WindowsWords(words) = &line.geometry else {
            panic!("expected raw Windows word rectangles");
        };
        assert_eq!(
            words
                .iter()
                .map(|r| (r.x, r.y, r.width, r.height))
                .collect::<Vec<_>>(),
            [(16.25, 33.5, 52.75, 24.0), (80.0, 34.0, -1.0, 23.0)]
        );
    }
}
