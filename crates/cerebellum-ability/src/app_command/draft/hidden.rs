//! What the text of an email could hide from the person who reads it on a card.
//!
//! Many characters show nothing, and a long row of them can carry any data. A
//! few of them are part of ordinary writing: emoji are put together with them,
//! and some scripts need them between two letters. Only there they are allowed,
//! and only one at a time.
//!
//! Unicode has many kinds of blank, and hardly anybody can tell them apart. A row
//! of different ones carries data as well, so a row has only one kind.

use crate::label::{is_invisible, is_mark, within};

/// More empty lines in a row than this push the text below them out of sight on
/// a phone.
const MOST_EMPTY_LINES: usize = 5;
/// More blanks in a row than this do the same within one line, because a card
/// breaks a line that is too long for it.
const MOST_BLANKS: usize = 40;
/// Nobody sees blanks behind the last word of a line, so their number could
/// carry data. Many programs and people leave one or two there.
const MOST_BLANKS_AT_END: usize = 2;
/// Marks are drawn on top of each other, so nobody can count a long row of them.
/// Except for Burmese, no everyday word that we know of has more.
const MOST_MARKS: usize = 4;
/// Burmese writes most of its vowels as marks beside the letter. The words for
/// "to hope" (မျှော်လင့်) and "to reduce" (လျှော့) have five in a row.
const MOST_BURMESE_MARKS: usize = 6;

const JOINER: char = '\u{200d}';
const NON_JOINER: char = '\u{200c}';
/// Tells a program where it may break a line in a script without spaces.
const ZERO_WIDTH_SPACE: char = '\u{200b}';
/// The blank that Japanese uses, also to begin a paragraph.
const IDEOGRAPHIC_SPACE: char = '\u{3000}';
/// The frame of a keycap, as in "1\u{fe0f}\u{20e3}".
const KEYCAP: char = '\u{20e3}';

/// The three flags that Unicode recommends for a part of a country are a black
/// flag, the letters of its code as tags, and the tag that ends them.
const BLACK_FLAG: char = '\u{1f3f4}';
#[rustfmt::skip]
const FLAG_TAGS: [[char; 6]; 3] = [
    // gbeng, England.
    ['\u{e0067}', '\u{e0062}', '\u{e0065}', '\u{e006e}', '\u{e0067}', '\u{e007f}'],
    // gbsct, Scotland.
    ['\u{e0067}', '\u{e0062}', '\u{e0073}', '\u{e0063}', '\u{e0074}', '\u{e007f}'],
    // gbwls, Wales.
    ['\u{e0067}', '\u{e0062}', '\u{e0077}', '\u{e006c}', '\u{e0073}', '\u{e007f}'],
];

/// Whether the text holds something that the person can't see, or that moves
/// the rest of it out of sight.
pub(super) fn hides_something(text: &str) -> bool {
    let text: Vec<char> = text.chars().collect();
    (0..text.len()).any(|at| is_hidden(&text, at))
        || !excess_marks(&text).is_empty()
        || has_too_many_empty_lines(&text)
        || text
            .split(|c| breaks_line(*c))
            .any(|line| rows(line).any(|row| !row.is_allowed()))
}

/// Whether `c` belongs to a writing system or an emoji in one place and is
/// hidden in another, so that [`is_hidden`] decides about it and not its kind.
pub(super) fn depends_on_its_place(c: char) -> bool {
    matches!(
        c,
        JOINER | NON_JOINER | ZERO_WIDTH_SPACE | '\u{e0020}'..='\u{e007f}'
    )
}

/// Whether the character at `at` shows nothing and has no reason to be there.
pub(super) fn is_hidden(text: &[char], at: usize) -> bool {
    let c = text[at];
    if !is_invisible(c) {
        return false;
    }
    let before = at.checked_sub(1).map(|at| text[at]);
    let after = text.get(at + 1).copied();
    let needed = match c {
        _ if is_presentation(c) => {
            before.is_some_and(is_emoji)
                || (before.is_some_and(is_keycap_base) && after == Some(KEYCAP))
        }
        JOINER | NON_JOINER => {
            let letters =
                before.is_some_and(is_joined_letter) && after.is_some_and(is_joined_letter);
            let emoji = || ends_with_emoji(&text[..at]) && after.is_some_and(is_emoji);
            // It gives the last letter of a word the form that it has within one.
            let last = || before.is_some_and(is_joined_at_end) && ends_word(after);
            letters || (c == JOINER && (emoji() || last()))
        }
        ZERO_WIDTH_SPACE => {
            before.is_some_and(is_unspaced_letter)
                && after.is_some_and(|c| is_unspaced_letter(c) && !is_mark(c))
        }
        _ => is_tag_of_flag(text, at),
    };
    !needed
}

