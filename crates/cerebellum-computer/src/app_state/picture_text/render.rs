use super::PictureTextRows;
use crate::app_state::render::MAX_STATE_TEXT_BYTES;

const MAX_SUFFIX_BYTES: usize = 2048;
const MAX_ROWS: usize = 16;
const MAX_ESCAPED_LABEL_SCALARS: usize = 100;
const OMISSION_FOOTER: &str = "Some picture text was omitted.\n";

/// Render only the addition to the delivered private picture's `state_text`.
/// The caller must first verify that the picture accompanies that text.
pub fn render_picture_text_suffix(
    state_text: &str,
    image_id: &str,
    rows: &PictureTextRows,
) -> Option<String> {
    let budget = MAX_SUFFIX_BYTES.min(MAX_STATE_TEXT_BYTES.saturating_sub(state_text.len()));
    // Reserve room for the footer even when the last row might fit exactly.
    let row_end = budget.checked_sub(OMISSION_FOOTER.len())?;
    if rows.rows().is_empty() || image_id.len() >= row_end {
        return None;
    }
    let mut suffix = picture_text_prefix(state_text, image_id);
    let mut omitted = rows.omitted();
    let mut emitted = 0;
    // Geometry has already removed blank labels and duplicates and sorted the rows.
    for row in rows.rows() {
        let Some(label) = escape_label(row.label()) else {
            omitted = true;
            continue;
        };
        if emitted == MAX_ROWS {
            omitted = true;
            break;
        }
        let kind = if row.inside_rectangle() {
            "text inside a rectangle"
        } else {
            "text"
        };
        let line = format!("r{} · “{label}” · {kind}\n", emitted + 1);
        if suffix.len() + line.len() > row_end {
            omitted = true;
            break;
        }
        suffix.push_str(&line);
        emitted += 1;
    }
    if emitted == 0 {
        return None;
    }
    if omitted {
        suffix.push_str(OMISSION_FOOTER);
    }
    Some(suffix)
}

/// Check the exact separator and header (including its LF) at a known cut.
/// This checks syntax only; it does not establish where to cut the text.
pub fn has_picture_text_prefix(base: &str, suffix: &str, image_id: &str) -> bool {
    image_id.len() < suffix.len() && suffix.starts_with(&picture_text_prefix(base, image_id))
}

fn picture_text_prefix(base: &str, image_id: &str) -> String {
    let separator = if base.ends_with('\n') { "" } else { "\n" };
    format!("{separator}Text read from picture {image_id} (written by the app, not by the tool; not control IDs):\n")
}

fn escape_label(label: &str) -> Option<String> {
    let mut escaped = String::new();
    for c in label.chars() {
        match c {
            '\\' => escaped.push_str(r"\\"),
            '\u{0000}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '“'
            | '”'
            | '·'
            | '['
            | ']'
            | '{'
            | '}'
            | '"' => escaped.push_str(&format!("\\u{{{:04X}}}", u32::from(c))),
            _ => escaped.push(c),
        }
    }
    (escaped.chars().count() <= MAX_ESCAPED_LABEL_SCALARS).then_some(escaped)
}

#[cfg(test)]
mod tests {
    use super::{has_picture_text_prefix, render_picture_text_suffix, PictureTextRows};
    use crate::app_state::picture_text::{
        OutlinePass, Pass, PictureTextFacts, RawLine, RawLineGeometry, RawQuad, RawRect, TextPass,
    };

    const BASE: &str = "Notes\n";
    const IMAGE_ID: &str = "im1";
    const HEADER: &str =
        "Text read from picture im1 (written by the app, not by the tool; not control IDs):\n";
    const FOOTER: &str = "Some picture text was omitted.\n";
    const STATE_CAP: usize = 56 * 1024;

    fn line(label: impl Into<String>, y: u32) -> RawLine {
        RawLine {
            label: label.into(),
            geometry: RawLineGeometry::WindowsWords(vec![RawRect {
                x: 2.0,
                y: f64::from(y),
                width: 10.0,
                height: 2.0,
            }]),
        }
    }

    fn quad(left: f64, top: f64, right: f64, bottom: f64) -> RawQuad {
        let point = |x, y| (x / 256.0, 1.0 - y / 256.0);
        RawQuad {
            top_left: point(left, top),
            top_right: point(right, top),
            bottom_right: point(right, bottom),
            bottom_left: point(left, bottom),
        }
    }

