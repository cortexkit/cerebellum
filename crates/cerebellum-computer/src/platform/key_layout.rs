//! Which key a macOS shortcut is sent with, and which shortcuts are refused.
//!
//! A macOS key event carries a position on the keyboard, and the system turns
//! it into a character with the person's keyboard layout. The position that has
//! `A` on a US keyboard types `Q` on a French one, so sending the US position
//! would make Command-A quit the application. A name such as `a` therefore
//! means the key that types this character in the layout in use.
//!
//! The refusal of a session-ending shortcut looks at the key that is really
//! sent, not only at its name, for the same reason. And it looks at that key in
//! every layout of the person's input menu: macOS can switch the layout when an
//! application comes to the front, after the current one was read and before the
//! application reads its key. An input method such as Pinyin isn't a layout, and
//! macOS doesn't say which one it types with. So while one is in the menu, the
//! key is looked at in the layouts that macOS ships for input methods, too.

use super::blocked_chord::{blocked_chord, BlockedChord, BlockedChordPlatform};
use super::synthetic::{SyntheticKey, SyntheticKeyModifiers};

/// The reason word of a shortcut refused because no layout could be read.
pub const LAYOUT_UNREADABLE: &str = "keyboard_layout_unreadable";

/// The reason word of a shortcut refused because macOS may switch to a layout
/// in which its key is another shortcut.
pub const LAYOUT_MAY_SWITCH: &str = "keyboard_layout_may_switch";

/// The reason word of a shortcut refused because the person gave it to a command
/// of the Apple menu.
pub const APPLE_MENU_COMMAND: &str = "apple_menu_command";

const STATES: usize = 16;
const KEY_CODES: usize = 128;
const HEADER: &[u8; 4] = b"CL3\n";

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

/// The layouts of the person's input menu, the one in use, and those that an
/// input method in the menu can type with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardLayouts {
    /// Those of the menu and the one in use come first.
    layouts: Vec<KeyboardLayout>,
    in_menu: usize,
    current: usize,
    follows_document: bool,
}

impl KeyboardLayouts {
    /// Far more than a person has in the input menu.
    pub const MAXIMUM: usize = 16;
    /// The most layouts to add for input methods. macOS 27 ships 28 for its own,
    /// and the US layout counts, too.
    pub const INPUT_METHOD_MAXIMUM: usize = 48;
    /// The bytes before the first layout. They give the length of the rest, which
    /// is 4 KiB for each layout, so one copy of this program never reads more
    /// than 256 KiB and this start from another.
    pub const START_LENGTH: usize = HEADER.len() + 4;

    /// `follows_document` says whether macOS switches by itself to the layout a
    /// document was last used with; `None`, when that can't be read, counts as
    /// yes. An input method can use a layout that is not in the menu, so
    /// `current` need not be one of `enabled`. `None` for more than
    /// [`Self::MAXIMUM`] layouts. Whoever builds this for a shortcut also calls
    /// [`Self::with_input_methods`].
    pub fn new(
        current: KeyboardLayout,
        enabled: Vec<KeyboardLayout>,
        follows_document: Option<bool>,
    ) -> Option<Self> {
        let mut layouts = enabled;
        let position = layouts.iter().position(|layout| *layout == current);
        let current = position.unwrap_or_else(|| {
            layouts.push(current);
            layouts.len() - 1
        });
        (layouts.len() <= Self::MAXIMUM).then_some(Self {
            in_menu: layouts.len(),
            layouts,
            current,
            follows_document: follows_document.unwrap_or(true),
        })
    }

    /// Add the layouts that an input method can type with, unless the menu is
    /// known to have no input method. `None` when they are needed and `read`
    /// gives none or more than [`Self::INPUT_METHOD_MAXIMUM`]: the layout that
    /// macOS switches to is then unknown, as if the current one were unreadable.
    pub fn with_input_methods(
        mut self,
        in_menu: Option<bool>,
        read: impl FnOnce() -> Option<Vec<KeyboardLayout>>,
    ) -> Option<Self> {
        if in_menu == Some(false) {
            return Some(self);
        }
        let layouts = read()?;
        if layouts.is_empty() || layouts.len() > Self::INPUT_METHOD_MAXIMUM {
            return None;
        }
        for layout in layouts {
            if !self.layouts.contains(&layout) {
                self.layouts.push(layout);
            }
        }
        Some(self)
    }

