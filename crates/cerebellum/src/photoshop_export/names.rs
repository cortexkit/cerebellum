//! The file name of an exported picture.
//!
//! The text comes from outside: a caller asks for a name, or the document in
//! Photoshop has one. The rules are the same on every system, so a picture
//! keeps its name when it is moved to a Windows disk.

// Only the export command uses these names, and only macOS builds have it.
#![cfg_attr(not(test), allow(dead_code))]

use cerebellum_ability::{app_command::PhotoshopFormat, package::is_text_control};
use icu_normalizer::ComposingNormalizerBorrowed;

const MAX_STEM_CHARS: usize = 100;
/// Leaves room for the longest number and ending, " 99.png", in the 255 bytes
/// that file systems allow for one name.
const MAX_STEM_BYTES: usize = 248;
const LAST_COPY: u8 = 99;
const EMPTY_STEM: &str = "Export";

/// Endings that name a picture or document format. Only these are cut from a
/// document's name: in "cover v1.2" the dot belongs to the name.
const DOCUMENT_ENDINGS: [&str; 20] = [
    "psd", "psb", "psdt", "pdd", "tif", "tiff", "png", "jpg", "jpeg", "gif", "bmp", "webp", "heic",
    "pdf", "eps", "ai", "tga", "exr", "hdr", "dng",
];

/// The text a file name is made from.
#[derive(Clone, Copy)]
pub(super) enum NameSource<'a> {
    /// The `name` a caller passed. The command's decoder has already refused
    /// separators and picture endings in it.
    Requested(&'a str),
    /// The document's own name, which may end in its format.
    Document(&'a str),
}

/// The file names to try for one picture, in order: the plain name, then the
/// same name with " 2" to " 99" for when the earlier ones are taken.
pub(super) fn picture_file_names(
    source: NameSource<'_>,
    format: PhotoshopFormat,
) -> impl Iterator<Item = String> {
    let stem = match source {
        NameSource::Requested(name) => clean_stem(name),
        NameSource::Document(name) => clean_stem(without_document_ending(name)),
    };
    let ending = match format {
        PhotoshopFormat::Png => "png",
        PhotoshopFormat::Jpeg { .. } => "jpg",
    };
    (1..=LAST_COPY).map(move |copy| match copy {
        1 => format!("{stem}.{ending}"),
        _ => format!("{stem} {copy}.{ending}"),
    })
}

fn without_document_ending(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ending))
            if DOCUMENT_ENDINGS
                .iter()
                .any(|known| ending.eq_ignore_ascii_case(known)) =>
        {
            stem
        }
        _ => name,
    }
}

fn clean_stem(text: &str) -> String {
    let mut stem: String = ComposingNormalizerBorrowed::new_nfc()
        .normalize(text)
        .chars()
        .filter(|&c| !is_removed(c))
        .map(|c| if is_forbidden(c) { '-' } else { c })
        .collect();
    // One step can undo another: a cut can leave a space at the end, and the
    // prefix of a reserved name can make the text too long again.
    loop {
        let trimmed = stem.trim_matches(|c: char| c.is_whitespace() || c == '.');
        let cut = cut_stem(trimmed);
        let next = if is_reserved_on_windows(cut) {
            format!("_{cut}")
        } else {
            cut.to_owned()
        };
        if next == stem {
            break;
        }
        stem = next;
    }
    if stem.is_empty() {
        return EMPTY_STEM.to_owned();
    }
    stem
}

/// Unicode's control characters (category Cc), its invisible format characters
/// (Cf), and its one line separator (Zl) and one paragraph separator (Zp).
fn is_removed(c: char) -> bool {
    is_text_control(c) || matches!(c, '\u{2028}' | '\u{2029}')
}

