//! Waiting for the effect of a press on an item inside a menu.
//!
//! The menu that holds the item is open around such a press, whether this
//! module or an earlier press opened it, and closes with it. A wait that took
//! the first difference for the effect would stop at that menu, before the
//! command has shown what it did.
//!
//! The other menus of the menu bar don't end the wait either: an application
//! rebuilds some of them by itself, for one when it comes to the front.
//!
//! An effect can come later than the application may be held in front. Reading
//! needs no front, so the wait can go on after the front with
//! [`go_on_after_return`].

use super::*;
use cerebellum_computer::app_state::session::{menu_item_line, MenuPress, MenuPressRead};
use cerebellum_computer::dispatch::deliberate_input_since;
use cerebellum_computer::platform::IdleReading;

pub(super) struct MenuSettle<'a> {
    pub(super) source: &'a dyn AppStateSource,
    pub(super) sessions: &'a AppStateSessions,
    pub(super) conversation_key: &'a str,
    pub(super) grant: &'a ProcessGrant,
    pub(super) deadline: Instant,
    pub(super) expanding_menus: Option<&'a ElementEffects>,
    /// The application was brought to the front for this press. Every menu
    /// opened there is closed again before the front ends, a submenu the press
    /// opened included. No read may outlast the wait.
    pub(super) fronted: bool,
    pub(super) pressed: PressedElement<'a>,
    pub(super) menu: MenuPress,
    /// An earlier part of this wait saw another menu of the menu bar change.
    pub(super) menus_moved: bool,
    /// What the item said last in an earlier part of this wait.
    pub(super) said_before: Option<String>,
    /// The person's application is back in front since this moment, so they can
    /// use any application while this wait goes on, the target included.
    pub(super) returned_at: Option<Instant>,
}

/// A wait that ended without a change outside the menus, and can go on.
#[derive(Debug, Clone)]
pub(crate) struct OpenWait {
    menu: MenuPress,
    menus_moved: bool,
    item_line: Option<String>,
}

impl OpenWait {
    /// The wait of a press on a menu item, from its start.
    pub(super) fn new(
        sessions: &AppStateSessions,
        conversation_key: &str,
        grant: &ProcessGrant,
        element_id: &str,
    ) -> Option<Self> {
        Some(Self {
            menu: sessions.menu_press(conversation_key, grant, element_id)?,
            menus_moved: false,
            item_line: None,
        })
    }
}

/// How much longer to look for the effect of a menu command once the person's
/// application is back in front.
const AFTER_RETURN: Duration = Duration::from_millis(600);

/// A whole read of the settle, and what it shows apart from the item's menu.
struct Look {
    seen: SeenMarks,
    read: RawAppState,
    beside: MenuPressRead,
    /// What the item said just before the read, or in it, or when it was last
    /// readable.
    item_line: Option<String>,
}

/// Wait until something outside the menus has changed and two reads in a row
/// show the same, or until the deadline.
///
/// The item's own line counts as a change, but like any redraw it ends the wait
/// only once nothing changes any more: the window can follow a frame later.
///
/// While the application is in front, the last read is often cut short by the
/// deadline. The whole read before it is used then, since it says what the
/// press had done by that time, and its reply claims no more than that.
///
/// Once the person's application is back, a click or a scroll of theirs can
/// reach the target between two looks, and nothing says where it went. So a read
/// with input since the look before it isn't used. The next one is, but only
/// while it shows no change: a change from that time may be the person's.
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
    let mut quiet_since = settle.returned_at;
    let mut person = PersonInput::None;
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
            settle.expanding_menus,
            settle.fronted.then_some(deadline),
        );
        if person_acted() {
            return None;
        }
        let at_deadline = Instant::now() >= deadline;
        if let Some(since) = quiet_since {
            // Taken before the question, so input that comes with the answer
            // counts for the next read.
            let asked = Instant::now();
            quiet_since = Some(asked);
            if person_input_since(source, grant, since) {
                person = PersonInput::SinceLastLook;
                if let Some(effects) = effects.as_deref_mut() {
                    effects.leave_out(source, grant);
                }
                if at_deadline {
                    return previous.map(|look| settle.finish(look, End::CutShort, person));
                }
                std::thread::sleep(
                    SETTLE_POLL.min(deadline.saturating_duration_since(Instant::now())),
                );
                continue;
            }
        }
        let read = match raw {
            Ok(read) if !(settle.fronted && read.limits_hit.any()) => read,
            Err(_) if !(settle.fronted && at_deadline) => return None,
            _ => {
                #[cfg(feature = "desk-probe")]
                crate::computer_capability::probe_observations::note_menu_look(|| {
                    crate::computer_capability::probe_observations::MenuLook::cut_short(
                        began,
                        &settle.menu.line,
                    )
                });
                return previous.map(|look| settle.finish(look, End::CutShort, person));
            }
        };
        let beside = sessions.look_beside_menu(conversation_key, grant, &read, &settle.menu);
        let look = Look {
            seen,
            item_line: item_line
                .or_else(|| beside.item_line.clone())
                .or_else(|| settle.said_before.clone()),
            read,
            beside,
        };
        if person == PersonInput::SinceLastLook {
            if !settle.shows_no_change(&look, previous.as_ref()) {
                return previous.map(|look| settle.finish(look, End::CutShort, person));
            }
            person = PersonInput::Earlier;
        }
        if let Some(effects) = effects.as_deref_mut() {
            effects.sample(source, grant);
        }
        let stopped_changing = (look.beside.differs || settle.item_changed(&look))
            && previous.as_ref().is_some_and(|previous| {
                previous.beside.lines == look.beside.lines && previous.item_line == look.item_line
            });
        #[cfg(feature = "desk-probe")]
        crate::computer_capability::probe_observations::note_menu_look(|| {
            crate::computer_capability::probe_observations::MenuLook {
                began,
                took: began.elapsed(),
                differs: look.beside.differs,
                menus_differ: look.beside.menus_differ,
                differences: look.beside.differences.clone(),
                lines: look.beside.lines.len(),
                menu_open: look.beside.open,
                item_before: settle.menu.line.clone(),
                item_line: look.item_line.clone(),
                same_as_before: previous.as_ref().is_some_and(|previous| {
                    previous.beside.lines == look.beside.lines
                        && previous.item_line == look.item_line
                }),
                ended: if stopped_changing {
                    Some("stable")
                } else {
                    at_deadline.then_some("deadline")
                },
            }
        });
        if stopped_changing {
            return Some(settle.finish(look, End::Stable, person));
        }
        if at_deadline {
            return Some(settle.finish(look, End::Deadline, person));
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

/// Whether the person used a key, a button or the scroll wheel since their
/// application came back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PersonInput {
    None,
    /// Since the last look that counted.
    SinceLastLook,
    /// Before a look that showed no change by it.
    Earlier,
}

