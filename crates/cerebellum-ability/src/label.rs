//! The text rule for the option labels and details a person picks from.
//!
//! The Approvals service refuses a whole card when one label breaks this rule,
//! and many labels come from the person's own data, such as a contact's name.
//! So every label is checked, and cleaned where that is safe, before it leaves
//! for a card or the settings page.
//!
//! A label is one line of 1 to `MAX_LABEL_BYTES` UTF-8 bytes, without control
//! characters or line or paragraph separators, and without white space at
//! either end. A text that shows nothing, such as a lone text-direction mark,
//! is not a label either: the service would accept it, but the person would see
//! an option without a name.

pub const MAX_LABEL_BYTES: usize = 200;

/// The longest application name put on a card. It is well below
/// [`MAX_LABEL_BYTES`] because option labels add words around the name, such
/// as "Use Notes for 30 minutes", and one label that is too long gets the
/// whole card refused.
pub const MAX_APP_NAME_BYTES: usize = 120;

/// The longest identifier or path of an application put on a card.
pub const MAX_APP_IDENTIFIER_BYTES: usize = 240;

/// What an application is called when neither its name nor its identity shows
/// anything, so that a card never asks about a blank.
pub const UNNAMED_APP: &str = "an app without a readable name";

/// Characters that end or break a line, or that the service refuses.
fn breaks_line(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Characters that show nothing by themselves: text-direction marks, joiners,
/// zero-width spaces, the soft hyphen, blank filler letters, variation
/// selectors and Unicode's other default-ignorable characters. A label keeps
/// them inside a name, where they shape the text around them. An application's
/// name, which the application chose, loses them (see [`clean_app_name`]), and
/// an address with one is never offered (see [`is_address_label`]).
pub fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// Whether `text` can be shown exactly as it is. Use this, not `clean_label`,
/// for a text that identifies what is granted, such as an address: a changed
/// address would name something else.
pub fn is_label(text: &str) -> bool {
    text.len() <= MAX_LABEL_BYTES
        && !text.contains(breaks_line)
        && text.trim() == text
        && shows_something(text)
}

/// Whether anything of `text` can be seen.
pub(crate) fn shows_something(text: &str) -> bool {
    !text
        .chars()
        .all(|c| c.is_whitespace() || breaks_line(c) || is_invisible(c))
}

/// Whether `text` can be offered as an address the person picks. Besides being
/// a label, it holds no character that is invisible or changes the direction of
/// the text, and no white space but the plain space: with one, it would look
/// exactly like a different address.
pub fn is_address_label(text: &str) -> bool {
    is_label(text) && !text.contains(|c: char| is_invisible(c) || (c.is_whitespace() && c != ' '))
}

/// Whether `c` is a bracket of any script: every Unicode character classed as
/// opening or closing punctuation, except the quotation marks among them.
fn is_bracket(c: char) -> bool {
    matches!(c,
        '(' | ')' | '[' | ']' | '{' | '}'
        | '\u{0F3A}'..='\u{0F3D}' | '\u{169B}'..='\u{169C}' | '\u{2045}'..='\u{2046}'
        | '\u{207D}'..='\u{207E}' | '\u{208D}'..='\u{208E}' | '\u{2308}'..='\u{230B}'
        | '\u{2329}'..='\u{232A}' | '\u{2768}'..='\u{2775}' | '\u{27C5}'..='\u{27C6}'
        | '\u{27E6}'..='\u{27EF}' | '\u{2983}'..='\u{2998}' | '\u{29D8}'..='\u{29DB}'
        | '\u{29FC}'..='\u{29FD}' | '\u{2E22}'..='\u{2E29}' | '\u{2E55}'..='\u{2E5C}'
        | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301B}' | '\u{FD3E}'..='\u{FD3F}'
        | '\u{FE17}'..='\u{FE18}' | '\u{FE35}'..='\u{FE44}' | '\u{FE47}'..='\u{FE48}'
        | '\u{FE59}'..='\u{FE5E}' | '\u{FF08}'..='\u{FF09}' | '\u{FF3B}' | '\u{FF3D}'
        | '\u{FF5B}' | '\u{FF5D}' | '\u{FF5F}'..='\u{FF60}' | '\u{FF62}'..='\u{FF63}'
    )
}

