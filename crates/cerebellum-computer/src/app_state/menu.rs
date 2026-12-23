//! Where an element sits in an application's menu bar, and which menu commands
//! are never pressed because of their place or their keyboard shortcut.
//!
//! Every macOS application's menu bar starts with the Apple menu, which is the
//! system's own: Lock Screen, Restart, Shut Down and Log Out are in it whatever
//! application is in use. An approval to use an application says nothing about
//! those commands. The menu is recognised by its place, because its titles are
//! translated. Outside it, a command that ends the session or empties the Trash
//! is recognised by its shortcut, on the same list that the keyboard refuses.
//!
//! [`is_blocked_menu_item`] is the whole decision. Everything that could choose
//! a menu command asks it, whether by an accessibility press or with the pointer.

use super::render::is_session_ending_title_for;
use super::source::{AppStateSource, ElementFacts, ElementHandle};
use crate::platform::blocked_chord::{blocked_chord, BlockedChord, BlockedChordPlatform};
use crate::platform::key_layout::{characters_sent, key_character, KeyboardLayouts};
use crate::platform::{SyntheticKey, SyntheticKeyModifiers};

/// Far deeper than real menus. It bounds the reads of a malformed tree.
const MAX_MENUS: usize = 8;

/// An element's place in the application's menu bar.
#[derive(Debug, Clone)]
pub struct MenuBarPlace {
    /// The menu bar itself.
    pub bar: ElementHandle,
    /// The title in the menu bar whose menu holds the element, or the element
    /// itself when it is such a title.
    pub title: ElementHandle,
    /// The title belongs to a status item, not to the application's own menus.
    pub status_item: bool,
    /// The menu under `title`; `None` when the element is the title.
    pub menu: Option<ElementHandle>,
    /// The items that lead to the element's submenu, outermost first; empty
    /// for an item directly in a menu.
    pub parents: Vec<ElementHandle>,
}

/// Follow an element's parents up to the menu bar. `None` when the element is
/// not a menu item or a menu's title, when it belongs to some other menu, such
/// as a context menu, or when a parent can't be read.
pub fn menu_bar_place(
    source: &dyn AppStateSource,
    facts: &ElementFacts,
    handle: &ElementHandle,
) -> Option<MenuBarPlace> {
    let owner = |current: &ElementHandle| {
        let parent = source.element_parent(current).ok()??;
        let parent_facts = source.element_facts(&parent).ok()?;
        let same_process = !matches!(
            (facts.pid, parent_facts.pid),
            (Some(item), Some(owner)) if item != owner
        );
        same_process.then_some((parent, parent_facts))
    };
    let role = |facts: &ElementFacts| facts.role.clone().unwrap_or_default();
    let place = |title: ElementHandle, title_facts: &ElementFacts, menu, parents| {
        let (bar, bar_facts) = owner(&title)?;
        (role(&bar_facts) == "AXMenuBar").then_some(MenuBarPlace {
            bar,
            title,
            status_item: title_facts.subrole.as_deref() == Some("AXMenuExtra"),
            menu,
            parents,
        })
    };
    match facts.role.as_deref() {
        Some("AXMenuBarItem") => return place(handle.clone(), facts, None, Vec::new()),
        Some("AXMenuItem") => {}
        _ => return None,
    }
    let mut parents = Vec::new();
    let mut current = handle.clone();
    for _ in 0..MAX_MENUS {
        let (menu, menu_facts) = owner(&current)?;
        if role(&menu_facts) != "AXMenu" {
            return None;
        }
        let (opener, opener_facts) = owner(&menu)?;
        match role(&opener_facts).as_str() {
            // The item that opens a submenu; its own menu comes next.
            "AXMenuItem" => {
                parents.insert(0, opener.clone());
                current = opener;
            }
            "AXMenuBarItem" => return place(opener, &opener_facts, Some(menu), parents),
            _ => return None,
        }
    }
    None
}

impl MenuBarPlace {
    /// Whether this is the Apple menu: the first item of the menu bar. A menu
    /// bar whose first item can't be read answers `false`, and leaves the
    /// element to the checks on its shortcut and title.
    fn in_apple_menu(&self, source: &dyn AppStateSource) -> bool {
        // Status items have a menu bar of their own, whose first item is not
        // the Apple menu.
        !self.status_item
            && source
                .first_child(&self.bar)
                .ok()
                .flatten()
                .is_some_and(|first| first.same_element(self.title.as_ref()))
    }
}