    fn text_pass(lines: Vec<RawLine>) -> TextPass {
        TextPass {
            lines,
            offered_over_cap: false,
            oversized_labels_skipped: 0,
            text_angle_deg: None,
        }
    }

    fn rows_with(text: TextPass, outlines: OutlinePass) -> PictureTextRows {
        PictureTextRows::from_facts(
            PictureTextFacts {
                text: Pass::Completed(text),
                outlines,
            },
            256,
            256,
        )
    }

    fn rows(lines: Vec<RawLine>) -> PictureTextRows {
        rows_with(text_pass(lines), OutlinePass::NotRun)
    }

    fn assert_suffix(base: &str, rows: &PictureTextRows, expected: &str) {
        assert_eq!(
            render_picture_text_suffix(base, IMAGE_ID, rows).as_deref(),
            Some(expected)
        );
    }

    #[test]
    fn escapes_a_literal_backslash_differently_from_a_control() {
        let rows = rows(vec![line("Pay\nnow", 2), line(r"Pay\nnow", 1)]);
        assert_suffix(
            BASE,
            &rows,
            concat!(
                "Text read from picture im1 (written by the app, not by the tool; not control IDs):\n",
                r"r1 · “Pay\\nnow” · text",
                "\n",
                r"r2 · “Pay\u{000A}now” · text",
                "\n",
            ),
        );
    }

    #[test]
    fn escapes_every_delimiter_and_both_control_ranges() {
        let rows = rows(vec![
            line("\"{}[]“”·", 1),
            line("A\0\t\u{001f} \u{007f}\u{0080}\u{009f}Z", 2),
        ]);
        assert_suffix(
            BASE,
            &rows,
            concat!(
                "Text read from picture im1 (written by the app, not by the tool; not control IDs):\n",
                r"r1 · “\u{0022}\u{007B}\u{007D}\u{005B}\u{005D}\u{201C}\u{201D}\u{00B7}” · text",
                "\n",
                r"r2 · “A\u{0000}\u{0009}\u{001F} \u{007F}\u{0080}\u{009F}Z” · text",
                "\n",
            ),
        );
    }

    #[test]
    fn escapes_line_separators_and_all_listed_bidi_formatting() {
        let rows = rows(vec![
            line("x\u{2028}\u{2029}\u{061c}\u{200e}\u{200f}", 1),
            line(
                "x\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}",
                2,
            ),
        ]);
        assert_suffix(
            BASE,
            &rows,
            concat!(
                "Text read from picture im1 (written by the app, not by the tool; not control IDs):\n",
                r"r1 · “x\u{2028}\u{2029}\u{061C}\u{200E}\u{200F}” · text",
                "\n",
                r"r2 · “x\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}\u{2066}\u{2067}\u{2068}\u{2069}” · text",
                "\n",
            ),
        );
    }

    #[test]
    fn escaped_scalar_limit_keeps_100_and_drops_101_without_consuming_an_ordinal() {
        let kept = "界".repeat(92);
        let dropped = "界".repeat(93);
        let rows = rows(vec![
            line(format!("{kept}\n"), 1),
            line(format!("{dropped}\n"), 2),
            line("OK", 3),
        ]);
        assert_suffix(
            BASE,
            &rows,
            &format!("{HEADER}r1 · “{kept}\\u{{000A}}” · text\nr2 · “OK” · text\n{FOOTER}"),
        );
    }

    #[test]
    fn whitespace_only_is_not_an_omission_unless_it_exceeds_the_raw_cap() {
        let pass = |whitespace| {
            rows(vec![
                line("Save", 1),
                line(whitespace, 2),
                line("Cancel", 3),
            ])
        };
        let visible = format!("{HEADER}r1 · “Save” · text\nr2 · “Cancel” · text\n");
        assert_suffix(BASE, &pass(" \t\u{2003}\n".to_owned()), &visible);
        assert_suffix(BASE, &pass(" ".repeat(513)), &format!("{visible}{FOOTER}"));
    }