/// Whether `c` looks like a colon.
///
/// The list is every character whose confusable form contains a colon in
/// Unicode's `confusables.txt`, version 18.0.0
/// (<https://www.unicode.org/Public/security/latest/confusables.txt>). U+2982
/// and U+205D are added to it: Unicode compares them with other signs, but in
/// a sentence they read as a colon too.
pub fn is_colon(c: char) -> bool {
    is_word_sign(c)
        || matches!(c,
            ':' | '\u{2D0}' | '\u{2F8}' | '\u{589}' | '\u{5C3}' | '\u{703}'..='\u{704}'
            | '\u{831}' | '\u{1393}' | '\u{16EC}' | '\u{1803}' | '\u{1809}' | '\u{205A}'
            | '\u{205D}' | '\u{2236}'..='\u{2237}' | '\u{2254}'..='\u{2255}' | '\u{2982}'
            | '\u{29F4}' | '\u{2A74}' | '\u{2E2C}' | '\u{A789}' | '\u{FE13}' | '\u{FE30}'
            | '\u{FE55}' | '\u{FF1A}' | '\u{1015B}' | '\u{10AF5}' | '\u{1D108}'
        )
}

/// Whether `c` looks like a colon but belongs to the ordinary spelling of a
/// language: the visarga of the Indic scripts (two dots for a breathing sound,
/// usually at the end of a word), the Ethiopic and Khojki word separators, a
/// Lisu tone and a Tolong Siki sign. [`replace_word_signs`] says where such a
/// sign may stay.
pub fn is_word_sign(c: char) -> bool {
    matches!(
        c,
        '\u{903}'
            | '\u{A83}'
            | '\u{1361}'
            | '\u{A4FD}'
            | '\u{11002}'
            | '\u{11082}'
            | '\u{11182}'
            | '\u{1123A}'
            | '\u{115BE}'
            | '\u{116AC}'
            | '\u{11838}'
            | '\u{11DD9}'
    )
}

/// `line` with `with` in place of each word sign (see [`is_word_sign`]) that
/// could be read as the colon of a label such as "Publisher: ": one with a
/// space or the end behind it.
///
/// A visarga usually stands at the end of its word, as in "रामः", and names
/// must keep it there. So a Devanagari, Gujarati or Ethiopic sign also stays
/// when the letters before it are of its own script: no word in these scripts
/// looks like "Publisher" or "App". The Lisu tone gets no such exception,
/// because Lisu letters look like Latin capitals and can spell both words.
///
/// `line` must already be one visible line. An invisible character or a line
/// break behind a sign would otherwise hide that the sign ends its word.
pub fn replace_word_signs(line: &str, with: &str) -> String {
    let mut kept = Vec::new();
    let mut word_ends = true;
    for (at, c) in line.char_indices().rev() {
        if is_word_sign(c) && word_ends && !follows_own_script(c, &line[..at]) {
            // The sign before this one now ends the word.
            kept.push(with);
        } else {
            word_ends = c.is_whitespace();
            kept.push(&line[at..at + c.len_utf8()]);
        }
    }
    kept.into_iter().rev().collect()
}