/// Whether an element, as it is now, is a menu command that is never pressed:
/// one with a session-ending title, anything in the Apple menu, or an item
/// whose own shortcut the keyboard refuses. Checked when the command would be
/// chosen as well as when the tree is rendered, because a hit test finds
/// elements no rendered tree showed and a title can change after a read.
pub fn is_blocked_menu_item(
    source: &dyn AppStateSource,
    facts: &ElementFacts,
    handle: &ElementHandle,
) -> bool {
    has_session_ending_title(
        facts.role.as_deref(),
        facts.title.as_deref(),
        handle.uses_windows_menu_titles(),
    ) || is_forbidden_menu_command(source, facts, handle)
}

/// The part of [`is_blocked_menu_item`] that needs only the role and title.
pub(super) fn has_session_ending_title(
    role: Option<&str>,
    title: Option<&str>,
    windows: bool,
) -> bool {
    matches!(role, Some("AXMenuItem" | "AXMenuBarItem"))
        && title.is_some_and(|title| is_session_ending_title_for(title, windows))
}

/// Whether the element is a menu command that is never pressed, whatever was
/// approved: the Apple menu's title, anything in that menu or its submenus, or
/// an item whose own shortcut is one the keyboard refuses.
fn is_forbidden_menu_command(
    source: &dyn AppStateSource,
    facts: &ElementFacts,
    handle: &ElementHandle,
) -> bool {
    if !source.has_macos_menu_bar()
        || !matches!(facts.role.as_deref(), Some("AXMenuItem" | "AXMenuBarItem"))
    {
        return false;
    }
    menu_bar_place(source, facts, handle).is_some_and(|place| place.in_apple_menu(source))
        || source
            .menu_shortcut(handle)
            .is_some_and(|shortcut| shortcut.blocked().is_some())
}

/// A menu item's keyboard shortcut, as macOS reports it. An item names its key
/// by the character it types, by a hardware key code, or by a glyph, and any
/// part may be missing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MenuShortcut {
    /// `AXMenuItemCmdChar`.
    pub character: Option<String>,
    /// `AXMenuItemCmdVirtualKey`.
    pub virtual_key: Option<i64>,
    /// `AXMenuItemCmdGlyph`.
    pub glyph: Option<i64>,
    /// `AXMenuItemCmdModifiers`.
    pub modifiers: Option<i64>,
}

/// One way each key of the blocked chords appears in a menu.
struct MenuKey {
    key: SyntheticKey,
    characters: &'static [char],
    virtual_key: i64,
    glyph: Option<i64>,
}

/// The keys that [`crate::platform::blocked_chord::BLOCKED_CHORDS`] uses on
/// macOS. A chord with another key needs a row here before a menu item with
/// that shortcut is recognised; a test compares the two.
const MENU_KEYS: &[MenuKey] = &[
    MenuKey {
        key: SyntheticKey::Q,
        characters: &['Q', 'q'],
        virtual_key: 12,
        glyph: None,
    },
    MenuKey {
        key: SyntheticKey::Escape,
        characters: &['\u{1b}', '⎋'],
        virtual_key: 53,
        glyph: Some(0x1b),
    },
    MenuKey {
        key: SyntheticKey::Backspace,
        characters: &['\u{8}', '\u{7f}', '⌫'],
        virtual_key: 51,
        glyph: Some(0x17),
    },
    // Characters are AppKit's codes for the function keys.
    MenuKey {
        key: SyntheticKey::F2,
        characters: &['\u{f705}'],
        virtual_key: 120,
        glyph: Some(0x70),
    },
    MenuKey {
        key: SyntheticKey::F8,
        characters: &['\u{f70b}'],
        virtual_key: 100,
        glyph: Some(0x76),
    },
];

impl MenuShortcut {
    /// Whether an application would take this key for the item's shortcut.
    /// `key_code` is the key that is sent for `key`, and a character counts in
    /// each of the `layouts`. `false` for an item without a shortcut and for one
    /// that can't be read.
    pub fn is_sent_by(
        &self,
        key: SyntheticKey,
        modifiers: SyntheticKeyModifiers,
        key_code: u16,
        layouts: Option<&KeyboardLayouts>,
    ) -> bool {
        let Some(own) = self.modifier_keys() else {
            return false;
        };
        if key_character(key).is_none() {
            // macOS gives such an item its hardware key code.
            return own == modifiers
                && (self.key() == Some(key) || self.virtual_key == Some(key_code.into()));
        }
        // Only the character names such a key; see [`Self::key`].
        let character = self
            .character
            .as_deref()
            .and_then(|text| text.chars().next());
        character.is_some_and(|character| {
            // A sign that is typed with Shift may be named without it.
            let shift = own.shift || modifiers.shift && !character.is_alphanumeric();
            SyntheticKeyModifiers { shift, ..own } == modifiers
                && character.to_lowercase().any(|character| {
                    characters_sent(layouts, key, modifiers, key_code).contains(&character)
                })
        })
    }