/// Where each mark stands that is one too many in its row. A character that
/// shows nothing doesn't end a row.
fn excess_marks(text: &[char]) -> Vec<usize> {
    let (mut row, mut burmese) = (0, true);
    let mut excess = Vec::new();
    for (at, &c) in text.iter().enumerate().filter(|(_, c)| !is_invisible(**c)) {
        if !is_mark(c) {
            (row, burmese) = (0, true);
            continue;
        }
        row += 1;
        burmese &= is_burmese(c);
        let most = if burmese {
            MOST_BURMESE_MARKS
        } else {
            MOST_MARKS
        };
        if row > most {
            excess.push(at);
        }
    }
    excess
}

pub(super) fn without_excess_marks(text: &str) -> Vec<char> {
    let text: Vec<char> = text.chars().collect();
    let excess = excess_marks(&text);
    let kept = |(at, c)| excess.binary_search(&at).is_err().then_some(c);
    text.iter().copied().enumerate().filter_map(kept).collect()
}

fn has_too_many_empty_lines(text: &[char]) -> bool {
    let mut empty = 0;
    text.split(|c| breaks_line(*c)).any(|line| {
        let is_empty = line.iter().all(|c| c.is_whitespace());
        empty = if is_empty { empty + 1 } else { 0 };
        empty > MOST_EMPTY_LINES
    })
}

/// The line breaks that the text of an email may have.
fn breaks_line(c: char) -> bool {
    matches!(c, '\n' | '\u{2028}' | '\u{2029}')
}

/// Neighbours in one line that are all blank or all not blank.
struct Row<'a> {
    text: &'a [char],
    begins_line: bool,
    ends_line: bool,
}

fn rows(line: &[char]) -> impl Iterator<Item = Row<'_>> {
    let mut end = 0;
    line.chunk_by(|first, second| first.is_whitespace() == second.is_whitespace())
        .map(move |text| {
            let begins_line = end == 0;
            end += text.len();
            Row {
                text,
                begins_line,
                ends_line: end == line.len(),
            }
        })
}

impl Row<'_> {
    fn is_blank(&self) -> bool {
        self.text[0].is_whitespace()
    }

    fn most_blanks(&self) -> usize {
        if self.ends_line {
            MOST_BLANKS_AT_END
        } else {
            MOST_BLANKS
        }
    }

    fn is_allowed(&self) -> bool {
        match self.text {
            _ if !self.is_blank() => true,
            // The first two keep a sign or a number on the line of its word.
            ['\u{a0}' | '\u{202f}'] => !self.begins_line && !self.ends_line,
            [IDEOGRAPHIC_SPACE] => !self.ends_line,
            [first @ (' ' | '\t'), others @ ..] => {
                self.text.len() <= self.most_blanks() && others.iter().all(|c| c == first)
            }
            _ => false,
        }
    }
}

/// `text` with a plain space for each no-break space that no usual rule of writing asks
/// for, because nobody can tell the two apart, and with a line feed for the other two
/// line breaks. Nothing that [`hides_something`] allows is refused afterwards.
pub(super) fn with_usual_blanks(text: &str) -> String {
    let text: Vec<char> = text.chars().collect();
    let kept = |at: usize| {
        let before = at.checked_sub(1).map(|at| text[at]);
        keeps_no_break_space(before, text.get(at + 1).copied())
    };
    let usual = |(at, &c): (usize, &char)| match c {
        '\u{a0}' | '\u{202f}' if !kept(at) => ' ',
        '\u{2028}' | '\u{2029}' => '\n',
        c => c,
    };
    text.iter().enumerate().map(usual).collect()
}

/// French writes a no-break space at these signs, and many languages write one between
/// a number and the sign of its currency or unit.
fn keeps_no_break_space(before: Option<char>, after: Option<char>) -> bool {
    matches!(after, Some('?' | '!' | ':' | ';' | '»' | '%' | '€'))
        || matches!(before, Some('«' | '§'))
        || (before.is_some_and(char::is_numeric) && after.is_some_and(is_currency_or_unit))
}

/// Only signs. The letters of `kg` or `CHF` can't be told from a word.
fn is_currency_or_unit(c: char) -> bool {
    matches!(
        c,
        '$' | '¢'..='¥' | '\u{20a0}'..='\u{20cf}' | '°' | '‰' | '′' | '″' | '℃' | '℉'
    )
}