    /// The layout in use.
    pub fn current(&self) -> &KeyboardLayout {
        &self.layouts[self.current]
    }

    /// The bytes in which one copy of this program hands the layouts to
    /// another.
    pub fn encode(&self) -> Vec<u8> {
        let start = [
            self.layouts.len() as u8,
            self.in_menu as u8,
            self.current as u8,
            u8::from(self.follows_document),
        ];
        let units = self.layouts.iter().flat_map(|layout| &layout.characters);
        HEADER
            .iter()
            .copied()
            .chain(start)
            .chain(units.flat_map(|unit| unit.to_le_bytes()))
            .collect()
    }

    /// The length of the whole answer that begins with these
    /// [`Self::START_LENGTH`] bytes, or `None` for the beginning of anything
    /// else.
    pub fn encoded_length(start: &[u8]) -> Option<usize> {
        let [layouts, in_menu, current, 0 | 1] = *start.strip_prefix(HEADER)? else {
            return None;
        };
        let [layouts, in_menu, current] = [layouts, in_menu, current].map(usize::from);
        let added = layouts.checked_sub(in_menu)?;
        (current < in_menu && in_menu <= Self::MAXIMUM && added <= Self::INPUT_METHOD_MAXIMUM)
            .then(|| Self::START_LENGTH + layouts * STATES * KEY_CODES * 2)
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (start, tables) = bytes.split_at_checked(Self::START_LENGTH)?;
        if Self::encoded_length(start)? != bytes.len() {
            return None;
        }
        let (units, []) = tables.as_chunks::<2>() else {
            return None;
        };
        let units: Vec<_> = units.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
        Some(Self {
            layouts: units
                .as_chunks::<{ STATES * KEY_CODES }>()
                .0
                .iter()
                .map(|table| KeyboardLayout::from_characters(table.to_vec()))
                .collect::<Option<_>>()?,
            in_menu: usize::from(start[HEADER.len() + 1]),
            current: usize::from(start[HEADER.len() + 2]),
            follows_document: start[HEADER.len() + 3] == 1,
        })
    }

    /// Whether this key is the same shortcut in every layout.
    fn agree_on(&self, key_code: u16, modifiers: SyntheticKeyModifiers) -> bool {
        let (menu, input_methods) = self.layouts.split_at(self.in_menu);
        let current = named_character(self.current(), key_code, modifiers);
        let without_shift = SyntheticKeyModifiers {
            shift: false,
            ..modifiers
        };
        let unshifted = named_character(self.current(), key_code, without_shift);
        self.layouts.len() == 1
            || current.is_some()
                && menu
                    .iter()
                    .all(|layout| named_character(layout, key_code, modifiers) == current)
                && input_methods.iter().all(|layout| {
                    let latin = latin_character(layout, key_code);
                    named_character(layout, key_code, modifiers) == current
                        || latin == current
                        || latin.is_some() && latin == unshifted
                })
    }
}

/// Why a shortcut is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRefusal {
    /// It is on the list of refused shortcuts, by its name or by what the key
    /// types.
    Blocked(&'static BlockedChord),
    /// The layout can't be read, so it isn't known which shortcut would be sent.
    LayoutUnreadable,
    /// macOS switches the layout by itself, and the key is another shortcut in
    /// one of the layouts.
    LayoutMaySwitch,
}

impl KeyRefusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Blocked(blocked) => blocked.reason,
            Self::LayoutUnreadable => LAYOUT_UNREADABLE,
            Self::LayoutMaySwitch => LAYOUT_MAY_SWITCH,
        }
    }
}