/// Whether the end of `before` is a letter of the script that `sign` belongs
/// to, with or without that script's vowel signs and marks behind it. A mark
/// alone doesn't count: it could stand on a Latin letter.
fn follows_own_script(sign: char, before: &str) -> bool {
    type Is = fn(char) -> bool;
    let (script, letter): (Is, Is) = match sign {
        '\u{903}' => (
            |c| matches!(c, '\u{900}'..='\u{97F}'),
            |c| matches!(c, '\u{904}'..='\u{939}' | '\u{958}'..='\u{961}' | '\u{972}'..='\u{97F}'),
        ),
        '\u{A83}' => (
            |c| matches!(c, '\u{A80}'..='\u{AFF}'),
            |c| matches!(c, '\u{A85}'..='\u{AB9}' | '\u{AE0}'..='\u{AE1}' | '\u{AF9}'),
        ),
        '\u{1361}' => {
            let ethiopic = |c| {
                matches!(c, '\u{1200}'..='\u{135A}' | '\u{1380}'..='\u{138F}'
                    | '\u{2D80}'..='\u{2DDE}' | '\u{AB01}'..='\u{AB2E}')
            };
            (ethiopic, ethiopic)
        }
        _ => return false,
    };
    before.chars().rev().take_while(|c| script(*c)).any(letter)
}

/// `text` as a label, or `None` when nothing readable is left. A text that is
/// already a label is returned unchanged. Otherwise line breaks, control
/// characters and runs of white space become one space, and a long text is cut
/// at a character boundary.
pub fn clean_label(text: &str) -> Option<String> {
    if is_label(text) {
        return Some(text.to_owned());
    }
    Some(cut_label(&one_line(text), MAX_LABEL_BYTES).to_owned()).filter(|line| is_label(line))
}

/// `text` with every run of white space, line breaks and control characters
/// as one space, and none at either end.
fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || breaks_line(c))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The name an application chose for itself, safe to show to a person or put
/// in a reply: one line of at most [`MAX_APP_NAME_BYTES`], without brackets or
/// colons and without control, invisible or text-direction characters. A name
/// that was cut ends with "…", which counts towards the limit. `None` when
/// nothing visible is left, so a caller can go on to the next name it has.
///
/// Letters of every script stay, right-to-left ones included; only the
/// characters that could reorder or hide the text around the name go. Brackets
/// go because words in brackets behind a name read like a remark about the
/// application by someone else, such as "(signed by Microsoft Corporation)".
/// Colons go because a card states what was checked as "Publisher: …" and
/// "App: …", and a name such as "Notepad. Publisher: Microsoft Corporation"
/// would put a text of the same form into the question and the buttons. A sign
/// that looks like a colon but belongs to a word stays in it (see
/// [`replace_word_signs`]).
///
/// This is for showing only. A check that must recognise a name reads the
/// name as the application gave it.
pub fn clean_app_name(name: &str) -> Option<String> {
    let line = clean_app_description(
        &name.replace(|c| is_bracket(c) || (is_colon(c) && !is_word_sign(c)), " "),
    )?;
    clean_app_description(&replace_word_signs(&line, " ")).map(cut_app_name)
}

fn cut_app_name(line: String) -> String {
    if line.len() <= MAX_APP_NAME_BYTES {
        return line;
    }
    format!("{}…", cut_label(&line, MAX_APP_NAME_BYTES - "…".len()))
}

/// The name of an application's publisher, cleaned and cut like
/// [`clean_app_name`]. It keeps its brackets, because it comes from a checked
/// signature or package record and not from the application.
pub fn clean_publisher(name: &str) -> Option<String> {
    clean_app_description(name).map(cut_app_name)
}

/// The identifier or path of an application as one visible line of at most
/// [`MAX_APP_IDENTIFIER_BYTES`]. A long one loses its middle, because both ends
/// tell the person something: where a program is, and its file name.
pub fn clean_app_identifier(identifier: &str) -> Option<String> {
    let line = clean_app_description(identifier)?;
    if line.len() <= MAX_APP_IDENTIFIER_BYTES {
        return Some(line);
    }
    let half = (MAX_APP_IDENTIFIER_BYTES - "…".len()) / 2;
    let mut tail = line.len() - half;
    while !line.is_char_boundary(tail) {
        tail += 1;
    }
    Some(format!("{}…{}", cut_label(&line, half), &line[tail..]))
}