/// One line with plain spaces in place of the blanks that it may not have.
pub(super) fn with_plain_blanks(line: &[char]) -> String {
    let mut plain = String::new();
    for row in rows(line) {
        if row.is_allowed() {
            plain.extend(row.text);
        } else {
            plain.push_str(&" ".repeat(row.text.len().min(row.most_blanks())));
        }
    }
    plain
}

/// The two selectors that ask for a character as text or as an emoji.
fn is_presentation(c: char) -> bool {
    matches!(c, '\u{fe0e}' | '\u{fe0f}')
}

fn is_keycap_base(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '#' | '*')
}

fn ends_with_emoji(text: &[char]) -> bool {
    match text {
        [.., emoji, last] if is_presentation(*last) => is_emoji(*emoji),
        [.., last] => is_emoji(*last),
        [] => false,
    }
}

/// Whether `c` can be an emoji. A digit is one only in a keycap.
fn is_emoji(c: char) -> bool {
    within(EMOJI, c)
}

fn is_tag_of_flag(text: &[char], at: usize) -> bool {
    FLAG_TAGS.iter().any(|tags| {
        (1..=tags.len())
            .filter_map(|back| at.checked_sub(back))
            .any(|flag| text[flag] == BLACK_FLAG && text[flag + 1..].starts_with(tags))
    })
}

/// A letter, digit or mark of a script that writes some words with a joiner.
fn is_joined_letter(c: char) -> bool {
    within(JOINED_SCRIPTS, c) && !is_invisible(c) && (c.is_alphanumeric() || is_mark(c))
}

/// Whether a joiner behind `c` can change how the end of a word looks: an Arabic
/// letter, or the sign that takes the vowel from a letter of India or Sri Lanka.
/// Abbreviations in Persian and older texts in Malayalam are written so.
fn is_joined_at_end(c: char) -> bool {
    within(VIRAMAS, c) || (within(ARABIC, c) && c.is_alphabetic() && !is_mark(c))
}

fn ends_word(after: Option<char>) -> bool {
    after.is_none_or(|c| !c.is_alphanumeric() && !is_mark(c) && !is_invisible(c))
}

/// A letter or mark of a language that puts no spaces between its words.
fn is_unspaced_letter(c: char) -> bool {
    within(UNSPACED_SCRIPTS, c) && !is_invisible(c) && (c.is_alphabetic() || is_mark(c))
}

fn is_burmese(c: char) -> bool {
    ('\u{1000}'..='\u{109F}').contains(&c)
}

const ARABIC: &[(char, char)] = &[
    ('\u{600}', '\u{6FF}'),
    ('\u{750}', '\u{77F}'),
    ('\u{870}', '\u{8FF}'),
];

/// From Devanagari to Malayalam, and Sinhala.
#[rustfmt::skip]
const VIRAMAS: &[(char, char)] = &[
    ('\u{94D}', '\u{94D}'), ('\u{9CD}', '\u{9CD}'), ('\u{A4D}', '\u{A4D}'), ('\u{ACD}', '\u{ACD}'),
    ('\u{B4D}', '\u{B4D}'), ('\u{BCD}', '\u{BCD}'), ('\u{C4D}', '\u{C4D}'), ('\u{CCD}', '\u{CCD}'),
    ('\u{D4D}', '\u{D4D}'), ('\u{DCA}', '\u{DCA}'),
];

const UNSPACED_SCRIPTS: &[(char, char)] = &[
    // Thai and Lao.
    ('\u{E00}', '\u{EFF}'),
    // Burmese, Khmer.
    ('\u{1000}', '\u{109F}'),
    ('\u{1780}', '\u{17FF}'),
];

/// The blocks of these scripts, as the first and last character of each.
#[rustfmt::skip]
const JOINED_SCRIPTS: &[(char, char)] = &[
    // Arabic with Persian and Urdu, Syriac.
    ('\u{600}', '\u{77F}'),
    // N'Ko, Mandaic, and more of Syriac and Arabic.
    ('\u{7C0}', '\u{7FF}'), ('\u{840}', '\u{8FF}'),
    // The scripts of India and Sri Lanka, from Devanagari to Sinhala.
    ('\u{900}', '\u{DFF}'),
    // Burmese, Khmer, Mongolian, Balinese.
    ('\u{1000}', '\u{109F}'), ('\u{1780}', '\u{17FF}'), ('\u{1800}', '\u{18AF}'),
    ('\u{1B00}', '\u{1B7F}'),
    // Marks of Vedic, more of Devanagari, Javanese.
    ('\u{1CD0}', '\u{1CFF}'), ('\u{A8E0}', '\u{A8FF}'), ('\u{A980}', '\u{A9DF}'),
    // Arabic letters in their joined forms.
    ('\u{FB50}', '\u{FDFF}'), ('\u{FE70}', '\u{FEFE}'),
];