    /// The shortcut's modifiers. macOS sets the fourth bit when Command is
    /// *not* part of the shortcut, so zero means Command alone.
    fn modifier_keys(&self) -> Option<SyntheticKeyModifiers> {
        let bits = self.modifiers?;
        Some(SyntheticKeyModifiers {
            shift: bits & 1 != 0,
            option: bits & 2 != 0,
            control: bits & 4 != 0,
            command: bits & 8 == 0,
            windows: false,
        })
    }

    fn key(&self) -> Option<SyntheticKey> {
        let character = self
            .character
            .as_deref()
            .and_then(|text| text.chars().next());
        let find = |matches: &dyn Fn(&MenuKey) -> bool| {
            MENU_KEYS.iter().find(|key| matches(key)).map(|key| key.key)
        };
        if let Some(character) = character {
            let named = find(&|key| key.characters.contains(&character));
            // A letter or digit names the key by itself. The hardware key code
            // beside it is a position on the keyboard, which types another
            // letter on another layout.
            if named.is_some() || character.is_alphanumeric() {
                return named;
            }
        }
        find(&|key| {
            self.virtual_key == Some(key.virtual_key)
                || (key.glyph.is_some() && self.glyph == key.glyph)
        })
    }

    /// The entry for this shortcut on the list of chords that the keyboard
    /// refuses. `None` for every other shortcut, and for one that can't be
    /// read.
    pub fn blocked(&self) -> Option<&'static BlockedChord> {
        blocked_chord(
            self.modifier_keys()?,
            self.key()?,
            BlockedChordPlatform::MacOs,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::blocked_chord::{BlockedKey, BLOCKED_CHORDS};
    use crate::platform::key_layout::KeyboardLayout;

    fn modifier_bits(modifiers: SyntheticKeyModifiers) -> i64 {
        i64::from(modifiers.shift)
            | i64::from(modifiers.option) << 1
            | i64::from(modifiers.control) << 2
            | i64::from(!modifiers.command) << 3
    }

    /// Every macOS chord the keyboard refuses is recognised on a menu item, by
    /// each of the ways an item can name its key. A chord added to the list
    /// with a key that menus are not checked for fails here.
    #[test]
    fn every_chord_the_keyboard_refuses_is_recognised_on_a_menu_item() {
        let mut checked = 0;
        for chord in BLOCKED_CHORDS
            .iter()
            .filter(|chord| chord.platform == BlockedChordPlatform::MacOs)
        {
            let BlockedKey::Synthetic(key) = chord.key else {
                panic!("a macOS chord names a key");
            };
            let menu_key = MENU_KEYS
                .iter()
                .find(|menu_key| menu_key.key == key)
                .unwrap_or_else(|| panic!("menu items are not checked for {key:?}"));
            let modifiers = Some(modifier_bits(chord.modifiers));
            for character in menu_key.characters {
                let shortcut = MenuShortcut {
                    character: Some(character.to_string()),
                    modifiers,
                    ..MenuShortcut::default()
                };
                assert_eq!(shortcut.blocked(), Some(chord), "{shortcut:?}");
            }
            for shortcut in [
                MenuShortcut {
                    virtual_key: Some(menu_key.virtual_key),
                    modifiers,
                    ..MenuShortcut::default()
                },
                MenuShortcut {
                    glyph: menu_key.glyph,
                    virtual_key: menu_key.glyph.is_none().then_some(menu_key.virtual_key),
                    modifiers,
                    ..MenuShortcut::default()
                },
            ] {
                assert_eq!(shortcut.blocked(), Some(chord), "{shortcut:?}");
            }
            checked += 1;
        }
        assert_eq!(checked, 9);
    }

    /// The values macOS reports for Finder's Empty Trash (Shift-Command-Delete)
    /// and for shortcuts that only look like a blocked one.
    #[test]
    fn the_command_modifier_is_read_as_absent_when_its_bit_is_set() {
        let shortcut = |character: Option<&str>, virtual_key, glyph, modifiers| MenuShortcut {
            character: character.map(str::to_owned),
            virtual_key,
            glyph,
            modifiers,
        };
        let reason = |shortcut: MenuShortcut| shortcut.blocked().map(|chord| chord.reason);
        assert_eq!(
            reason(shortcut(None, Some(51), Some(0x17), Some(1))),
            Some("empty_trash")
        );
        assert_eq!(
            reason(shortcut(Some("Q"), None, None, Some(4))),
            Some("lock")
        );
        for ordinary in [
            // Command-Q quits only the application.
            shortcut(Some("Q"), None, None, Some(0)),
            // Shift-Q and Control-Q without Command.
            shortcut(Some("Q"), None, None, Some(8 | 1)),
            shortcut(Some("Q"), None, None, Some(8 | 4)),
            // Shift-Command-A on a French keyboard, where A sits on the key
            // that has Q's key code.
            shortcut(Some("A"), Some(12), None, Some(1)),
            // No shortcut, and one with unreadable modifiers.
            shortcut(None, None, None, Some(0)),
            shortcut(Some("Q"), Some(12), None, None),
            MenuShortcut::default(),
        ] {
            assert_eq!(ordinary.blocked(), None, "{ordinary:?}");
        }
    }

    fn held(command: bool, shift: bool, option: bool) -> SyntheticKeyModifiers {
        SyntheticKeyModifiers {
            command,
            shift,
            option,
            ..SyntheticKeyModifiers::NONE
        }
    }

    fn named_by(character: &str, modifiers: SyntheticKeyModifiers) -> MenuShortcut {
        MenuShortcut {
            character: Some(character.into()),
            modifiers: Some(modifier_bits(modifiers)),
            ..MenuShortcut::default()
        }
    }

    /// One layout per pair of a key code and the character it types, whatever
    /// is held.
    fn layouts(keys: &[(usize, char)]) -> KeyboardLayouts {
        let layouts: Vec<_> = keys
            .iter()
            .map(|(key_code, typed)| {
                let mut characters = vec![0; 16 * 128];
                for state in 0..16 {
                    characters[state * 128 + key_code] = *typed as u16;
                }
                KeyboardLayout::from_characters(characters).unwrap()
            })
            .collect();
        KeyboardLayouts::new(layouts[0].clone(), layouts, Some(false)).unwrap()
    }

    /// A person can give Lock Screen Command-L, which is an ordinary shortcut in
    /// every other respect.
    #[test]
    fn an_assigned_shortcut_is_recognised_by_its_character_in_every_layout() {
        let lock = named_by("L", held(true, false, false));
        let us = layouts(&[(0x25, 'l')]);
        let sent = |item: &MenuShortcut, key, modifiers, layouts: &KeyboardLayouts| {
            item.is_sent_by(key, modifiers, 0x25, Some(layouts))
        };
        assert!(sent(&lock, SyntheticKey::L, held(true, false, false), &us));
        for other in [
            held(true, true, false),
            held(true, false, true),
            held(false, false, false),
        ] {
            assert!(!sent(&lock, SyntheticKey::L, other, &us), "{other:?}");
        }
        // In the second layout of the menu the key of N types the L.
        let both = layouts(&[(0x25, 'n'), (0x25, 'l')]);
        assert!(sent(
            &lock,
            SyntheticKey::N,
            held(true, false, false),
            &both
        ));
        let neither = layouts(&[(0x25, 'n'), (0x25, 'm')]);
        assert!(!sent(
            &lock,
            SyntheticKey::N,
            held(true, false, false),
            &neither
        ));
    }

    #[test]
    fn a_sign_and_a_named_key_are_recognised_as_a_menu_names_them() {
        // A question mark is Shift and the slash.
        let help = named_by("?", held(true, false, false));
        let us = layouts(&[(0x2c, '?')]);
        assert!(help.is_sent_by(
            SyntheticKey::Slash,
            held(true, true, false),
            0x2c,
            Some(&us)
        ));
        let command = held(true, false, false);
        for (key, code) in [
            (SyntheticKey::F12, 0x6f),
            (SyntheticKey::F2, 0x78),
            (SyntheticKey::Return, 0x24),
            (SyntheticKey::Space, 0x31),
        ] {
            let item = MenuShortcut {
                virtual_key: Some(code.into()),
                modifiers: Some(modifier_bits(command)),
                ..MenuShortcut::default()
            };
            assert!(item.is_sent_by(key, command, code, None), "{item:?}");
            assert!(!item.is_sent_by(key, held(false, false, true), code, None));
            assert!(!item.is_sent_by(SyntheticKey::F19, command, 0x50, None));
        }
    }

    /// An item without a shortcut can have zero as its key code, which is also
    /// the code of the A key. It must not block Command-A.
    #[test]
    fn an_item_without_a_shortcut_blocks_nothing() {
        let us = layouts(&[(0x00, 'a')]);
        for item in [
            MenuShortcut::default(),
            MenuShortcut {
                character: Some(String::new()),
                virtual_key: Some(0),
                glyph: Some(0),
                modifiers: Some(0),
            },
        ] {
            assert!(!item.is_sent_by(SyntheticKey::A, held(true, false, false), 0x00, Some(&us)));
        }
    }
}