impl MenuSettle<'_> {
    /// Whether `look` shows what `previous` did, or without one what the
    /// application showed before the press.
    fn shows_no_change(&self, look: &Look, previous: Option<&Look>) -> bool {
        match previous {
            Some(previous) => {
                previous.beside.lines == look.beside.lines && previous.item_line == look.item_line
            }
            None => {
                !look.beside.differs
                    && (look.item_line == self.said_before || !self.item_changed(look))
            }
        }
    }

    fn item_changed(&self, look: &Look) -> bool {
        look.item_line
            .as_ref()
            .is_some_and(|line| *line != self.menu.line)
    }

    fn finish(&self, look: Look, end: End, person: PersonInput) -> SettledView {
        let item_changed = self.item_changed(&look);
        let menus_moved = self.menus_moved || look.beside.menus_differ;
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
        // The person can have moved the focus or a window in the target without
        // a line of this look showing it. With the marks from the return, the
        // next action still notices.
        if person == PersonInput::None {
            remember_settled(self.sessions, self.conversation_key, self.grant, look.seen);
        }
        let item_shown = [&read.diff.changed, &read.diff.added]
            .into_iter()
            .flatten()
            .any(|id| id == self.pressed.element_id);
        let empty_diff = if item_changed && !item_shown {
            EmptyDiff::PressedElementChanged
        } else if end == End::Deadline
            && look.read.is_complete()
            && !look.beside.differs
            && !look.beside.open
            && !menus_moved
        {
            EmptyDiff::Confirmed
        } else if end == End::Stable || !look.beside.differs && !look.beside.open {
            EmptyDiff::Unconfirmed
        } else {
            EmptyDiff::StillChanging
        };
        SettledView {
            read,
            empty_diff,
            open_wait: (!look.beside.differs).then(|| OpenWait {
                menu: self.menu.clone(),
                menus_moved,
                item_line: look.item_line,
            }),
        }
    }
}

/// Go on with a wait that ended while the application was in front without a
/// change outside the menus, now that the person's application is back. `None`
/// leaves the reply with what the wait in front saw.
///
/// What the person does in their own application says nothing about the target,
/// so it doesn't end this wait, but [`settle`] doesn't use what it read
/// meanwhile. As soon as they have the target in front and use it, the wait ends
/// without another read: what they did there would otherwise be reported as the
/// command's effect, and the next action would not notice it.
#[allow(clippy::too_many_arguments)]
pub(super) fn go_on_after_return(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation_key: &str,
    grant: &ProcessGrant,
    call_ends: Instant,
    expanding_menus: Option<&ElementEffects>,
    must_end: &dyn Fn() -> bool,
    pressed: PressedElement<'_>,
    open_wait: OpenWait,
    effects: &mut ActionEffects,
) -> Option<SettledView> {
    if Instant::now() >= call_ends {
        return None;
    }
    // Taken by the restore, so input after it was made with the person's own
    // application in front, or in the target.
    let returned_at = sessions.last_seen(conversation_key, grant)?.at;
    effects.front_returned();
    settle(
        MenuSettle {
            source,
            sessions,
            conversation_key,
            grant,
            deadline: call_ends.min(Instant::now() + AFTER_RETURN),
            expanding_menus,
            fronted: true,
            pressed,
            menu: open_wait.menu,
            menus_moved: open_wait.menus_moved,
            said_before: open_wait.item_line,
            returned_at: Some(returned_at),
        },
        &mut || must_end() || person_uses(source, grant, returned_at),
        Some(effects),
    )
}

/// Whether the application is in front and the person may have used the input
/// devices since `since`.
fn person_uses(source: &dyn AppStateSource, grant: &ProcessGrant, since: Instant) -> bool {
    source.frontmost_pid() == Some(grant.pid) && person_input_since(source, grant, since)
}

/// Whether the person may have pressed a key or a button or scrolled since
/// `since`. Input that can't be ruled out counts.
///
/// The marker that this module posts for its own watch is not the person's: the
/// observer leaves out what this module posted, and the platform's own time
/// doesn't count pointer movements. That time is asked too, because the observer
/// gets no keys while an application has secure keyboard entry on, and gets the
/// others a moment late.
pub(super) fn person_input_since(
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    since: Instant,
) -> bool {
    let observed_quiet = matches!(
        source.hardware_input(grant),
        Ok((covered_from, latest))
            if covered_from <= since && latest.is_none_or(|at| at <= since)
    );
    !observed_quiet
        || source.time_since_last_input().is_some_and(|idle| {
            let idle = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
            deliberate_input_since(IdleReading::Milliseconds(idle), since)
        })
}
