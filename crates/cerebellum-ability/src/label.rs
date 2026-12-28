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

mod marks;

use sha2::{Digest, Sha256};

pub use marks::without_stray_marks;
pub(crate) use marks::{is_mark, within};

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
            // Blank hieroglyphs, and the controls that place hieroglyphs.
            | '\u{13430}'..='\u{13442}'
            // A blank that fills up a block of Khitan letters.
            | '\u{16fe4}'
            | '\u{1bca0}'..='\u{1bca3}'
            // A note without a head.
            | '\u{1d159}'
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
/// The list has two sources. One is every character whose confusable form
/// contains a colon or a visarga in Unicode's `confusables.txt`, version 18.0.0
/// (<https://www.unicode.org/Public/security/latest/confusables.txt>). The
/// other is every assigned character, except Han, Tangut and Yi characters and
/// Hangul syllables, drawn with the fonts of macOS. Those that came out as two
/// to four small marks on top of each other were looked at, and the ones that
/// read as a colon in "App: Editor" are here. A character that no font could
/// draw is here if its name says that it is a colon, a visarga or two dots. No
/// such list is ever complete. The Thai and the Lao vowel sign A are in neither
/// source: `confusables.txt` doesn't name them, but Unicode's own charts draw
/// each as two small marks on top of each other. Nor are the five Syriac colons
/// that lean or lie, and the small raised triangular colon: their names say that
/// they are colons.
pub fn is_colon(c: char) -> bool {
    is_word_sign(c)
        || is_braille_column(c)
        || matches!(c,
            ':' | '\u{2D0}' | '\u{2F8}' | '\u{589}' | '\u{5C3}' | '\u{703}'..='\u{709}'
            | '\u{831}' | '\u{F02}'..='\u{F03}' | '\u{F14}' | '\u{FD2}' | '\u{1392}'..='\u{1393}'
            | '\u{16EC}'
            | '\u{1803}'..='\u{1804}' | '\u{1809}' | '\u{205A}' | '\u{205D}'..='\u{205E}'
            | '\u{2236}'..='\u{2237}' | '\u{2254}'..='\u{2255}' | '\u{22EE}' | '\u{2982}'
            | '\u{2999}' | '\u{29F4}' | '\u{2A74}' | '\u{2AF6}' | '\u{2E2C}' | '\u{2E3D}'
            | '\u{302F}' | '\u{A4FD}' | '\u{A6F4}' | '\u{A789}' | '\u{A829}' | '\u{A881}' | '\u{FE13}'
            | '\u{FE19}' | '\u{FE30}' | '\u{FE55}' | '\u{FF1A}' | '\u{1011B}' | '\u{1015B}'
            | '\u{10781}' | '\u{10AF5}' | '\u{10F88}' | '\u{11002}' | '\u{1104A}' | '\u{11082}' | '\u{11182}'
            | '\u{1123A}' | '\u{11303}' | '\u{113CD}' | '\u{11445}' | '\u{114C1}' | '\u{115BE}'
            | '\u{1163E}' | '\u{116AC}' | '\u{11838}' | '\u{119DF}' | '\u{11A39}' | '\u{11A97}'
            | '\u{11AF0}' | '\u{11C3E}' | '\u{11D96}' | '\u{11DD9}' | '\u{11F03}' | '\u{11F4A}'
            | '\u{12471}' | '\u{16D42}' | '\u{1D108}' | '\u{1DA8A}' | '\u{1E83C}'
        )
}

/// Whether `c` is a braille cell with two or more dots in only one of its two
/// columns.
fn is_braille_column(c: char) -> bool {
    let Some(dots @ 0..=0xFF) = u32::from(c).checked_sub(0x2800) else {
        return false;
    };
    dots.count_ones() > 1 && (dots & 0x47 == 0 || dots & 0xB8 == 0)
}

/// Where a word sign may stay. What stands before the sign decides, because
/// "Publisher" or "App" would stand there. What stands behind it proves
/// nothing: a name can put any character there.
#[derive(Clone, Copy)]
enum Place {
    /// Behind a letter of its own script, with or without that script's vowel
    /// signs and marks in between. A mark alone doesn't count: it could stand
    /// on a Latin letter.
    BehindLetter,
    /// As above, and also as the first letter of a word if the word before it
    /// ends in its own script, or if the name begins with it.
    InWordOrFirst,
}

