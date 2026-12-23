//! Waiting for the effect of a press on an item inside a menu.
//!
//! The menu that holds the item is open around such a press, whether this
//! module or an earlier press opened it, and closes with it. A wait that took
//! the first difference for the effect would stop at that menu, before the
//! command has shown what it did.

use super::*;
use cerebellum_computer::app_state::session::{menu_item_line, MenuPress, MenuPressRead};

pub(super) struct MenuSettle<'a> {
    pub(super) source: &'a dyn AppStateSource,
    pub(super) sessions: &'a AppStateSessions,
    pub(super) conversation_key: &'a str,
    pub(super) grant: &'a ProcessGrant,
    pub(super) deadline: Instant,
    pub(super) expand_menus: bool,
    /// The application is in front for this press. The run that brought it
    /// there closes every menu it opened, a submenu the press opened included.
    pub(super) fronted: bool,
    pub(super) pressed: PressedElement<'a>,
    pub(super) menu: MenuPress,
}

/// A whole read of the settle, and what it shows apart from the item's menu.
struct Look {
    seen: SeenMarks,
    read: RawAppState,
    beside: MenuPressRead,
    /// What the item said just before the read, or in it.
    item_line: Option<String>,
}

/// Wait until something other than the menu has changed and two reads in a row
/// show the same, or until the deadline.
///
/// The item's own line counts as a change, but like any redraw it ends the wait
/// only once nothing changes any more: the window can follow a frame later.
///
/// While the application is in front, the last read is often cut short by the
/// deadline. The whole read before it is used then, since it says what the
/// press had done by that time, and its reply claims no more than that.
pub(super) fn settle(
    settle: MenuSettle<'_>,
    person_acted: &mut dyn FnMut() -> bool,
    mut effects: Option<&mut ActionEffects>,
) -> Option<SettledView> {
    let MenuSettle {
        source,
        sessions,
        conversation_key,
        grant,
        deadline,
        ..
    } = settle;
    let mut previous: Option<Look> = None;
    loop {
        if person_acted() {
            return None;
        }
        #[cfg(feature = "desk-probe")]
        let began = Instant::now();
        let item_line = pressed_element_now(source, grant, settle.pressed.handle, deadline)
            .map(|item| menu_item_line(&item));
        let seen = SeenMarks::read(source, grant);
        let raw = settle_read(
            source,
            grant,
            settle.expand_menus,
            settle.fronted.then_some(deadline),
        );
        if let Some(effects) = effects.as_deref_mut() {
            effects.sample(source, grant);
        }
        if person_acted() {
            return None;
        }
        let at_deadline = Instant::now() >= deadline;
        let read = match raw {
            Ok(read) if !(settle.fronted && read.limits_hit.any()) => read,
            Err(_) if !(settle.fronted && at_deadline) => return None,
            _ => {
                #[cfg(feature = "desk-probe")]
                crate::desk_probe::note_menu_look(|| {
                    crate::desk_probe::MenuLook::cut_short(began, &settle.menu.line)
                });
                return previous.map(|look| settle.finish(look, End::CutShort));
            }
        };
        let beside = sessions.look_beside_menu(conversation_key, grant, &read, &settle.menu);
        let look = Look {
            seen,
            item_line: item_line.or_else(|| beside.item_line.clone()),
            read,
            beside,
        };
        let stopped_changing = (look.beside.differs || settle.item_changed(&look))
            && previous.as_ref().is_some_and(|previous| {
                previous.beside.lines == look.beside.lines && previous.item_line == look.item_line
            });
        #[cfg(feature = "desk-probe")]
        crate::desk_probe::note_menu_look(|| crate::desk_probe::MenuLook {
            began,
            took: began.elapsed(),
            differs: look.beside.differs,
            differences: look.beside.differences.clone(),
            lines: look.beside.lines.len(),
            menu_open: look.beside.open,
            item_before: settle.menu.line.clone(),
            item_line: look.item_line.clone(),
            same_as_before: previous.as_ref().is_some_and(|previous| {
                previous.beside.lines == look.beside.lines && previous.item_line == look.item_line
            }),
            ended: if stopped_changing {
                Some("stable")
            } else {
                at_deadline.then_some("deadline")
            },
        });
        if stopped_changing {
            return Some(settle.finish(look, End::Stable));
        }
        if at_deadline {
            return Some(settle.finish(look, End::Deadline));
        }
        previous = Some(look);
        std::thread::sleep(SETTLE_POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// Why the wait ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// Two reads in a row showed the same change.
    Stable,
    /// The last look was taken at the deadline.
    Deadline,
    /// The deadline cut the last read short, so an earlier look is used.
    CutShort,
}

impl MenuSettle<'_> {
    fn item_changed(&self, look: &Look) -> bool {
        look.item_line
            .as_ref()
            .is_some_and(|line| *line != self.menu.line)
    }

    fn finish(&self, look: Look, end: End) -> SettledView {
        let item_changed = self.item_changed(&look);
        // A command closes its menu, and the run in front closes any other. In
        // the background, a menu stays open for the submenu the press opened.
        let closes = self.fronted || !look.beside.submenu_open;
        let read = self.sessions.observe_menu_press(
            self.conversation_key,
            self.grant,
            &look.read,
            &self.menu,
            look.item_line.as_deref(),
            closes,
        );
        remember_settled(self.sessions, self.conversation_key, self.grant, look.seen);
        let item_shown = [&read.diff.changed, &read.diff.added]
            .into_iter()
            .flatten()
            .any(|id| id == self.pressed.element_id);
        let empty_diff = if item_changed && !item_shown {
            EmptyDiff::PressedElementChanged
        } else if end == End::Stable {
            EmptyDiff::Unconfirmed
        } else if end == End::Deadline
            && look.read.is_complete()
            && !look.beside.differs
            && !look.beside.open
        {
            EmptyDiff::Confirmed
        } else {
            EmptyDiff::StillChanging
        };
        SettledView { read, empty_diff }
    }
}
