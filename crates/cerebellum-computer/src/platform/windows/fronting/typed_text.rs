//! Which keys typed text is sent as, and in which pieces and steps.
//!
//! A real key carries its own meaning in its message, but only without Shift.
//! An app can take all waiting messages first and ask what they mean later. A
//! key pressed with Shift then arrives without it, because Shift is up again by
//! that time. A character sent as a Unicode packet arrives as the character of
//! the last packet, so 32 packets in a row can arrive as 32 times the last one.
//!
//! So text never presses Shift. Characters that a key makes alone go out
//! together as real keys. The other characters normally go as single packets
//! after the app has shown what came before. Long runs that the layout can't
//! type use batches instead, whose text a caret check alone can't confirm.

use std::ops::RangeInclusive;
use unicode_segmentation::UnicodeSegmentation;

pub(super) const PIECE_MAX_UTF16: usize = 32;
/// How many characters that the layout can't type are sent one at a time.
pub(super) const FOREIGN_MAX: usize = 200;

pub(super) const RETURN: u8 = 0x0D;
/// Every key that text is typed with: space, digits, letters and the keys that
/// differ between layouts. What a stopped call may have left down is released
/// from this list, so a key outside it is never pressed for text.
pub(super) const TEXT_KEYS: [RangeInclusive<u8>; 6] = [
    0x20..=0x20,
    0x30..=0x39,
    0x41..=0x5A,
    0xBA..=0xC2,
    0xDB..=0xDF,
    0xE2..=0xE2,
];

/// `\r\n` is one line break, and so is either character alone. Windows gets
/// each of them as the Return key.
const LINE_BREAK: [char; 2] = ['\n', '\r'];

/// Whether `text` holds nothing but characters that can be typed as text.
///
/// An app can act on a control character instead of entering it: a plain
/// Windows field takes 0x16 as a paste. A Tab and a line break are the two that
/// a person types into a field as well.
pub fn text_typable(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c.is_control() && c != '\t' && !LINE_BREAK.contains(&c))
}

/// Refuse a text that can't be typed on any keyboard.
pub(super) fn check_text(text: &str) -> Result<(), &'static str> {
    if text.is_empty() {
        Err("input_empty")
    } else if !text_typable(text) {
        Err("character_not_typable")
    } else if text
        .graphemes(true)
        .any(|grapheme| grapheme.encode_utf16().count() > PIECE_MAX_UTF16)
    {
        Err("grapheme_too_long")
    } else {
        Ok(())
    }
}

/// What decides how text is sent, read again before each piece.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Keyboard {
    /// The layout of the thread that has the focus.
    pub(super) layout: Option<usize>,
    /// An input method may take the keys and make something else of them.
    pub(super) input_method: bool,
    pub(super) caps_lock: bool,
}

/// What Windows says about the keys of a layout.
pub(super) trait LayoutKeys {
    /// The key that makes `unit`, with its modifiers: 1 is Shift alone.
    fn key_for(&self, layout: usize, unit: u16) -> Option<(u8, u8)>;
    /// The one unit that this key makes without a modifier. An accent that waits
    /// for the next key makes none.
    fn character(&self, layout: usize, key: u8) -> Option<u16>;
}

/// The press or the release of a key, or of a character sent without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stroke {
    Key { key: u8, up: bool },
    Unit { unit: u16, up: bool },
}

impl Stroke {
    fn tap(key: u8) -> [Self; 2] {
        [false, true].map(|up| Self::Key { key, up })
    }
}

/// What goes out in one call. The next step waits until the caret has moved by
/// this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Step {
    /// Where in the text it begins, in bytes. The units of one character all
    /// name its beginning.
    pub(super) from: usize,
    /// UTF-16 units, without a line break.
    pub(super) units: usize,
    pub(super) strokes: Vec<Stroke>,
    /// The next step continues the same character.
    pub(super) unfinished: bool,
    foreign: bool,
    /// Contains multiple packets sent together to keep long text moving.
    pub(super) batched: bool,
}

impl Step {
    fn is_packet(&self) -> bool {
        matches!(self.strokes.first(), Some(Stroke::Unit { .. }))
    }
}