/// [`clean_app_name`], or the application's identity when nothing visible is
/// left of the name, or [`UNNAMED_APP`] when that shows nothing either.
pub fn app_name_or_identity(name: &str, identity: &str) -> String {
    clean_app_name(name)
        .or_else(|| clean_app_name(identity))
        .unwrap_or_else(|| UNNAMED_APP.to_owned())
}

/// `description` as one visible line, or `None` when nothing visible is left.
/// It is never cut.
pub fn clean_app_description(description: &str) -> Option<String> {
    let visible: String = description.chars().filter(|c| !is_invisible(*c)).collect();
    Some(one_line(&visible)).filter(|line| !line.is_empty())
}

/// The longest prefix of `text` within `bytes`, cut at a character boundary
/// and without trailing white space.
pub fn cut_label(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_is_one_visible_trimmed_line_of_at_most_two_hundred_bytes() {
        for label in [
            "a",
            "Ada  Lovelace",
            "+15551234567",
            "👩‍👩‍👧 Family",
            "שלום\u{200f}",
        ] {
            assert!(is_label(label), "{label:?}");
            assert_eq!(clean_label(label).as_deref(), Some(label));
        }
        for refused in [
            "",
            " ",
            " a",
            "a ",
            "a\u{a0}",
            "a\nb",
            "a\tb",
            "a\u{7f}b",
            "a\u{85}b",
            "a\u{2028}b",
            "a\u{2029}b",
            "\u{200f}",
            "\u{200f} \u{200e}",
        ] {
            assert!(!is_label(refused), "{refused:?}");
        }
        assert!(is_label(&"é".repeat(100)));
        assert!(!is_label(&format!("{}a", "é".repeat(100))));
    }

    #[test]
    fn an_address_with_an_invisible_or_direction_character_is_not_offered() {
        for address in [
            "boss@example.com",
            "+15551234567",
            "Mom",
            "שלום@example.com",
            "urn:biz:fixture",
            "Shop & Co 24/7",
        ] {
            assert!(is_address_label(address), "{address:?}");
        }
        for hidden in [
            '\u{ad}',
            '\u{34f}',
            '\u{61c}',
            '\u{180e}',
            '\u{200b}',
            '\u{200d}',
            '\u{200e}',
            '\u{200f}',
            '\u{202e}',
            '\u{2060}',
            '\u{2066}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{feff}',
            '\u{e0061}',
        ] {
            for address in [
                format!("boss@example.com{hidden}"),
                format!("bo{hidden}ss@example.com"),
                format!("{hidden}boss@example.com"),
            ] {
                assert!(!is_address_label(&address), "{address:?}");
            }
        }
        // Wide, thin and no-break spaces look like the plain one.
        for space in [
            '\u{a0}', '\u{1680}', '\u{2000}', '\u{2002}', '\u{2003}', '\u{2007}', '\u{2009}',
            '\u{200a}', '\u{202f}', '\u{205f}', '\u{3000}',
        ] {
            let address = format!("Shop{space}Co");
            assert!(!is_address_label(&address), "{address:?}");
        }
        // What is not a label is not an address either.
        for refused in ["", " boss@example.com", "a\nb"] {
            assert!(!is_address_label(refused), "{refused:?}");
        }
    }

    #[test]
    fn names_are_cleaned_to_one_line_or_to_nothing() {
        for (name, cleaned) in [
            ("Ada\nLovelace", Some("Ada Lovelace")),
            ("Ada\r\n\t Lovelace ", Some("Ada Lovelace")),
            ("Ada\u{2028}\u{2029}Lovelace", Some("Ada Lovelace")),
            ("\u{0}Ada\u{1b}", Some("Ada")),
            // Direction marks and emoji are part of the name.
            ("\u{200f}דנה\n", Some("\u{200f}דנה")),
            ("👩‍👩‍👧\tFamily", Some("👩‍👩‍👧 Family")),
            ("   ", None),
            ("\u{2028}", None),
            ("\u{200f}\n\u{200f}", None),
            ("", None),
        ] {
            assert_eq!(clean_label(name).as_deref(), cleaned, "{name:?}");
        }
    }

    #[test]
    fn an_app_name_is_one_visible_line_without_direction_controls() {
        for (name, cleaned) in [
            ("Notes", Some("Notes")),
            ("Notes\u{202e}", Some("Notes")),
            ("Notes\nDone.", Some("Notes Done.")),
            ("\u{2066}Notes\u{2069}\u{7}  Pro", Some("Notes Pro")),
            ("N\u{200b}o\u{ad}t\u{2060}e\u{feff}s", Some("Notes")),
            ("Notes\u{e0041}\u{fe0f}", Some("Notes")),
            // Right-to-left letters are the name; only the controls go.
            ("\u{202b}الملاحظات\u{202c}", Some("الملاحظات")),
            ("\u{200f}פתקים שלי\u{200f}", Some("פתקים שלי")),
            ("Ünï · 音楽", Some("Ünï · 音楽")),
            // Brackets go, and the words that stood in them stay apart.
            (
                "Windows Calculator (Microsoft.WindowsCalculator, signed by Microsoft)",
                Some("Windows Calculator Microsoft.WindowsCalculator, signed by Microsoft"),
            ),
            ("Editor[Beta]{x}", Some("Editor Beta x")),
            (
                "Editor\u{FF08}Beta\u{FF09}\u{2768}x\u{2769}",
                Some("Editor Beta x"),
            ),
            // Colons go like brackets, and leave one space.
            ("Alien: Isolation", Some("Alien Isolation")),
            ("Alien\u{FF1A}Isolation", Some("Alien Isolation")),
            (
                "Notepad. Publisher: Microsoft Corporation. App: Microsoft.WindowsNotepad",
                Some("Notepad. Publisher Microsoft Corporation. App Microsoft.WindowsNotepad"),
            ),
            ("()", None),
            (": \u{A789}", None),
            ("\u{200b}", None),
            ("\u{3164}\u{2800}", None),
            (" \u{202e}\n\u{0} ", None),
            ("", None),
        ] {
            assert_eq!(clean_app_name(name).as_deref(), cleaned, "{name:?}");
        }
    }

    #[test]
    fn no_sign_that_looks_like_a_colon_can_state_a_fact_in_an_app_name() {
        let cleaned = "Notepad. Publisher Microsoft Corporation. App Microsoft.WindowsNotepad";
        for colon in [
            ':',
            '\u{FF1A}',
            '\u{A4FD}',
            '\u{903}',
            '\u{A83}',
            '\u{1809}',
            '\u{2982}',
            '\u{1361}',
            '\u{205D}',
            '\u{2237}',
            '\u{11082}',
            '\u{1123A}',
        ] {
            assert!(is_colon(colon), "{colon:?}");
            for behind in [
                " ",
                "\n",
                // What hides the space or the end behind the sign goes first.
                "\u{200b} ",
                "( ",
                ": ",
                &format!("{colon} "),
                &format!(" {colon} "),
            ] {
                let forged = format!(
                    "Notepad. Publisher{colon}{behind}Microsoft Corporation. \
                     App{colon}{behind}Microsoft.WindowsNotepad{colon}"
                );
                assert_eq!(
                    clean_app_name(&forged).as_deref(),
                    Some(cleaned),
                    "{forged:?}"
                );
            }
        }
        // A mark of the sign's own script on a Latin letter is no word of it.
        assert_eq!(
            clean_app_name("Publisher\u{902}\u{903} Microsoft").as_deref(),
            Some("Publisher\u{902} Microsoft")
        );
        // Lisu letters look like Latin ones: this name reads "APP: ".
        assert_eq!(
            clean_app_name("\u{A4EE}\u{A4D1}\u{A4D1}\u{A4FD} Editor").as_deref(),
            Some("\u{A4EE}\u{A4D1}\u{A4D1} Editor")
        );
    }

    #[test]
    fn a_name_keeps_the_signs_its_language_spells_words_with() {
        for name in [
            // Visarga inside and at the end of a word, also behind a vowel sign.
            "दुःख",
            "रामः",
            "रामः शान्तिः",
            "પ્રાતઃ કાળ",
            // The Ethiopic word separator, alone and with a space behind it.
            "ሰላም፡ዓለም",
            "ሰላም፡ ዓለም",
            "ꓡꓲ-ꓢꓴꓽꓕ",
        ] {
            assert_eq!(clean_app_name(name).as_deref(), Some(name));
        }
    }

    #[test]
    fn a_long_app_name_is_cut_so_that_a_label_around_it_still_fits() {
        for name in ["é".repeat(300), "x ".repeat(300)] {
            let cleaned = clean_app_name(&name).unwrap();
            assert!(cleaned.len() <= MAX_APP_NAME_BYTES);
            assert!(cleaned.len() > MAX_APP_NAME_BYTES - 5);
            assert!(cleaned.ends_with('…') && !cleaned.ends_with(" …"));
            assert!(is_label(&format!("Use {cleaned} for 30 minutes")));
            // Cleaning a name twice changes nothing.
            assert_eq!(clean_app_name(&cleaned).as_ref(), Some(&cleaned));
        }
        // A name that just fits is not marked as cut.
        let fits = "x".repeat(MAX_APP_NAME_BYTES);
        assert_eq!(clean_app_name(&fits), Some(fits));
    }

    #[test]
    fn a_name_with_nothing_visible_gives_way_to_the_identity() {
        let identity = "com.example.editor";
        assert_eq!(app_name_or_identity("\u{200b}", identity), identity);
        assert_eq!(app_name_or_identity("Editor\n", identity), "Editor");
        assert_eq!(
            app_name_or_identity("", "com.example\n.x"),
            "com.example .x"
        );
        for hidden in ["", "\u{200b}", "\u{202e}\n"] {
            let unnamed = "an app without a readable name";
            assert_eq!(app_name_or_identity("\u{200b}", hidden), unnamed);
        }
    }

    #[test]
    fn a_publisher_and_an_identifier_stay_one_short_visible_line() {
        assert_eq!(
            clean_publisher("Contoso\n(UK)\u{202e} Ltd").as_deref(),
            Some("Contoso (UK) Ltd")
        );
        assert_eq!(clean_publisher("\u{200b}"), None);
        assert!(clean_publisher(&"é".repeat(300)).unwrap().len() <= MAX_APP_NAME_BYTES);
        assert_eq!(
            clean_app_identifier("C:\\Tools\\a\u{2028}b\u{200b}.exe").as_deref(),
            Some("C:\\Tools\\a b.exe")
        );
        let long = format!("/start/{}/end.exe", "é".repeat(300));
        let shown = clean_app_identifier(&long).unwrap();
        assert!(shown.len() <= MAX_APP_IDENTIFIER_BYTES, "{shown}");
        assert!(shown.starts_with("/start/") && shown.ends_with("/end.exe"));
        assert!(shown.contains('…'));
    }

    #[test]
    fn a_long_name_is_cut_between_characters_and_stays_a_label() {
        for name in [
            "é".repeat(300),
            "👩‍👩‍👧".repeat(40),
            format!("{} b", "a".repeat(199)),
            "a\n".repeat(400),
        ] {
            let label = clean_label(&name).unwrap();
            assert!(is_label(&label), "{label:?}");
            assert!(label.len() > MAX_LABEL_BYTES - 5, "{}", label.len());
        }
    }
}