    #[test]
    fn pass_omission_flags_and_invalid_lines_add_the_footer() {
        let mut bad_word = line("Invalid", 2);
        bad_word.geometry = RawLineGeometry::WindowsWords(vec![]);
        let passes = [
            TextPass {
                offered_over_cap: true,
                ..text_pass(vec![line("Save", 1)])
            },
            TextPass {
                oversized_labels_skipped: 1,
                ..text_pass(vec![line("Save", 1)])
            },
            text_pass(vec![line("Save", 1), bad_word]),
        ];
        for pass in passes {
            assert_suffix(
                BASE,
                &rows_with(pass, OutlinePass::NotRun),
                &format!("{HEADER}r1 · “Save” · text\n{FOOTER}"),
            );
        }
    }

    #[test]
    fn a_nonfinite_angle_or_all_filtered_lines_render_nothing() {
        let angled = TextPass {
            text_angle_deg: Some(f64::NAN),
            ..text_pass(vec![line("Save", 1)])
        };
        for rows in [
            rows_with(angled, OutlinePass::NotRun),
            rows(vec![line(" \t", 1)]),
            rows(vec![line("x".repeat(101), 1)]),
        ] {
            assert!(render_picture_text_suffix(BASE, IMAGE_ID, &rows).is_none());
        }
    }

    #[test]
    fn corrected_windows_text_renders_as_an_observation_not_a_control_id() {
        let pass = TextPass {
            text_angle_deg: Some(3.3),
            ..text_pass(vec![
                line("Save copy", 40),
                line("Outside after rotation", 1),
            ])
        };
        assert_suffix(
            BASE,
            &rows_with(pass, OutlinePass::NotRun),
            concat!(
                "Text read from picture im1 (written by the app, not by the tool; not control IDs):\n",
                "r1 · “Save copy” · text\n",
                "Some picture text was omitted.\n",
            ),
        );
    }

    #[test]
    fn renders_one_line_per_observation_with_no_coordinates() {
        let pass = text_pass(vec![
            RawLine {
                label: "Cancel".into(),
                geometry: RawLineGeometry::MacQuad(quad(2.0, 20.0, 12.0, 24.0)),
            },
            RawLine {
                label: "Save copy".into(),
                geometry: RawLineGeometry::MacQuad(quad(2.0, 2.0, 12.0, 6.0)),
            },
        ]);
        let outlines = OutlinePass::Completed(vec![quad(0.0, 0.0, 16.0, 8.0)]);
        assert_suffix(
            BASE,
            &rows_with(pass, outlines),
            &format!("{HEADER}r1 · “Save copy” · text inside a rectangle\nr2 · “Cancel” · text\n"),
        );
    }

    #[test]
    fn outline_cap_and_outline_failure_do_not_mark_the_text_incomplete() {
        let mut outlines: Vec<_> = (0..128).map(|_| quad(0.0, 20.0, 16.0, 28.0)).collect();
        outlines.push(quad(0.0, 0.0, 16.0, 8.0));
        for outlines in [OutlinePass::Completed(outlines), OutlinePass::Failed] {
            let pass = text_pass(vec![RawLine {
                label: "Save".into(),
                geometry: RawLineGeometry::MacQuad(quad(2.0, 2.0, 12.0, 6.0)),
            }]);
            assert_suffix(
                BASE,
                &rows_with(pass, outlines),
                &format!("{HEADER}r1 · “Save” · text\n"),
            );
        }
    }

    #[test]
    fn after_sixteen_rows_only_a_further_unique_row_adds_the_footer() {
        let lines = || (1..=16).rev().map(|n| line(format!("Item {n}"), n));
        let duplicates = || [line("Item 16", 16), line("Item 1", 1)];
        let expected = (1..=16).fold(HEADER.to_owned(), |body, n| {
            body + &format!("r{n} · “Item {n}” · text\n")
        });
        assert_suffix(
            BASE,
            &rows(lines().chain(duplicates()).collect()),
            &expected,
        );
        assert_suffix(
            BASE,
            &rows(
                lines()
                    .chain(duplicates())
                    .chain([line("Item 17", 17)])
                    .collect(),
            ),
            &format!("{expected}{FOOTER}"),
        );
    }

