//! The key code a shortcut is sent with, read from the layout in use.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::super::key_layout::{
    is_shortcut, key_character, key_code_to_send, KeyboardLayouts, APPLE_MENU_COMMAND,
};
use super::super::macos_synthetic::{chord_event_steps, position_of};
use super::super::open_menu::{menu_open_refusal, OpenMenus};
use super::super::{
    DriverError, HeldStateDisposition, PerProcessEventTransport, ProcessEventRefusal,
    SequencePostFailure, SyntheticAction, SyntheticKey, SyntheticKeyModifiers, SyntheticStep,
};
use crate::app_state::menu::MenuShortcut;

/// How long one read of the layouts may take. It usually takes about 50 ms, but
/// more than a second when the system reads its layouts from the disk for the
/// first time. A slower one counts as unreadable.
const LAYOUT_READ_TIMEOUT: Duration = Duration::from_secs(3);

type ReadLayouts = dyn Fn(Option<&str>, Instant) -> Option<KeyboardLayouts> + Send + Sync;

/// Reads the layouts of the input menu by a deadline, with the one that has this
/// identifier as the current one, or else the one that is.
///
/// The functions that read a layout may run only on a process's main thread,
/// and this module's has no event loop to run them on, so whoever builds the
/// driver supplies a way to ask another process.
#[derive(Clone)]
pub struct KeyboardLayoutReader(pub Arc<ReadLayouts>);

impl std::fmt::Debug for KeyboardLayoutReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("KeyboardLayoutReader")
    }
}

/// The key code each key was last sent with. A release of a held key must carry
/// the code its press had, whatever the layout is by then.
fn sent_key_codes() -> MutexGuard<'static, HashMap<SyntheticKey, u16>> {
    static SENT: LazyLock<Mutex<HashMap<SyntheticKey, u16>>> = LazyLock::new(Mutex::default);
    SENT.lock().unwrap_or_else(PoisonError::into_inner)
}

struct LayoutReading {
    identifier: Option<String>,
    layouts: Option<KeyboardLayouts>,
}

impl LayoutReading {
    /// Read the layout that `in_use` names. A read can take seconds, and the
    /// person can switch the layout meanwhile, so what is in use is asked again
    /// behind it. A read of a layout that is no longer in use counts for
    /// nothing, and the new one is read in the time that is left.
    fn of_layout_in_use(
        in_use: impl Fn() -> Option<String>,
        reader: Option<&KeyboardLayoutReader>,
        deadline: Instant,
    ) -> Self {
        let mut identifier = in_use();
        loop {
            let layouts = reader.and_then(|reader| (reader.0)(identifier.as_deref(), deadline));
            let now = in_use();
            if now == identifier {
                return Self {
                    identifier,
                    layouts,
                };
            }
            identifier = now;
            if Instant::now() >= deadline {
                return Self {
                    identifier,
                    layouts: None,
                };
            }
        }
    }
}

/// One shortcut on its way to an application.
pub(super) struct Chord {
    key: SyntheticKey,
    modifiers: SyntheticKeyModifiers,
    reader: Option<KeyboardLayoutReader>,
    reading: Option<LayoutReading>,
    /// The shortcuts of the application's Apple menu, once they were read.
    apple_menu: Option<Vec<MenuShortcut>>,
}

impl Chord {
    /// The key code for the layout in use now. The layouts are read again
    /// unless the current one is still that of this action's earlier read:
    /// macOS can switch it when an application comes to the front. A read
    /// takes `limit` at most.
    fn key_code(&mut self, limit: Duration) -> Result<u16, ProcessEventRefusal> {
        if key_character(self.key).is_some() {
            let identifier = cerebellum_macos::keyboard_layout_identifier();
            let current = identifier.is_some()
                && self
                    .reading
                    .as_ref()
                    .is_some_and(|reading| reading.identifier == identifier);
            if !current {
                self.reading = Some(LayoutReading::of_layout_in_use(
                    cerebellum_macos::keyboard_layout_identifier,
                    self.reader.as_ref(),
                    Instant::now() + limit,
                ));
            }
        }
        let layouts = self
            .reading
            .as_ref()
            .and_then(|reading| reading.layouts.as_ref());
        let refused = |reason: &str| ProcessEventRefusal::WindowServerUnreadable {
            reason: reason.to_owned(),
        };
        let key_code = key_code_to_send(layouts, self.key, self.modifiers, position_of(self.key))
            .map_err(|refusal| refused(refusal.reason()))?;
        // A person can give Lock Screen or Log Out any shortcut they like.
        let in_apple_menu = self
            .apple_menu
            .iter()
            .flatten()
            .any(|item| item.is_sent_by(self.key, self.modifiers, key_code, layouts));
        if in_apple_menu {
            return Err(refused(APPLE_MENU_COMMAND));
        }
        Ok(key_code)
    }