/// What is sent while the app is in front once, into the field that was looked
/// at before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TextPiece {
    pub(super) steps: Vec<Step>,
    pub(super) newline: bool,
}

impl TextPiece {
    fn units(&self) -> usize {
        self.steps.iter().map(|step| step.units).sum()
    }

    fn press(&mut self, from: usize, units: usize, keys: impl IntoIterator<Item = u8>) {
        let strokes = keys.into_iter().flat_map(Stroke::tap);
        match self.steps.last_mut().filter(|step| !step.is_packet()) {
            Some(run) => {
                run.units += units;
                run.strokes.extend(strokes);
            }
            None => self.steps.push(Step {
                from,
                units,
                strokes: strokes.collect(),
                unfinished: false,
                foreign: false,
                batched: false,
            }),
        }
    }

    fn send_alone(&mut self, from: usize, units: &[u16], foreign: bool) {
        for (at, unit) in units.iter().enumerate() {
            self.steps.push(Step {
                from,
                units: 1,
                strokes: [false, true]
                    .map(|up| Stroke::Unit { unit: *unit, up })
                    .to_vec(),
                unfinished: at + 1 != units.len(),
                foreign,
                batched: false,
            });
        }
    }
}

/// How one UTF-16 unit is typed on a keyboard.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Typed {
    Key(u8),
    /// The layout has it, with Shift.
    Shifted,
    /// AltGr and Control are among these, because another program can have a
    /// shortcut on them.
    Foreign,
}

fn typed(unit: u16, keyboard: Keyboard, keys: &impl LayoutKeys) -> Typed {
    let Some(layout) = keyboard.layout else {
        return Typed::Foreign;
    };
    match keys.key_for(layout, unit) {
        Some((key, 0))
            if TEXT_KEYS.iter().any(|range| range.contains(&key))
                && keys.character(layout, key) == Some(unit) =>
        {
            Typed::Key(key)
        }
        Some((_, 1)) => Typed::Shifted,
        _ => Typed::Foreign,
    }
}

/// Cut `text` from byte `from` on into the pieces that suit this keyboard.
///
/// `text` has passed [`check_text`].
pub(super) fn split_text(
    text: &str,
    from: usize,
    keyboard: Keyboard,
    keys: &impl LayoutKeys,
) -> Vec<TextPiece> {
    let mut pieces = Vec::new();
    let mut piece = TextPiece {
        steps: Vec::new(),
        newline: false,
    };
    let mut foreign = 0;
    for (index, grapheme) in text[from..].grapheme_indices(true) {
        let index = from + index;
        let units: Vec<u16> = grapheme.encode_utf16().collect();
        let mut end_piece = |piece: &mut TextPiece| {
            let empty = TextPiece {
                steps: Vec::new(),
                newline: false,
            };
            pieces.push(std::mem::replace(piece, empty));
        };
        if piece.units() + units.len() > PIECE_MAX_UTF16 {
            end_piece(&mut piece);
        }
        if grapheme.ends_with(LINE_BREAK) {
            // Both EDIT and RichEdit insert their native line ending on Return.
            piece.press(index, 0, [RETURN]);
            piece.newline = true;
        } else {
            let typed: Vec<_> = units
                .iter()
                .map(|unit| typed(*unit, keyboard, keys))
                .collect();
            let lacks_key = grapheme != "\t" && typed.contains(&Typed::Foreign);
            let real: Option<Vec<u8>> = if keyboard.input_method || keyboard.caps_lock {
                None
            } else {
                typed
                    .iter()
                    .map(|typed| match typed {
                        Typed::Key(key) => Some(*key),
                        _ => None,
                    })
                    .collect()
            };
            match real {
                Some(real) => piece.press(index, units.len(), real),
                None => piece.send_alone(index, &units, lacks_key),
            }
            if lacks_key {
                foreign += 1;
            }
        }
        // An app can take a Tab as a move to its next field, which may be a
        // password field, and Return can do the same or open a dialog. The
        // focus is read before each piece, so nothing that follows them is sent
        // before the field was looked at again.
        if piece.newline || grapheme == "\t" {
            end_piece(&mut piece);
        }
    }
    if !piece.steps.is_empty() {
        pieces.push(piece);
    }
    if foreign > FOREIGN_MAX {
        for piece in &mut pieces {
            piece.steps = merge_packets(std::mem::take(&mut piece.steps), true);
        }
    }
    pieces
}