fn is_forbidden(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

/// The longest beginning of `text` within both limits, in whole characters.
fn cut_stem(text: &str) -> &str {
    let end = text
        .char_indices()
        .take(MAX_STEM_CHARS)
        .map(|(start, c)| start + c.len_utf8())
        .take_while(|&end| end <= MAX_STEM_BYTES)
        .last()
        .unwrap_or(0);
    &text[..end]
}

/// Windows opens a device instead of a file for these names, also when an
/// ending follows.
fn is_reserved_on_windows(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem).to_ascii_uppercase();
    match base.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => base
            .strip_prefix("COM")
            .or_else(|| base.strip_prefix("LPT"))
            .is_some_and(|port| matches!(port.as_bytes(), [b'1'..=b'9'])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: PhotoshopFormat = PhotoshopFormat::Png;
    const JPEG: PhotoshopFormat = PhotoshopFormat::Jpeg { quality: 80 };

    fn requested(name: &str) -> String {
        picture_file_names(NameSource::Requested(name), PNG)
            .next()
            .unwrap()
    }

    fn document(name: &str) -> String {
        picture_file_names(NameSource::Document(name), PNG)
            .next()
            .unwrap()
    }

    #[test]
    fn a_document_name_loses_one_known_ending_and_is_cleaned() {
        for (name, file) in [
            ("cover.psd", "cover.png"),
            ("cover v1.2", "cover v1.2.png"),
            ("a/b: c?.psd", "a-b- c-.png"),
            ("CON.txt", "_CON.txt.png"),
            ("cover.PsD", "cover.png"),
            ("cover.psd.tif", "cover.psd.png"),
            ("cover.svg", "cover.svg.png"),
            ("psd", "psd.png"),
            (".psd", "Export.png"),
            ("Untitled-1", "Untitled-1.png"),
        ] {
            assert_eq!(document(name), file, "{name:?}");
        }
    }

    #[test]
    fn every_listed_document_ending_is_cut_in_any_case() {
        for ending in [
            "psd", "psb", "psdt", "pdd", "tif", "tiff", "png", "jpg", "jpeg", "gif", "bmp", "webp",
            "heic", "pdf", "eps", "ai", "tga", "exr", "hdr", "dng",
        ] {
            assert_eq!(document(&format!("cover.{ending}")), "cover.png");
            let upper = ending.to_uppercase();
            assert_eq!(document(&format!("cover.{upper}")), "cover.png");
        }
    }

    #[test]
    fn a_requested_name_is_cleaned_and_keeps_its_own_dots() {
        for (name, file) in [
            ("a.b", "a.b.png"),
            ("cover?", "cover-.png"),
            ("cover.", "cover.png"),
            ("CON", "_CON.png"),
            ("", "Export.png"),
            ("   ", "Export.png"),
            ("\u{a0}\u{3000}", "Export.png"),
            ("\u{200b}\u{202e}\u{2028}\u{feff}", "Export.png"),
            (" . .. ", "Export.png"),
            // Only a document's name loses its format.
            ("cover.psd", "cover.psd.png"),
            ("<>:\"/\\|?*", "---------.png"),
            (" .cover . ", "cover.png"),
        ] {
            assert_eq!(requested(name), file, "{name:?}");
        }
    }

    #[test]
    fn letters_are_composed() {
        assert_eq!(requested("Cafe\u{301}"), "Caf\u{e9}.png");
        assert_eq!(document("u\u{308}ber.psd"), "\u{fc}ber.png");
        // Hangul is composed by a formula, not from the table of pairs.
        assert_eq!(requested("\u{1112}\u{1161}\u{11ab}"), "\u{d55c}.png");
        // Compatibility forms are different letters and stay.
        assert_eq!(requested("\u{fb01}le"), "\u{fb01}le.png");
        // Composing comes before the limit of 100 characters.
        assert_eq!(
            requested(&"e\u{301}".repeat(100)),
            format!("{}.png", "\u{e9}".repeat(100))
        );
    }

    #[test]
    fn control_and_invisible_characters_are_removed_not_replaced() {
        for hidden in [
            '\0',
            '\n',
            '\t',
            '\u{7f}',
            '\u{85}',
            '\u{ad}',
            '\u{61c}',
            '\u{200b}',
            '\u{200d}',
            '\u{202e}',
            '\u{2028}',
            '\u{2029}',
            '\u{2066}',
            '\u{feff}',
            '\u{e0061}',
        ] {
            assert_eq!(requested(&format!("a{hidden}b")), "ab.png", "{hidden:?}");
        }
    }

    #[test]
    fn a_long_name_is_cut_in_whole_characters() {
        assert_eq!(
            requested(&"a".repeat(101)),
            format!("{}.png", "a".repeat(100))
        );
        assert_eq!(
            requested(&"\u{1f3a8}".repeat(100)),
            format!("{}.png", "\u{1f3a8}".repeat(62))
        );
        // The byte limit falls inside the 83rd letter of three bytes.
        assert_eq!(
            requested(&"\u{97f3}".repeat(100)),
            format!("{}.png", "\u{97f3}".repeat(82))
        );
    }

    #[test]
    fn reserved_windows_names_get_a_prefix() {
        let ports = ["COM", "LPT"]
            .iter()
            .flat_map(|port| (1..=9).map(move |number| format!("{port}{number}")));
        for name in ["CON", "PRN", "AUX", "NUL"]
            .map(str::to_owned)
            .into_iter()
            .chain(ports)
        {
            assert_eq!(requested(&name), format!("_{name}.png"));
            let lower = name.to_lowercase();
            assert_eq!(requested(&lower), format!("_{lower}.png"));
            assert_eq!(
                requested(&format!("{name}.a.b")),
                format!("_{name}.a.b.png")
            );
        }
        for name in ["COM", "COM0", "COM10", "LPT", "CONSOLE", "a.CON", "_CON"] {
            assert_eq!(requested(name), format!("{name}.png"));
        }
        assert_eq!(document("nul.psd"), "_nul.png");
    }

    #[test]
    fn the_last_steps_repeat_until_the_name_is_stable() {
        // Trimming uncovers the reserved name.
        assert_eq!(requested(" .CON. "), "_CON.png");
        // The cut leaves a space and a dot at the end.
        assert_eq!(
            requested(&format!("{} .b", "a".repeat(98))),
            format!("{}.png", "a".repeat(98))
        );
        // The prefix makes 101 characters. The second cut then ends in a dot.
        assert_eq!(
            requested(&format!("CON.{}.b", "a".repeat(94))),
            format!("_CON.{}.png", "a".repeat(94))
        );
    }

    #[test]
    fn a_clash_is_numbered_from_two_to_ninety_nine() {
        let names: Vec<_> = picture_file_names(NameSource::Document("cover.psd"), PNG).collect();
        assert_eq!(names.len(), 99);
        assert_eq!(names[0], "cover.png");
        assert_eq!(names[1], "cover 2.png");
        assert_eq!(names[98], "cover 99.png");

        let names: Vec<_> = picture_file_names(NameSource::Requested("cover"), JPEG).collect();
        assert_eq!(names[0], "cover.jpg");
        assert_eq!(names[98], "cover 99.jpg");
    }

    #[test]
    fn the_longest_numbered_name_fits_into_255_bytes() {
        let longest = picture_file_names(NameSource::Requested(&"\u{1f3a8}".repeat(100)), PNG)
            .map(|name| name.len())
            .max();
        assert_eq!(longest, Some(255));
    }
}