    fn steps(
        &mut self,
        limit: Duration,
    ) -> Result<Vec<SyntheticStep<cerebellum_macos::OwnedCgEvent>>, ProcessEventRefusal> {
        let key_code = self.key_code(limit)?;
        let steps = chord_event_steps(key_code, self.modifiers).map_err(|error| {
            ProcessEventRefusal::WindowServerUnreadable {
                reason: error.to_string(),
            }
        })?;
        sent_key_codes().insert(self.key, key_code);
        Ok(steps)
    }
}

/// The keys that a menu command can have as its shortcut without a modifier.
fn is_function_key(key: SyntheticKey) -> bool {
    use SyntheticKey::*;
    matches!(
        key,
        F1 | F2
            | F3
            | F4
            | F5
            | F6
            | F7
            | F8
            | F9
            | F10
            | F11
            | F12
            | F13
            | F14
            | F15
            | F16
            | F17
            | F18
            | F19
            | F20
    )
}

/// What a keyboard action needs checked before its keys are posted.
pub(super) struct Keys {
    pub(super) menus: OpenMenus,
    chord: Option<Chord>,
}

impl Keys {
    pub(super) fn new(
        action: &SyntheticAction,
        reader: Option<&KeyboardLayoutReader>,
    ) -> Result<Self, DriverError> {
        let chord = match action {
            SyntheticAction::KeyCombination { modifiers, .. } if modifiers.windows => {
                return Err(DriverError::InvalidRequest(
                    "Windows modifier is unsupported on macOS",
                ))
            }
            SyntheticAction::KeyCombination { key, modifiers } => Some(Chord {
                key: *key,
                modifiers: *modifiers,
                reader: reader.cloned(),
                reading: None,
                apple_menu: None,
            }),
            _ => None,
        };
        Ok(Self {
            menus: OpenMenus::for_action(action),
            chord,
        })
    }

    /// Read the shortcuts of the application's Apple menu, unless this action
    /// has read them already. Call it before the application is brought to the
    /// front, because the read would keep it there longer.
    pub(super) fn read_apple_menu(
        &mut self,
        pid: u32,
        transport: &mut impl PerProcessEventTransport,
    ) {
        if let Some(chord) = &mut self.chord {
            if is_shortcut(chord.modifiers) || is_function_key(chord.key) {
                chord
                    .apple_menu
                    .get_or_insert_with(|| transport.apple_menu_shortcuts(pid));
            }
        }
    }

    /// Refuse what would be refused at the post before the application is
    /// brought to the front for it.
    pub(super) fn before_front(
        &mut self,
        pid: u32,
        transport: &mut impl PerProcessEventTransport,
    ) -> Result<(), ProcessEventRefusal> {
        if self.menus == OpenMenus::Refuse && transport.menu_is_open(pid) {
            return Err(menu_open_refusal());
        }
        self.read_apple_menu(pid, transport);
        match &mut self.chord {
            Some(chord) => chord.key_code(LAYOUT_READ_TIMEOUT).map(|_| ()),
            None => Ok(()),
        }
    }

    /// The shortcut's events, or `None` for an action that isn't one. `limit`
    /// is what a temporary front has left, when there is one.
    pub(super) fn chord_steps(
        &mut self,
        limit: Option<Duration>,
    ) -> Option<Result<Vec<SyntheticStep<cerebellum_macos::OwnedCgEvent>>, SequencePostFailure>>
    {
        let limit = limit.map_or(LAYOUT_READ_TIMEOUT, |left| left.min(LAYOUT_READ_TIMEOUT));
        self.chord
            .as_mut()
            .map(|chord| chord.steps(limit).map_err(nothing_posted))
    }
}

pub(super) fn nothing_posted(refusal: ProcessEventRefusal) -> SequencePostFailure {
    SequencePostFailure {
        posts_returned: 0,
        refusal,
        held_state: HeldStateDisposition::NoneHeld,
    }
}

/// The events of a chord whose key this process may still hold.
pub(super) fn held_chord_steps(
    key: SyntheticKey,
    modifiers: SyntheticKeyModifiers,
) -> Result<Vec<SyntheticStep<cerebellum_macos::OwnedCgEvent>>, DriverError> {
    let sent = sent_key_codes().get(&key).copied();
    let key_code = sent.unwrap_or_else(|| position_of(key));
    chord_event_steps(key_code, modifiers)
}

#[cfg(test)]
mod tests;