/// Every character with the property `Emoji` in Unicode's `emoji-data.txt`,
/// version 18.0.0, but the digits, "#" and "*". The first and last one of each
/// range.
#[rustfmt::skip]
const EMOJI: &[(char, char)] = &[
    ('\u{A9}', '\u{A9}'), ('\u{AE}', '\u{AE}'), ('\u{203C}', '\u{203C}'), ('\u{2049}', '\u{2049}'),
    ('\u{2122}', '\u{2122}'), ('\u{2139}', '\u{2139}'), ('\u{2194}', '\u{2199}'),
    ('\u{21A9}', '\u{21AA}'), ('\u{231A}', '\u{231B}'), ('\u{2328}', '\u{2328}'),
    ('\u{23CF}', '\u{23CF}'), ('\u{23E9}', '\u{23F3}'), ('\u{23F8}', '\u{23FA}'),
    ('\u{24C2}', '\u{24C2}'), ('\u{25AA}', '\u{25AB}'), ('\u{25B6}', '\u{25B6}'),
    ('\u{25C0}', '\u{25C0}'), ('\u{25FB}', '\u{25FE}'), ('\u{2600}', '\u{2604}'),
    ('\u{260E}', '\u{260E}'), ('\u{2611}', '\u{2611}'), ('\u{2614}', '\u{2615}'),
    ('\u{2618}', '\u{2618}'), ('\u{261D}', '\u{261D}'), ('\u{2620}', '\u{2620}'),
    ('\u{2622}', '\u{2623}'), ('\u{2626}', '\u{2626}'), ('\u{262A}', '\u{262A}'),
    ('\u{262E}', '\u{262F}'), ('\u{2638}', '\u{263A}'), ('\u{2640}', '\u{2640}'),
    ('\u{2642}', '\u{2642}'), ('\u{2648}', '\u{2653}'), ('\u{265F}', '\u{2660}'),
    ('\u{2663}', '\u{2663}'), ('\u{2665}', '\u{2666}'), ('\u{2668}', '\u{2668}'),
    ('\u{267B}', '\u{267B}'), ('\u{267E}', '\u{267F}'), ('\u{2692}', '\u{2697}'),
    ('\u{2699}', '\u{2699}'), ('\u{269B}', '\u{269C}'), ('\u{26A0}', '\u{26A1}'),
    ('\u{26A7}', '\u{26A7}'), ('\u{26AA}', '\u{26AB}'), ('\u{26B0}', '\u{26B1}'),
    ('\u{26BD}', '\u{26BE}'), ('\u{26C4}', '\u{26C5}'), ('\u{26C8}', '\u{26C8}'),
    ('\u{26CE}', '\u{26CF}'), ('\u{26D1}', '\u{26D1}'), ('\u{26D3}', '\u{26D4}'),
    ('\u{26E9}', '\u{26EA}'), ('\u{26F0}', '\u{26F5}'), ('\u{26F7}', '\u{26FA}'),
    ('\u{26FD}', '\u{26FD}'), ('\u{2702}', '\u{2702}'), ('\u{2705}', '\u{2705}'),
    ('\u{2708}', '\u{270D}'), ('\u{270F}', '\u{270F}'), ('\u{2712}', '\u{2712}'),
    ('\u{2714}', '\u{2714}'), ('\u{2716}', '\u{2716}'), ('\u{271D}', '\u{271D}'),
    ('\u{2721}', '\u{2721}'), ('\u{2728}', '\u{2728}'), ('\u{2733}', '\u{2734}'),
    ('\u{2744}', '\u{2744}'), ('\u{2747}', '\u{2747}'), ('\u{274C}', '\u{274C}'),
    ('\u{274E}', '\u{274E}'), ('\u{2753}', '\u{2755}'), ('\u{2757}', '\u{2757}'),
    ('\u{2763}', '\u{2764}'), ('\u{2795}', '\u{2797}'), ('\u{27A1}', '\u{27A1}'),
    ('\u{27B0}', '\u{27B0}'), ('\u{27BF}', '\u{27BF}'), ('\u{2934}', '\u{2935}'),
    ('\u{2B05}', '\u{2B07}'), ('\u{2B1B}', '\u{2B1C}'), ('\u{2B50}', '\u{2B50}'),
    ('\u{2B55}', '\u{2B55}'), ('\u{3030}', '\u{3030}'), ('\u{303D}', '\u{303D}'),
    ('\u{3297}', '\u{3297}'), ('\u{3299}', '\u{3299}'), ('\u{1F004}', '\u{1F004}'),
    ('\u{1F0CF}', '\u{1F0CF}'), ('\u{1F170}', '\u{1F171}'), ('\u{1F17E}', '\u{1F17F}'),
    ('\u{1F18E}', '\u{1F18E}'), ('\u{1F191}', '\u{1F19A}'), ('\u{1F1E6}', '\u{1F1FF}'),
    ('\u{1F201}', '\u{1F202}'), ('\u{1F21A}', '\u{1F21A}'), ('\u{1F22F}', '\u{1F22F}'),
    ('\u{1F232}', '\u{1F23A}'), ('\u{1F250}', '\u{1F251}'), ('\u{1F300}', '\u{1F321}'),
    ('\u{1F324}', '\u{1F393}'), ('\u{1F396}', '\u{1F397}'), ('\u{1F399}', '\u{1F39B}'),
    ('\u{1F39E}', '\u{1F3F0}'), ('\u{1F3F3}', '\u{1F3F5}'), ('\u{1F3F7}', '\u{1F4FD}'),
    ('\u{1F4FF}', '\u{1F53D}'), ('\u{1F549}', '\u{1F54E}'), ('\u{1F550}', '\u{1F567}'),
    ('\u{1F56F}', '\u{1F570}'), ('\u{1F573}', '\u{1F57A}'), ('\u{1F587}', '\u{1F587}'),
    ('\u{1F58A}', '\u{1F58D}'), ('\u{1F590}', '\u{1F590}'), ('\u{1F595}', '\u{1F596}'),
    ('\u{1F5A4}', '\u{1F5A5}'), ('\u{1F5A8}', '\u{1F5A8}'), ('\u{1F5B1}', '\u{1F5B2}'),
    ('\u{1F5BC}', '\u{1F5BC}'), ('\u{1F5C2}', '\u{1F5C4}'), ('\u{1F5D1}', '\u{1F5D3}'),
    ('\u{1F5DC}', '\u{1F5DE}'), ('\u{1F5E1}', '\u{1F5E1}'), ('\u{1F5E3}', '\u{1F5E3}'),
    ('\u{1F5E8}', '\u{1F5E8}'), ('\u{1F5EF}', '\u{1F5EF}'), ('\u{1F5F3}', '\u{1F5F3}'),
    ('\u{1F5FA}', '\u{1F64F}'), ('\u{1F680}', '\u{1F6C5}'), ('\u{1F6CB}', '\u{1F6D2}'),
    ('\u{1F6D5}', '\u{1F6D9}'), ('\u{1F6DC}', '\u{1F6E5}'), ('\u{1F6E9}', '\u{1F6E9}'),
    ('\u{1F6EB}', '\u{1F6EC}'), ('\u{1F6F0}', '\u{1F6F0}'), ('\u{1F6F3}', '\u{1F6FC}'),
    ('\u{1F7E0}', '\u{1F7EB}'), ('\u{1F7F0}', '\u{1F7F0}'), ('\u{1F90C}', '\u{1F93A}'),
    ('\u{1F93C}', '\u{1F945}'), ('\u{1F947}', '\u{1F9FF}'), ('\u{1FA70}', '\u{1FA7C}'),
    ('\u{1FA80}', '\u{1FAC6}'), ('\u{1FAC8}', '\u{1FAC8}'), ('\u{1FACC}', '\u{1FADD}'),
    ('\u{1FADF}', '\u{1FAEB}'), ('\u{1FAEF}', '\u{1FAFA}'),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ranges_are_in_order() {
        for ranges in [ARABIC, VIRAMAS, UNSPACED_SCRIPTS, JOINED_SCRIPTS, EMOJI] {
            assert!(ranges.iter().all(|(first, last)| first <= last));
            assert!(ranges.windows(2).all(|pair| pair[0].1 < pair[1].0));
        }
        for emoji in "😀👩💻❤♂🏽🇩©⛄㊗".chars() {
            assert!(is_emoji(emoji), "{emoji:?}");
        }
        for other in "a1#*é日あم★".chars() {
            assert!(!is_emoji(other), "{other:?}");
        }
    }
}