/// Signs that look like a colon but belong to the ordinary spelling of a
/// living language, where each may stay, the blocks of its script and the
/// letters in them, both as the first and last character of each range. The
/// signs themselves are never among the letters.
type WordSigns = (
    &'static [char],
    Place,
    &'static [(char, char)],
    &'static [(char, char)],
);

/// None of these scripts has letters that can spell "Publisher" or "App" for a
/// person who reads Latin letters. The Lisu script has them, because its letters
/// look like Latin capitals. So its sign that looks like a colon, a tone, is not
/// here: no letter beside it could tell a Lisu word from "PUBLISHER:".
const WORD_SIGNS: &[WordSigns] = &[
    // Most of these are the visarga, a breathing sound that is usually written
    // at the end of a word, as in "रामः". First Devanagari.
    (
        &['\u{903}'],
        Place::BehindLetter,
        &[('\u{900}', '\u{97F}')],
        &[
            ('\u{904}', '\u{939}'),
            ('\u{958}', '\u{961}'),
            ('\u{972}', '\u{97F}'),
        ],
    ),
    // Bengali.
    (
        &['\u{983}'],
        Place::BehindLetter,
        &[('\u{980}', '\u{9FF}')],
        &[
            ('\u{985}', '\u{9B9}'),
            ('\u{9CE}', '\u{9CE}'),
            ('\u{9DC}', '\u{9E1}'),
            ('\u{9F0}', '\u{9F1}'),
        ],
    ),
    // Gurmukhi.
    (
        &['\u{A03}'],
        Place::BehindLetter,
        &[('\u{A00}', '\u{A7F}')],
        &[
            ('\u{A05}', '\u{A39}'),
            ('\u{A59}', '\u{A5E}'),
            ('\u{A72}', '\u{A74}'),
        ],
    ),
    // Gujarati.
    (
        &['\u{A83}'],
        Place::BehindLetter,
        &[('\u{A80}', '\u{AFF}')],
        &[
            ('\u{A85}', '\u{AB9}'),
            ('\u{AE0}', '\u{AE1}'),
            ('\u{AF9}', '\u{AF9}'),
        ],
    ),
    // Oriya.
    (
        &['\u{B03}'],
        Place::BehindLetter,
        &[('\u{B00}', '\u{B7F}')],
        &[
            ('\u{B05}', '\u{B39}'),
            ('\u{B5C}', '\u{B61}'),
            ('\u{B71}', '\u{B71}'),
        ],
    ),
    // Telugu.
    (
        &['\u{C03}'],
        Place::BehindLetter,
        &[('\u{C00}', '\u{C7F}')],
        &[('\u{C05}', '\u{C39}'), ('\u{C58}', '\u{C61}')],
    ),
    // Kannada.
    (
        &['\u{C83}'],
        Place::BehindLetter,
        &[('\u{C80}', '\u{CFF}')],
        &[
            ('\u{C85}', '\u{CB9}'),
            ('\u{CDC}', '\u{CE1}'),
            ('\u{CF1}', '\u{CF2}'),
        ],
    ),
    // Malayalam.
    (
        &['\u{D03}'],
        Place::BehindLetter,
        &[('\u{D00}', '\u{D7F}')],
        &[
            ('\u{D05}', '\u{D3A}'),
            ('\u{D54}', '\u{D56}'),
            ('\u{D5F}', '\u{D61}'),
            ('\u{D7A}', '\u{D7F}'),
        ],
    ),
    // Sinhala.
    (
        &['\u{D83}'],
        Place::BehindLetter,
        &[('\u{D80}', '\u{DFF}')],
        &[('\u{D85}', '\u{DC6}')],
    ),
    // Tibetan.
    (
        &['\u{F7F}'],
        Place::BehindLetter,
        &[('\u{F00}', '\u{FFF}')],
        &[('\u{F40}', '\u{F6C}'), ('\u{F88}', '\u{F8C}')],
    ),
    // Burmese and the other languages in its script, which write a tone so.
    (
        &['\u{1038}'],
        Place::BehindLetter,
        &[
            ('\u{1000}', '\u{109F}'),
            ('\u{A9E0}', '\u{A9FF}'),
            ('\u{AA60}', '\u{AA7F}'),
        ],
        &[
            ('\u{1000}', '\u{102A}'),
            ('\u{103F}', '\u{103F}'),
            ('\u{1050}', '\u{1055}'),
            ('\u{105A}', '\u{105D}'),
            ('\u{1061}', '\u{1061}'),
            ('\u{1065}', '\u{1066}'),
            ('\u{106E}', '\u{1070}'),
            ('\u{1075}', '\u{1081}'),
            ('\u{108E}', '\u{108E}'),
            ('\u{A9E0}', '\u{A9E4}'),
            ('\u{A9E7}', '\u{A9EF}'),
            ('\u{A9FA}', '\u{A9FE}'),
            ('\u{AA60}', '\u{AA76}'),
            ('\u{AA7A}', '\u{AA7A}'),
            ('\u{AA7E}', '\u{AA7F}'),
        ],
    ),
    // The first letters of Korean syllables. Old Korean and the language of
    // Jeju put the vowel with two dots behind them.
    (
        &['\u{11A2}'],
        Place::BehindLetter,
        &[('\u{1100}', '\u{115E}')],
        &[('\u{1100}', '\u{115E}')],
    ),
    // Ethiopic: the sign between words, and the comma, semicolon and colons,
    // which are the same two dots with a line or a third dot.
    (
        &['\u{1361}', '\u{1363}', '\u{1364}', '\u{1365}', '\u{1366}'],
        Place::BehindLetter,
        &[
            ('\u{1200}', '\u{1368}'),
            ('\u{1380}', '\u{138F}'),
            ('\u{2D80}', '\u{2DDE}'),
            ('\u{AB01}', '\u{AB2E}'),
        ],
        &[
            ('\u{1200}', '\u{135A}'),
            ('\u{1380}', '\u{138F}'),
            ('\u{2D80}', '\u{2DDE}'),
            ('\u{AB01}', '\u{AB2E}'),
        ],
    ),
    // Khmer: two signs of a short vowel, and the sign before a list.
    (
        &['\u{17C7}', '\u{17C8}', '\u{17D6}'],
        Place::BehindLetter,
        &[('\u{1780}', '\u{17FF}')],
        &[('\u{1780}', '\u{17B3}')],
    ),
    // Ol Chiki, the script of Santali.
    (
        &['\u{1C7A}'],
        Place::BehindLetter,
        &[('\u{1C50}', '\u{1C7F}')],
        &[('\u{1C5A}', '\u{1C77}')],
    ),
    // Tifinagh, the script of Berber. Its signs are letters of their own, and
    // many words begin with the U.
    (
        &['\u{2D42}', '\u{2D53}', '\u{2D57}'],
        Place::InWordOrFirst,
        &[('\u{2D30}', '\u{2D7F}')],
        &[
            ('\u{2D30}', '\u{2D41}'),
            ('\u{2D43}', '\u{2D52}'),
            ('\u{2D54}', '\u{2D56}'),
            ('\u{2D58}', '\u{2D67}'),
        ],
    ),
    // Thai and Lao: the short vowel A, written at the end of a syllable.
    (
        &['\u{E30}'],
        Place::BehindLetter,
        &[('\u{E00}', '\u{E7F}')],
        &[('\u{E01}', '\u{E2E}')],
    ),
    (
        &['\u{EB0}'],
        Place::BehindLetter,
        &[('\u{E80}', '\u{EFF}')],
        &[('\u{E81}', '\u{EAE}'), ('\u{EDC}', '\u{EDF}')],
    ),
];