/// The steps of a piece for a field that shows no caret. Nothing can be waited
/// for there, so packets that follow each other go out together as well.
pub(super) fn without_waiting(steps: Vec<Step>) -> Vec<Step> {
    merge_packets(steps, false)
}

fn merge_packets(steps: Vec<Step>, foreign_only: bool) -> Vec<Step> {
    let mut merged: Vec<Step> = Vec::new();
    for step in steps {
        match merged.last_mut() {
            Some(last)
                if last.is_packet()
                    && step.is_packet()
                    && (!foreign_only || (last.foreign && step.foreign)) =>
            {
                last.units += step.units;
                last.strokes.extend(step.strokes);
                last.unfinished = step.unfinished;
                last.batched |= foreign_only || step.batched;
            }
            _ => merged.push(step),
        }
    }
    merged
}

/// The releases of everything that text may have left down, whichever layout it
/// was typed on.
pub(super) fn text_releases() -> Vec<Stroke> {
    let keys = TEXT_KEYS.into_iter().flatten().chain([RETURN]);
    keys.map(|key| Stroke::Key { key, up: true })
        // Windows counts every packet as the same key.
        .chain([Stroke::Unit { unit: 0, up: true }])
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Letters, digits and a few signs of a German keyboard. `^` is an accent
    /// that waits for the next key, and `€` and `@` need AltGr.
    pub(in crate::platform::windows) struct German;

    pub(in crate::platform::windows) const GERMAN: usize = 0x0407_0407;

    impl LayoutKeys for German {
        fn key_for(&self, layout: usize, unit: u16) -> Option<(u8, u8)> {
            assert_eq!(layout, GERMAN);
            let c = char::from_u32(u32::from(unit))?;
            Some(match c {
                ' ' | '0'..='9' => (c as u8, 0),
                'a'..='z' => (c.to_ascii_uppercase() as u8, 0),
                'A'..='Z' => (c as u8, 1),
                '!' => (b'1', 1),
                '?' => (0xDB, 1),
                ',' => (0xBC, 0),
                ':' => (0xBE, 1),
                '.' => (0xBE, 0),
                'ä' => (0xDE, 0),
                'Ä' => (0xDE, 1),
                '^' => (0xDC, 0),
                '€' => (b'E', 6),
                '@' => (b'Q', 6),
                '{' => (b'7', 6),
                '}' => (b'0', 6),
                // On the number pad, which text isn't typed with.
                '/' => (0x6F, 0),
                '\t' => (0x09, 0),
                _ => return None,
            })
        }
        fn character(&self, layout: usize, key: u8) -> Option<u16> {
            (0..=0xFFFF).find(|unit| {
                *unit != u16::from(b'^') && self.key_for(layout, *unit) == Some((key, 0))
            })
        }
    }

    pub(in crate::platform::windows) const PLAIN: Keyboard = Keyboard {
        layout: Some(GERMAN),
        input_method: false,
        caps_lock: false,
    };

    fn split(text: &str, keyboard: Keyboard) -> Vec<TextPiece> {
        split_text(text, 0, keyboard, &German)
    }

    /// The steps of each piece as text, with `[]` around a packet. The units of
    /// one character are shown as one.
    fn shown(text: &str, keyboard: Keyboard) -> Vec<Vec<String>> {
        let pieces = split(text, keyboard);
        let starts: Vec<usize> = pieces
            .iter()
            .flat_map(|p| &p.steps)
            .map(|s| s.from)
            .collect();
        let end = |from: usize| {
            let next = starts.iter().find(|start| **start > from);
            next.copied().unwrap_or(text.len())
        };
        let steps = |piece: &TextPiece| {
            piece
                .steps
                .iter()
                .filter(|step| !step.unfinished)
                .map(|step| {
                    let part = &text[step.from..end(step.from)];
                    let packet = matches!(step.strokes[0], Stroke::Unit { .. });
                    if packet {
                        format!("[{part}]")
                    } else {
                        part.to_owned()
                    }
                })
                .collect()
        };
        pieces.iter().map(steps).collect()
    }

    #[test]
    fn windows_character_the_layout_lacks_is_a_step_of_its_own() {
        assert_eq!(
            shown("grüße é ä.", PLAIN),
            [["gr", "[ü]", "[ß]", "e ", "[é]", " ä."]]
        );
    }

    #[test]
    fn windows_altgr_accents_and_other_keys_are_never_pressed_for_text() {
        assert_eq!(
            shown("a€b@c^d/e", PLAIN),
            [["a", "[€]", "b", "[@]", "c", "[^]", "d", "[/]", "e"]]
        );
    }

    #[test]
    fn windows_text_never_presses_shift() {
        assert_eq!(
            shown("Wer? ÄB!", PLAIN),
            [["[W]", "er", "[?]", " ", "[Ä]", "[B]", "[!]"]]
        );
        for piece in split("The QUICK Fox!\n", PLAIN) {
            for stroke in piece.steps.iter().flat_map(|step| &step.strokes) {
                if let Stroke::Key { key, .. } = stroke {
                    assert!(![0x10, 0xA0, 0xA1].contains(key), "{stroke:?}");
                }
            }
        }
    }

    #[test]
    fn windows_caps_lock_an_input_method_or_an_unknown_layout_send_no_letter_key() {
        for keyboard in [
            Keyboard {
                caps_lock: true,
                ..PLAIN
            },
            Keyboard {
                input_method: true,
                ..PLAIN
            },
            Keyboard {
                layout: None,
                ..PLAIN
            },
        ] {
            assert_eq!(
                shown("a1\nB", keyboard),
                [vec!["[a]", "[1]", "\n"], vec!["[B]"]],
                "{keyboard:?}"
            );
        }
    }

    #[test]
    fn windows_every_key_that_text_presses_is_in_the_releases() {
        let releases = text_releases();
        for piece in split("the 3 ä.\n€\t", PLAIN) {
            for stroke in piece.steps.iter().flat_map(|step| &step.strokes) {
                match *stroke {
                    Stroke::Key { key, .. } => {
                        assert!(releases.contains(&Stroke::Key { key, up: true }), "{key:x}");
                    }
                    Stroke::Unit { .. } => assert!(releases
                        .iter()
                        .any(|release| matches!(release, Stroke::Unit { up: true, .. }))),
                }
            }
        }
    }

    #[test]
    fn windows_character_of_several_units_stays_whole_and_goes_unit_by_unit() {
        for (cluster, units) in [("👩\u{200D}💻", 5), ("🇳🇱", 4), ("e\u{301}", 2)] {
            let text = format!("{}{cluster}z", "a".repeat(31));
            let pieces = split(&text, PLAIN);
            assert_eq!((pieces.len(), pieces[0].units()), (2, 31));
            let (last, first) = pieces[1].steps[..units].split_last().unwrap();
            assert!(first.iter().all(|step| step.unfinished && step.units == 1));
            assert!(!last.unfinished && last.from == 31);
        }
    }

    #[test]
    fn windows_pieces_hold_at_most_32_units_and_end_at_a_line_break_or_tab() {
        let lengths = |text: &str| -> Vec<_> {
            split(text, PLAIN)
                .iter()
                .map(|piece| (piece.units(), piece.newline))
                .collect()
        };
        for full in ["a", "É"] {
            let full = full.repeat(32);
            assert_eq!(lengths(&format!("{full}b")), [(32, false), (1, false)]);
            assert_eq!(lengths(&format!("{full}\n")), [(32, false), (0, true)]);
        }
        assert_eq!(lengths("a\rb"), [(1, true), (1, false)]);
        assert_eq!(lengths("a\n\r\nb\r"), [(1, true), (0, true), (1, true)]);
        assert_eq!(
            lengths("user\tsecret\t\tx"),
            [5, 7, 1, 1].map(|units| (units, false))
        );
        // Return is one press, whichever line break the text has.
        for text in ["ab\r", "ab\n", "ab\r\n"] {
            let strokes = &split(text, PLAIN)[0].steps[0].strokes;
            assert_eq!(strokes[4..], Stroke::tap(RETURN), "{text:?}");
        }
    }

    /// How often the app comes to the front on a computer that isn't busy.
    #[test]
    fn windows_ordinary_text_needs_one_piece_for_each_32_characters() {
        assert_eq!(
            shown("Written by Ufuk.", PLAIN),
            [["[W]", "ritten by ", "[U]", "fuk."]]
        );
        let paragraph = "The report is ready. It shows what changed in March: two rooms were \
                         painted, the lamp in the hall was replaced and Anna ordered new chairs. \
                         They arrive on Tuesday. Please open the door for the driver, sign the \
                         paper and put the chairs next to the window. The old ones can stay in \
                         the cellar till May.";
        assert_eq!(paragraph.len(), 300);
        assert_eq!(split(paragraph, PLAIN).len(), 10);
    }

    #[test]
    fn windows_only_batches_past_the_foreign_character_limit() {
        let text = |count: usize| format!("{}{}", "Word ".repeat(100), "é".repeat(count));
        let batched = |text: &str| {
            split(text, PLAIN)
                .into_iter()
                .flat_map(|piece| piece.steps)
                .filter(|step| step.batched)
                .map(|step| step.units)
                .sum::<usize>()
        };
        assert_eq!(batched(&text(200)), 0);
        assert_eq!(batched(&text(201)), 201);
    }

    #[test]
    fn windows_long_text_with_caps_lock_or_an_input_method_stays_paced() {
        let text = "Word 12 ".repeat(384);
        for keyboard in [
            Keyboard {
                caps_lock: true,
                ..PLAIN
            },
            Keyboard {
                input_method: true,
                ..PLAIN
            },
        ] {
            let pieces = split(&text, keyboard);
            let steps: Vec<_> = pieces.iter().flat_map(|piece| &piece.steps).collect();
            assert_eq!(steps.len(), text.len(), "{keyboard:?}");
            assert!(steps
                .iter()
                .all(|step| step.is_packet() && step.units == 1 && !step.batched));
        }
    }

    #[test]
    fn windows_rest_of_a_text_is_split_for_the_keyboard_it_meets() {
        let text = "aé bcé";
        let rest = split_text(text, "aé ".len(), PLAIN, &German);
        let starts: Vec<_> = rest[0].steps.iter().map(|step| step.from).collect();
        assert_eq!(starts, ["aé ".len(), "aé bc".len()]);
    }

    #[test]
    fn windows_field_without_a_caret_gets_one_kind_of_key_per_step() {
        let steps = split("ab😀Cde", PLAIN).remove(0).steps;
        assert_eq!(steps.len(), 5);
        let merged = without_waiting(steps);
        assert_eq!(
            merged.iter().map(|step| step.units).collect::<Vec<_>>(),
            [2, 3, 2]
        );
        assert!(merged.iter().all(|step| !step.unfinished));
    }

    #[test]
    fn overlong_grapheme_refuses_the_entire_text() {
        let text = format!("already a piece\nx{}", "\u{301}".repeat(32));
        assert_eq!(check_text(&text), Err("grapheme_too_long"));
        assert_eq!(check_text(""), Err("input_empty"));
    }

    #[test]
    fn windows_control_characters_are_refused_before_the_first_piece() {
        for c in (0..=0x9F_u8).map(char::from).filter(|c| c.is_control()) {
            let checked = check_text(&format!("name{c}secret"));
            if matches!(c, '\t' | '\n' | '\r') {
                assert!(checked.is_ok(), "{c:?}");
            } else {
                assert_eq!(checked, Err("character_not_typable"), "{c:?}");
            }
        }
        // The edges of the ranges, and characters that only format text.
        assert!(check_text(" ~\u{A0}\u{200D}\u{AD}é").is_ok());
    }
}
