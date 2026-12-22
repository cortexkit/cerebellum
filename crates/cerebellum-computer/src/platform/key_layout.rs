//! Which key a macOS shortcut is sent with, and which shortcuts are refused.
//!
//! A macOS key event carries a position on the keyboard, and the system turns
//! it into a character with the person's keyboard layout. The position that has
//! `A` on a US keyboard types `Q` on a French one, so sending the US position
//! would make Command-A quit the application. A name such as `a` therefore
//! means the key that types this character in the layout in use.
//!
//! The refusal of a session-ending shortcut looks at the key that is really
//! sent, not only at its name, for the same reason.

use super::blocked_chord::{
    blocked_chord, BlockedChord, BlockedChordPlatform, BLOCKED_CHORDS, MENU_FOCUS,
};
use super::synthetic::{SyntheticKey, SyntheticKeyModifiers};

/// The reason word of a shortcut refused because no layout could be read.
pub const LAYOUT_UNREADABLE: &str = "keyboard_layout_unreadable";

const STATES: usize = 16;
const KEY_CODES: usize = 128;
const HEADER: &[u8; 4] = b"CL1\n";

/// The keys whose name is a character. Every other key keeps its position in
/// each layout, the keypad included.
const CHARACTER_KEYS: &[(SyntheticKey, char)] = &[
    (SyntheticKey::A, 'a'),
    (SyntheticKey::B, 'b'),
    (SyntheticKey::C, 'c'),
    (SyntheticKey::D, 'd'),
    (SyntheticKey::E, 'e'),
    (SyntheticKey::F, 'f'),
    (SyntheticKey::G, 'g'),
    (SyntheticKey::H, 'h'),
    (SyntheticKey::I, 'i'),
    (SyntheticKey::J, 'j'),
    (SyntheticKey::K, 'k'),
    (SyntheticKey::L, 'l'),
    (SyntheticKey::M, 'm'),
    (SyntheticKey::N, 'n'),
    (SyntheticKey::O, 'o'),
    (SyntheticKey::P, 'p'),
    (SyntheticKey::Q, 'q'),
    (SyntheticKey::R, 'r'),
    (SyntheticKey::S, 's'),
    (SyntheticKey::T, 't'),
    (SyntheticKey::U, 'u'),
    (SyntheticKey::V, 'v'),
    (SyntheticKey::W, 'w'),
    (SyntheticKey::X, 'x'),
    (SyntheticKey::Y, 'y'),
    (SyntheticKey::Z, 'z'),
    (SyntheticKey::Digit0, '0'),
    (SyntheticKey::Digit1, '1'),
    (SyntheticKey::Digit2, '2'),
    (SyntheticKey::Digit3, '3'),
    (SyntheticKey::Digit4, '4'),
    (SyntheticKey::Digit5, '5'),
    (SyntheticKey::Digit6, '6'),
    (SyntheticKey::Digit7, '7'),
    (SyntheticKey::Digit8, '8'),
    (SyntheticKey::Digit9, '9'),
    (SyntheticKey::Section, '§'),
    (SyntheticKey::Equal, '='),
    (SyntheticKey::Minus, '-'),
    (SyntheticKey::LeftBracket, '['),
    (SyntheticKey::RightBracket, ']'),
    (SyntheticKey::Quote, '\''),
    (SyntheticKey::Semicolon, ';'),
    (SyntheticKey::Backslash, '\\'),
    (SyntheticKey::Comma, ','),
    (SyntheticKey::Period, '.'),
    (SyntheticKey::Slash, '/'),
    (SyntheticKey::Grave, '`'),
];

/// The character that names the key, or `None` for a key that has the same
/// position in every layout.
pub fn key_character(key: SyntheticKey) -> Option<char> {
    CHARACTER_KEYS
        .iter()
        .find(|(named, _)| *named == key)
        .map(|(_, character)| *character)
}

/// What each key code types in one keyboard layout, with each combination of
/// Command, Shift, Option and Control.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyboardLayout {
    /// [`KEY_CODES`] UTF-16 units for each modifier state; zero for a key that
    /// types nothing or more than one unit.
    characters: Vec<u16>,
}

impl std::fmt::Debug for KeyboardLayout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("KeyboardLayout")
            .finish_non_exhaustive()
    }
}

/// The table's index of a modifier state: Command is bit 0, Shift 1, Option 2
/// and Control 3.
fn state_index(modifiers: SyntheticKeyModifiers) -> usize {
    usize::from(modifiers.command)
        | usize::from(modifiers.shift) << 1
        | usize::from(modifiers.option) << 2
        | usize::from(modifiers.control) << 3
}

impl KeyboardLayout {
    /// `None` unless there is one unit for every key code in every state.
    pub fn from_characters(characters: Vec<u16>) -> Option<Self> {
        (characters.len() == STATES * KEY_CODES).then_some(Self { characters })
    }

    /// The bytes in which one copy of this program hands a layout to another.
    pub fn encode(&self) -> Vec<u8> {
        HEADER
            .iter()
            .copied()
            .chain(self.characters.iter().flat_map(|unit| unit.to_le_bytes()))
            .collect()
    }