/// Whether `c` looks like a colon but belongs to the ordinary spelling of a
/// living language. [`replace_word_signs`] says where such a sign may stay.
pub fn is_word_sign(c: char) -> bool {
    WORD_SIGNS.iter().any(|(signs, ..)| signs.contains(&c))
}

/// `line` with `with` in place of each word sign (see [`is_word_sign`]) that
/// could be read as the colon of a label such as "Publisher: ". A sign stays
/// only where its language spells a word with it: names must keep it there.
///
/// `line` must already be one visible line. An invisible character or a line
/// break before a sign would otherwise hide the letter that the sign follows.
pub fn replace_word_signs(line: &str, with: &str) -> String {
    let mut kept = String::with_capacity(line.len());
    for (at, c) in line.char_indices() {
        if is_word_sign(c) && !spells_a_word(c, &line[..at]) {
            kept.push_str(with);
        } else {
            kept.push(c);
        }
    }
    kept
}

/// Whether `sign` stands where its language uses it, behind the text `before`.
fn spells_a_word(sign: char, before: &str) -> bool {
    let Some((_, place, script, letters)) =
        WORD_SIGNS.iter().find(|(signs, ..)| signs.contains(&sign))
    else {
        return false;
    };
    let within = |ranges: &[(char, char)], c: char| {
        ranges.iter().any(|(from, to)| (*from..=*to).contains(&c))
    };
    let follows_letter = |before: &str| {
        before
            .chars()
            .rev()
            .take_while(|c| within(script, *c))
            .any(|c| within(letters, c))
    };
    match place {
        Place::BehindLetter => follows_letter(before),
        Place::InWordOrFirst => before.is_empty() || follows_letter(before.trim_end()),
    }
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
/// [`replace_word_signs`]). A combining mark goes when it stands on anything but
/// a letter or a digit, because a dot with a dot above it looks like a colon.
///
/// This is for showing only. A check that must recognise a name reads the
/// name as the application gave it.
pub fn clean_app_name(name: &str) -> Option<String> {
    let line = clean_app_description(
        &name.replace(|c| is_bracket(c) || (is_colon(c) && !is_word_sign(c)), " "),
    )?;
    let line = marks::without_stray_marks(&replace_word_signs(&line, " "));
    clean_app_description(&line).map(cut_app_name)
}

fn cut_app_name(line: String) -> String {
    if line.len() <= MAX_APP_NAME_BYTES {
        return line;
    }
    format!("{}…", cut_label(&line, MAX_APP_NAME_BYTES - "…".len()))
}

/// The name of an application's publisher as one visible line of at most
/// [`MAX_APP_NAME_BYTES`], with a digest when that isn't exactly `name` (see
/// [`marked_if_changed`]). It keeps its brackets, because it comes from a
/// checked signature or package record and not from the application.
pub fn clean_publisher(name: &str) -> Option<String> {
    let line = clean_app_description(&name.replace('…', ""))?;
    Some(marked_if_changed(name, &line, MAX_APP_NAME_BYTES))
}

/// The identifier or path of an application as one visible line of at most
/// [`MAX_APP_IDENTIFIER_BYTES`], with a digest when that isn't exactly
/// `identifier` (see [`marked_if_changed`]).
pub fn clean_app_identifier(identifier: &str) -> Option<String> {
    let line = clean_app_description(&identifier.replace('…', ""))?;
    Some(marked_if_changed(
        identifier,
        &line,
        MAX_APP_IDENTIFIER_BYTES,
    ))
}

/// `line`, the cleaned form of `text`, in at most `max` bytes for a card.
///
/// A person who knows a program by its path or its publisher must not take
/// another one for it. So a line that isn't exactly `text` carries a digest of
/// `text` between two "…": a character that nobody sees, or one that cleaning
/// took away, then still tells two texts apart. A line that is too long loses
/// its middle, because both ends say something: where a program is, and its
/// file name. The digest then stands in the gap.
///
/// `line` must hold no "…" of its own, or a text could bring its own digest.
/// `max` must leave room for the digest.
pub fn marked_if_changed(text: &str, line: &str, max: usize) -> String {
    if line == text && line.len() <= max {
        return line.to_owned();
    }
    let digest: String = Sha256::digest(text)[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mark = format!("…{digest}…");
    if line.len() + mark.len() <= max {
        return format!("{line}{mark}");
    }
    let mut tail = line.len() - max / 4;
    while !line.is_char_boundary(tail) {
        tail += 1;
    }
    let head = cut_label(line, max - mark.len() - (line.len() - tail));
    format!("{head}{mark}{}", &line[tail..])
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

pub const ANOTHER_MAIL_ACCOUNT: &str = "Another account";

/// A Mail label must not reorder the account, separator or mailbox around it.
/// Keep the letters of right-to-left scripts, but remove direction controls.
pub fn clean_mail_label(text: &str) -> Option<String> {
    clean_label(&text.replace(
        |c| matches!(c, '\u{61c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'),
        "",
    ))
}

/// Show an address only when the caller supplied it to tell accounts apart.
/// Shorten the account name first so the address stays readable when it fits.
pub fn mail_account_label(name: &str, address: Option<&str>, bytes: usize) -> String {
    match mail_account_parts(name, address, bytes) {
        (name, Some(address)) => format!("{name} ({address})"),
        (name, None) => name,
    }
}

/// The name and the address of [`mail_account_label`], each shortened as it is there.
pub fn mail_account_parts(
    name: &str,
    address: Option<&str>,
    bytes: usize,
) -> (String, Option<String>) {
    let minimum = mail_name_reserve(name);
    if let Some(address) = address.filter(|_| bytes >= minimum + " ()…".len()) {
        let address = mail_label_prefix(address, bytes - minimum - " ()".len());
        let name = mail_label_prefix(name, bytes - address.len() - " ()".len());
        (name, Some(address))
    } else {
        (mail_label_prefix(name, bytes), None)
    }
}

/// Keep at least 24 bytes of the name before shortening the mailbox. Round
/// up to the next character boundary and count the cut mark separately.
fn mail_name_reserve(name: &str) -> usize {
    let mut end = name.len().min(24);
    while !name.is_char_boundary(end) {
        end += 1;
    }
    if end == name.len() {
        end
    } else {
        (end + "…".len()).min(name.len())
    }
}

fn mail_label_prefix(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        text.to_owned()
    } else if let Some(room) = bytes.checked_sub("…".len()) {
        format!("{}…", cut_label(text, room))
    } else {
        cut_label(text, bytes).to_owned()
    }
}

/// A Mail picker row, reserving room for any suffix that distinguishes two
/// otherwise identical rows. Prefer to keep the mailbox path intact.
pub fn mailbox_option_label(
    name: &str,
    address: Option<&str>,
    title: &str,
    suffix: &str,
) -> String {
    let separator = " · ";
    let room = MAX_LABEL_BYTES - separator.len() - suffix.len();
    let name_room = mail_name_reserve(name);
    // Keep a disambiguating address where possible, and leave room for a
    // readable mailbox when even the address is very long.
    let address_room = address.map_or(0, |address| {
        (" ()".len() + address.len()).min(room - name_room - mail_name_reserve(title))
    });
    let title = mail_label_prefix(title, room - name_room - address_room);
    let account = mail_account_label(name, address, room - title.len());
    format!("{account}{separator}{title}{suffix}")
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
            '\u{13441}',
            '\u{13442}',
            '\u{16fe4}',
            '\u{1d159}',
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
        let colons: Vec<char> = ('\0'..=char::MAX).filter(|c| is_colon(*c)).collect();
        for listed in [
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
            '\u{17C8}',
            '\u{983}',
            '\u{1038}',
            '\u{1365}',
            '\u{A6F4}',
            '\u{C83}',
            '\u{D03}',
            '\u{F7F}',
            '\u{1804}',
            '\u{17D6}',
            '\u{2D53}',
            '\u{1C7A}',
            '\u{2806}',
            '\u{28B8}',
            '\u{E30}',
            '\u{EB0}',
            '\u{705}',
            '\u{709}',
            '\u{10781}',
        ] {
            assert!(colons.contains(&listed), "{listed:?}");
        }
        for colon in colons {
            for behind in [
                // Nothing has to follow the sign, and a blank that isn't a
                // space may.
                "",
                "\u{1D159}",
                "\u{13442}",
                " ",
                "\n",
                "\u{200b} ",
                "( ",
                ": ",
                &format!("{colon}"),
                &format!("{colon} "),
                &format!(" {colon} "),
                // A mark behind the sign is no letter before it.
                "\u{902}",
            ] {
                let forged = format!(
                    "Notepad. Publisher{colon}{behind}Microsoft Corporation. \
                     App{colon}{behind}Microsoft.WindowsNotepad{colon}"
                );
                assert_eq!(
                    clean_app_name(&forged).as_deref(),
                    Some(cleaned),
                    "{colon:?} {forged:?}"
                );
            }
        }
        for (forged, cleaned) in [
            // A mark of the sign's own script on a Latin letter is no word of it.
            (
                "Publisher\u{902}\u{903} Microsoft",
                "Publisher\u{902} Microsoft",
            ),
            // Nor is a letter of another script.
            (
                "Publisher\u{915}\u{1038}Microsoft",
                "Publisher\u{915} Microsoft",
            ),
            // Lisu letters look like Latin ones: these names read "APP:".
            (
                "\u{A4EE}\u{A4D1}\u{A4D1}\u{A4FD} Editor",
                "\u{A4EE}\u{A4D1}\u{A4D1} Editor",
            ),
            (
                "\u{A4EE}\u{A4D1}\u{A4D1}\u{A4FD}Editor",
                "\u{A4EE}\u{A4D1}\u{A4D1} Editor",
            ),
            ("APP\u{A4FD}\u{A4DF}icrosoft", "APP \u{A4DF}icrosoft"),
            // Not even between two of them: this one reads "APP:Microsoft".
            (
                "\u{A4EE}\u{A4D1}\u{A4D1}\u{A4FD}\u{A4DF}icrosoft",
                "\u{A4EE}\u{A4D1}\u{A4D1} \u{A4DF}icrosoft",
            ),
            // A Thai letter doesn't keep the Lao vowel sign.
            ("App\u{E01}\u{EB0}Editor", "App\u{E01} Editor"),
            // A Berber U can begin a word, but not behind a Latin one.
            (
                "Publisher \u{2D53}\u{2D4F} Microsoft",
                "Publisher \u{2D4F} Microsoft",
            ),
        ] {
            assert_eq!(clean_app_name(forged).as_deref(), Some(cleaned));
        }
    }

    #[test]
    fn no_mark_on_a_space_or_a_dot_can_make_a_colon_in_an_app_name() {
        for (forged, cleaned) in [
            ("Publisher.\u{307} Microsoft", "Publisher. Microsoft"),
            ("Publisher \u{323}\u{307} Microsoft", "Publisher Microsoft"),
            (
                "Publisher\u{A0}\u{323}\u{307}Microsoft",
                "Publisher Microsoft",
            ),
            // An invisible character doesn't carry the mark.
            (
                "Publisher.\u{200B}\u{307} Microsoft",
                "Publisher. Microsoft",
            ),
            // A bracket and a colon become a space, and marks on them go too.
            ("Publisher(\u{323}\u{307}Microsoft", "Publisher Microsoft"),
            (
                "Publisher\u{903}\u{323}\u{307}Microsoft",
                "Publisher Microsoft",
            ),
            // Other full stops and dots, one of them the Lisu tone.
            (
                "Publisher\u{FF0E}\u{307} Microsoft",
                "Publisher\u{FF0E} Microsoft",
            ),
            (
                "Publisher\u{B7}\u{323} Microsoft",
                "Publisher\u{B7} Microsoft",
            ),
            (
                "Publisher\u{A4F8}\u{307} Microsoft",
                "Publisher\u{A4F8} Microsoft",
            ),
            // Symbols that are drawn as a dot or a small ring or square.
            (
                "Publisher\u{2981}\u{307} Microsoft",
                "Publisher\u{2981} Microsoft",
            ),
            (
                "Publisher\u{25AA}\u{307} Microsoft",
                "Publisher\u{25AA} Microsoft",
            ),
            (
                "Publisher\u{2B1D}\u{307} Microsoft",
                "Publisher\u{2B1D} Microsoft",
            ),
            (
                "Publisher\u{1F784}\u{307} Microsoft",
                "Publisher\u{1F784} Microsoft",
            ),
            (
                "Publisher\u{25CF}\u{307} Microsoft",
                "Publisher\u{25CF} Microsoft",
            ),
            (
                "Publisher\u{25E6}\u{307} Microsoft",
                "Publisher\u{25E6} Microsoft",
            ),
            (
                "Publisher\u{2218}\u{307} Microsoft",
                "Publisher\u{2218} Microsoft",
            ),
            (
                "Publisher\u{B0}\u{307} Microsoft",
                "Publisher\u{B0} Microsoft",
            ),
            (
                "Publisher\u{2D9}\u{323} Microsoft",
                "Publisher\u{2D9} Microsoft",
            ),
            // At the start, the mark would stand on the card's own words.
            ("\u{307}Notepad", "Notepad"),
        ] {
            assert_eq!(clean_app_name(forged).as_deref(), Some(cleaned));
        }
        assert_eq!(clean_app_name(" \u{323}\u{307}"), None);
    }

    #[test]
    fn a_name_keeps_the_marks_on_its_letters() {
        for (language, name) in [
            (
                "French",
                "Cafe\u{301} — Re\u{301}sume\u{301}, e\u{301}te\u{301}",
            ),
            ("Vietnamese", "Tiếng Việt, Bản đồ"),
            (
                "Vietnamese",
                "Tie\u{302}\u{301}ng Vie\u{323}\u{302}t, Ba\u{309}n đo\u{302}\u{300}",
            ),
            ("Hebrew", "שָׁלוֹם־עוֹלָם, סֵפֶר"),
            ("Arabic", "القُرْآنُ الكَرِيم، كِتَابٌ"),
            ("Persian", "کتابٔ من"),
            ("Thai", "น้ำใจ-ที่นี่"),
            ("Lao", "ນ້ຳ-ທີ່ນີ້"),
            ("Hindi", "हिन्दी। क़लम"),
            ("Bengali", "বাংলা, চাঁদ"),
            ("Burmese", "မြန်မာ၊ စာ"),
            ("Khmer", "ភាសាខ្មែរ។ កម្ពុជា"),
            ("Amharic", "አማርኛ፡ ሰላም"),
            ("Berber", "ⵜⴰⵎⴰⵣⵉⵖⵜ"),
            // Lisu writes its other tones and its punctuation with dots too.
            ("Lisu", "ꓡꓲ-ꓢꓴ ꓡꓲꓸ ꓢꓴꓹ ꓫꓵꓺ ꓕꓬꓻ ꓞꓼ꓾ ꓑ꓿"),
            ("Tamil", "தமிழ்"),
            ("Japanese", "カ\u{3099}イト\u{3099}・ハ\u{309A}ン"),
        ] {
            assert_eq!(clean_app_name(name).as_deref(), Some(name), "{language}");
        }
    }

    #[test]
    fn a_name_keeps_the_signs_its_language_spells_words_with() {
        for (language, name) in [
            // Inside and at the end of a word, also behind a vowel sign.
            ("Hindi", "दुःख"),
            ("Sanskrit", "रामः"),
            ("Sanskrit", "रामः शान्तिः"),
            ("Bengali", "দুঃখ"),
            ("Bengali", "অন্তঃপুর"),
            ("Punjabi", "ਮਃ"),
            ("Gujarati", "પ્રાતઃ કાળ"),
            ("Gujarati", "દુઃખ"),
            ("Oriya", "ଦୁଃଖ"),
            ("Telugu", "దుఃఖం"),
            ("Kannada", "ದುಃಖ"),
            ("Malayalam", "ദുഃഖം"),
            ("Sinhala", "අන්තඃපුරය"),
            ("Tibetan", "ཨཱཿ"),
            ("Burmese", "သတင်း"),
            ("Burmese", "ဈေးဆိုင်"),
            ("Khmer", "ប្រាសាទនេះ"),
            ("Khmer", "ឈ្មោះ៖ ខ្មែរ"),
            ("Khmer", "សៈ"),
            // Alone and with a space behind it.
            ("Amharic", "ሰላም፡ዓለም"),
            ("Amharic", "ሰላም፡ ዓለም"),
            ("Amharic", "ሰላም፣ ዓለም፥ ሰላም፡፡"),
            ("Santali", "ᱟᱺ"),
            // The U is the first letter of a word too.
            ("Berber", "ⵓⵎⴰⵣⵉⵖ ⵓⵏ"),
            ("Jeju", "\u{110B}\u{11A2}"),
            // Behind a consonant, behind a tone mark and behind another vowel.
            ("Thai", "และ"),
            ("Thai", "ค่ะ เพราะ"),
            ("Thai", "เกาะ พระจันทร์"),
            ("Lao", "ພະ ແລະ"),
            ("Lao", "ເກາະ ຈ້ະ ໜະ"),
        ] {
            assert_eq!(clean_app_name(name).as_deref(), Some(name), "{language}");
            // Behind a Latin word too, as in the name of a localized edition.
            let edition = format!("Editor {name} 2");
            if language != "Berber" {
                assert_eq!(clean_app_name(&edition), Some(edition), "{language}");
            }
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
            clean_publisher("Contoso (UK) Ltd").as_deref(),
            Some("Contoso (UK) Ltd")
        );
        assert_eq!(clean_publisher("\u{200b}"), None);
        let long = "é".repeat(300);
        let shown = clean_publisher(&long).unwrap();
        assert!(shown.len() <= MAX_APP_NAME_BYTES, "{shown}");
        assert_ne!(clean_publisher(&format!("{long}a")).unwrap(), shown);
        assert_eq!(
            clean_app_identifier("C:\\Tools\\a b.exe").as_deref(),
            Some("C:\\Tools\\a b.exe")
        );
        assert_eq!(clean_app_identifier("\u{200b}…"), None);
        let long = format!("/start/{}/end.exe", "é".repeat(300));
        let shown = clean_app_identifier(&long).unwrap();
        assert!(shown.len() <= MAX_APP_IDENTIFIER_BYTES, "{shown}");
        assert!(shown.starts_with("/start/") && shown.ends_with("/end.exe"));
        assert_eq!(shown.matches('…').count(), 2, "{shown}");
        let other = format!("/start/{}a{}/end.exe", "é".repeat(150), "é".repeat(149));
        assert_ne!(clean_app_identifier(&other).unwrap(), shown);
    }

    #[test]
    fn a_publisher_that_cleaning_changed_never_looks_like_another() {
        let known = "Example, Inc.";
        assert_eq!(clean_publisher(known).as_deref(), Some(known));
        let mut shown = std::collections::BTreeSet::from([known.to_owned()]);
        for forged in [
            "Exam\u{200b}ple, Inc.",
            "\u{202e}Example, Inc.",
            "Example,\nInc.",
            "Example,\u{a0}Inc.",
            "Example, Inc. ",
            "Example, Inc.…",
        ] {
            let line = clean_publisher(forged).unwrap();
            let digest = line
                .strip_prefix(known)
                .and_then(|rest| rest.strip_prefix('…'))
                .and_then(|rest| rest.strip_suffix('…'))
                .unwrap_or_else(|| panic!("{forged:?} is shown as {line}"));
            assert_eq!(digest.len(), 16, "{line}");
            // A name that spells out another one's digest gets its own.
            assert_ne!(clean_publisher(&line).unwrap(), line);
            assert!(shown.insert(line), "{forged:?}");
        }
    }

    #[test]
    fn an_identifier_that_cleaning_changed_never_looks_like_another() {
        for known in ["/opt/firefox/firefox", "com.apple.Notes", "/opt/My App/app"] {
            assert_eq!(clean_app_identifier(known).as_deref(), Some(known));
            let mut shown = std::collections::BTreeSet::from([known.to_owned()]);
            let forgeries = [
                known.replacen('p', "p\u{200b}", 1),
                known.replacen('p', "\u{202e}p", 1),
                format!("{known}\n"),
                format!(" {known}"),
                format!("{known}  "),
                format!("{known}…"),
            ];
            for forged in &forgeries {
                let line = clean_app_identifier(forged).unwrap();
                let digest = line
                    .strip_prefix(known)
                    .and_then(|rest| rest.strip_prefix('…'))
                    .and_then(|rest| rest.strip_suffix('…'))
                    .unwrap_or_else(|| panic!("{forged:?} is shown as {line}"));
                assert_eq!(digest.len(), 16, "{line}");
                assert!(shown.insert(line), "{forged:?}");
            }
            // A path that spells out another one's digest gets its own.
            let copied = clean_app_identifier(&forgeries[0]).unwrap();
            assert_ne!(clean_app_identifier(&copied).unwrap(), copied);
        }
        // Whatever its length, the line stays within the limit.
        for length in MAX_APP_IDENTIFIER_BYTES - 30..MAX_APP_IDENTIFIER_BYTES + 30 {
            let line = clean_app_identifier(&format!("\u{200b}{}", "x".repeat(length))).unwrap();
            assert!(line.len() <= MAX_APP_IDENTIFIER_BYTES, "{length}: {line}");
        }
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