/// Whether a character key held with these modifiers is a command rather than
/// text.
pub(crate) fn is_shortcut(modifiers: SyntheticKeyModifiers) -> bool {
    modifiers.command || modifiers.control || modifiers.option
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

/// The letter a control character stands for: Control-A arrives as the first
/// one.
fn control_letter(typed: char) -> Option<char> {
    matches!(typed, '\u{1}'..='\u{1a}').then(|| char::from(b'a' - 1 + typed as u8))
}

/// The character that an application takes a shortcut with this key for. A
/// layout for another script types its own letters without Command, but may
/// still give Control its Latin ones.
fn named_character(
    layout: &KeyboardLayout,
    key_code: u16,
    modifiers: SyntheticKeyModifiers,
) -> Option<char> {
    let controlled = (modifiers.control && !modifiers.option)
        .then(|| layout.typed(key_code, modifiers).and_then(control_letter))
        .flatten();
    controlled.or_else(|| {
        layout
            .typed(key_code, choosing_modifiers(modifiers))
            .map(|typed| typed.to_ascii_lowercase())
    })
}

/// The character that names this key in a layout for input methods. Such a
/// layout often types another script, or other signs with Shift. It has the
/// Latin characters with Command, and an application that finds no shortcut for
/// the typed character does nothing. So only a key whose Latin character differs
/// can be another shortcut. It is the one without Shift, because the signs that
/// Shift gives differ between layouts in which the key is the same.
fn latin_character(layout: &KeyboardLayout, key_code: u16) -> Option<char> {
    let command = SyntheticKeyModifiers {
        command: true,
        ..SyntheticKeyModifiers::NONE
    };
    named_character(layout, key_code, command)
}

/// The keys that a typed character can mean in a shortcut. With Control a
/// letter arrives as a control character, two of which are also Backspace and
/// Escape.
fn keys_meant(typed: char, control: bool) -> impl Iterator<Item = SyntheticKey> {
    let letter = control_letter(typed)
        .filter(|_| control)
        .unwrap_or_else(|| typed.to_ascii_lowercase());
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

/// The listed shortcut that this key is in `layout` with these modifiers.
fn blocked_in(
    layout: &KeyboardLayout,
    key_code: u16,
    modifiers: SyntheticKeyModifiers,
) -> Option<&'static BlockedChord> {
    [
        SyntheticKeyModifiers::NONE,
        choosing_modifiers(modifiers),
        modifiers,
    ]
    .into_iter()
    .filter_map(|state| Some((layout.typed(key_code, state)?, state.control)))
    .flat_map(|(typed, control)| keys_meant(typed, control))
    .find_map(|meant| blocked_chord(modifiers, meant, BlockedChordPlatform::MacOs))
}

/// Every character that a menu can name this shortcut by: the one it was asked
/// for with, and what its key types in each layout.
pub(crate) fn characters_sent(
    layouts: Option<&KeyboardLayouts>,
    key: SyntheticKey,
    modifiers: SyntheticKeyModifiers,
    key_code: u16,
) -> Vec<char> {
    let Some(asked) = key_character(key) else {
        return Vec::new();
    };
    let layouts = layouts.map_or(&[][..], |layouts| &layouts.layouts);
    let typed = layouts.iter().flat_map(|layout| {
        [
            layout.typed(key_code, SyntheticKeyModifiers::NONE),
            layout.typed(key_code, choosing_modifiers(modifiers)),
            named_character(layout, key_code, modifiers),
        ]
    });
    std::iter::once(asked)
        .chain(typed.flatten().flat_map(char::to_lowercase))
        .collect()
}

/// The key code to send for `key` with `modifiers`, or why nothing is sent.
///
/// `position` is the key's code on a US keyboard. It is sent when no key types
/// the character with these modifiers: a digit that needs Shift on a French
/// keyboard is still the key that has it printed, and adding Shift would make
/// another shortcut. The refusal check then looks at what that key types.
pub fn key_code_to_send(
    layouts: Option<&KeyboardLayouts>,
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
    let Some(layouts) = layouts else {
        // The US position can be the key of any other shortcut: on a French
        // keyboard Command-A would quit the application and Command-Z close
        // its window.
        return if is_shortcut(modifiers) {
            Err(KeyRefusal::LayoutUnreadable)
        } else {
            Ok(position)
        };
    };
    let key_code = [modifiers, choosing_modifiers(modifiers)]
        .into_iter()
        .find_map(|state| layouts.current().key_typing(character, state, position))
        .unwrap_or(position);
    // The key is chosen for the current layout and has to be harmless in every
    // other one, which the application may already be switching to.
    if let Some(blocked) = layouts
        .layouts
        .iter()
        .find_map(|layout| blocked_in(layout, key_code, modifiers))
    {
        return Err(KeyRefusal::Blocked(blocked));
    }
    if is_shortcut(modifiers) && layouts.follows_document && !layouts.agree_on(key_code, modifiers)
    {
        return Err(KeyRefusal::LayoutMaySwitch);
    }
    Ok(key_code)
}

#[cfg(test)]
mod tests;