    pub const ENCODED_LENGTH: usize = HEADER.len() + STATES * KEY_CODES * 2;

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (units, []) = bytes.strip_prefix(HEADER)?.as_chunks::<2>() else {
            return None;
        };
        Self::from_characters(units.iter().map(|unit| u16::from_le_bytes(*unit)).collect())
    }

    /// The character this key types with exactly these modifiers.
    fn typed(&self, key_code: u16, modifiers: SyntheticKeyModifiers) -> Option<char> {
        let index = state_index(modifiers) * KEY_CODES + usize::from(key_code);
        let unit = *self.characters.get(index)?;
        (unit != 0)
            .then(|| char::from_u32(u32::from(unit)))
            .flatten()
    }

    /// The key that types `character` with exactly these modifiers, whatever
    /// its case. The US position wins when several keys do.
    fn key_typing(
        &self,
        character: char,
        modifiers: SyntheticKeyModifiers,
        position: u16,
    ) -> Option<u16> {
        // The main block of the keyboard, and the two extra keys of a Japanese
        // one. The keypad's digits have names of their own.
        const RETURN_TAB_SPACE: [u16; 3] = [0x24, 0x30, 0x31];
        std::iter::once(position)
            .chain(0..=0x32)
            .chain([0x5d, 0x5e])
            .filter(|key_code| !RETURN_TAB_SPACE.contains(key_code))
            .find(|key_code| {
                self.typed(*key_code, modifiers)
                    .is_some_and(|typed| typed.to_ascii_lowercase() == character)
            })
    }
}

/// Why a shortcut is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRefusal {
    /// It is on the list of refused shortcuts, by its name or by what the key
    /// types.
    Blocked(&'static BlockedChord),
    /// The layout can't be read, and with these modifiers some character is on
    /// the list.
    LayoutUnreadable,
}

impl KeyRefusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Blocked(blocked) => blocked.reason,
            Self::LayoutUnreadable => LAYOUT_UNREADABLE,
        }
    }
}

/// The modifiers that choose between the characters printed on a key. With
/// Option a letter key types another character and with Control a control
/// character, in every layout, so a shortcut with either still names the
/// character that the key types without them.
fn choosing_modifiers(modifiers: SyntheticKeyModifiers) -> SyntheticKeyModifiers {
    SyntheticKeyModifiers {
        option: false,
        control: false,
        ..modifiers
    }
}

/// The keys that a typed character can mean in a shortcut. With Control a
/// letter arrives as a control character, two of which are also Backspace and
/// Escape.
fn keys_meant(typed: char, control: bool) -> impl Iterator<Item = SyntheticKey> {
    let letter = match typed {
        '\u{1}'..='\u{1a}' if control => char::from(b'a' - 1 + typed as u8),
        _ => typed.to_ascii_lowercase(),
    };
    let editing = match typed {
        '\u{8}' | '\u{7f}' => Some(SyntheticKey::Backspace),
        '\u{1b}' => Some(SyntheticKey::Escape),
        _ => None,
    };
    CHARACTER_KEYS
        .iter()
        .find(|(_, character)| *character == letter)
        .map(|(key, _)| *key)
        .into_iter()
        .chain(editing.filter(|_| !control))
}

/// The key code to send for `key` with `modifiers`, or why nothing is sent.
///
/// `position` is the key's code on a US keyboard. It is sent when no key types
/// the character with these modifiers: a digit that needs Shift on a French
/// keyboard is still the key that has it printed, and adding Shift would make
/// another shortcut. The refusal check then looks at what that key types.
pub fn key_code_to_send(
    layout: Option<&KeyboardLayout>,
    key: SyntheticKey,
    modifiers: SyntheticKeyModifiers,
    position: u16,
) -> Result<u16, KeyRefusal> {
    if let Some(blocked) = blocked_chord(modifiers, key, BlockedChordPlatform::MacOs) {
        return Err(KeyRefusal::Blocked(blocked));
    }
    let Some(character) = key_character(key) else {
        return Ok(position);
    };
    let Some(layout) = layout else {
        // Any character key could be the listed one, also in a layout somebody
        // made that has Escape or Delete on such a key.
        let listed = BLOCKED_CHORDS.iter().any(|blocked| {
            blocked.platform == BlockedChordPlatform::MacOs
                && blocked.reason != MENU_FOCUS
                && blocked.modifiers == modifiers
        });
        return if listed {
            Err(KeyRefusal::LayoutUnreadable)
        } else {
            Ok(position)
        };
    };
    let choosing = choosing_modifiers(modifiers);
    let key_code = [modifiers, choosing]
        .into_iter()
        .find_map(|state| layout.key_typing(character, state, position))
        .unwrap_or(position);
    [SyntheticKeyModifiers::NONE, choosing, modifiers]
        .into_iter()
        .filter_map(|state| Some((layout.typed(key_code, state)?, state.control)))
        .flat_map(|(typed, control)| keys_meant(typed, control))
        .find_map(|meant| blocked_chord(modifiers, meant, BlockedChordPlatform::MacOs))
        .map_or(Ok(key_code), |blocked| Err(KeyRefusal::Blocked(blocked)))
}

#[cfg(test)]
mod tests;