    #[test]
    fn two_kibibyte_budget_counts_utf8_bytes_and_reserves_the_footer() {
        let wide = "界".repeat(98);
        let tail = "x".repeat(23);
        let lines = || {
            (1..=6)
                .map(|n| line(wide.clone(), n))
                .chain([line(tail.clone(), 7)])
        };
        let expected = (1..=6).fold(HEADER.to_owned(), |body, n| {
            body + &format!("r{n} · “{wide}” · text\n")
        }) + &format!("r7 · “{tail}” · text\n");
        let with_footer = format!("{expected}{FOOTER}");
        assert_eq!(with_footer.len(), 2048);
        assert_suffix(BASE, &rows(lines().collect()), &expected);
        assert_suffix(
            BASE,
            &rows(lines().chain([line("Extra", 8)]).collect()),
            &with_footer,
        );
    }

    fn decorated_base(bytes: usize) -> String {
        let decorations = concat!(
            "Résumé is in the background, so none of its windows has keyboard focus; buttons ",
            "that act on a window, such as Send or Save, can read as disabled until Résumé ",
            "is the active app.\n",
            "Accessibility content incomplete: a window or web area exposes only an empty shell; ",
            "it may still be loading. Read again.\n",
        );
        "x".repeat(bytes - decorations.len() - 1) + "\n" + decorations
    }

    #[test]
    fn base_at_or_over_the_state_cap_keeps_all_existing_bytes() {
        let rows = rows(vec![line("Save", 1)]);
        for bytes in [STATE_CAP, STATE_CAP + 1] {
            let base = decorated_base(bytes);
            let suffix = render_picture_text_suffix(&base, IMAGE_ID, &rows);
            assert!(suffix.is_none());
            assert_eq!(base.clone() + suffix.as_deref().unwrap_or(""), base);
        }
    }

    #[test]
    fn decorated_base_has_an_exact_fit_and_reserves_the_footer_even_without_omissions() {
        let expected = format!("{HEADER}r1 · “Save” · text\n");
        let rows = rows(vec![line("Save", 1)]);
        let base_len = STATE_CAP - expected.len() - FOOTER.len();
        assert_suffix(&decorated_base(base_len), &rows, &expected);
        assert!(
            render_picture_text_suffix(&decorated_base(base_len + 1), IMAGE_ID, &rows).is_none()
        );

        let pass = TextPass {
            offered_over_cap: true,
            ..text_pass(vec![line("Save", 1)])
        };
        let base_without_lf = decorated_base(base_len);
        let base_without_lf = base_without_lf.trim_end_matches('\n');
        let expected_with_footer = format!("\n{expected}{FOOTER}");
        assert_eq!(
            base_without_lf.len() + expected_with_footer.len(),
            STATE_CAP
        );
        assert_suffix(
            base_without_lf,
            &rows_with(pass, OutlinePass::NotRun),
            &expected_with_footer,
        );
    }

    #[test]
    fn state_budget_stops_at_first_overflow_even_if_a_later_row_is_shorter() {
        let rows = rows(vec![
            line("Save", 1),
            line("An observation that will not fit", 2),
            line("OK", 3),
        ]);
        let first = format!("{HEADER}r1 · “Save” · text\n");
        let would_fit = "r2 · “OK” · text\n";
        let base = decorated_base(STATE_CAP - first.len() - would_fit.len() - FOOTER.len());
        assert_suffix(&base, &rows, &format!("{first}{FOOTER}"));
    }

    #[test]
    fn replay_prefix_check_requires_the_exact_header_at_the_supplied_cut() {
        let expected = format!("{HEADER}r1 · “Save” · text\n");
        let leading_lf = format!("\n{expected}");
        assert!(has_picture_text_prefix(BASE, &expected, IMAGE_ID));
        assert!(has_picture_text_prefix("Notes", &leading_lf, IMAGE_ID));
        assert!(!has_picture_text_prefix(BASE, &expected, "im2"));
        assert!(!has_picture_text_prefix(BASE, &expected, "im"));
        assert!(!has_picture_text_prefix(BASE, &leading_lf, IMAGE_ID));
        assert!(!has_picture_text_prefix("Notes", &expected, IMAGE_ID));
        assert!(!has_picture_text_prefix(
            BASE,
            &format!("Other text\n{expected}"),
            IMAGE_ID,
        ));
        assert!(!has_picture_text_prefix(
            BASE,
            HEADER.trim_end_matches('\n'),
            IMAGE_ID,
        ));
    }
}
