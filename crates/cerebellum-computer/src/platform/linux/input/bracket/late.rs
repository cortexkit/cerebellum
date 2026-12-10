//! Window-bound cleanup of a target that the window manager may activate after the reply.

use super::{Restore, Seat, WindowRecord, POLL, RESTORE_WAIT};
use crate::dispatch::RestoreOutcome;
use crate::platform::linux::input::ActiveChanges;
use cerebellum_linux::x11;
use std::time::{Duration, Instant};

pub struct X11RestoreDecision {
    pub outcome: RestoreOutcome,
    pub late: bool,
    pub remedy: Option<String>,
}

pub struct LateRestore {
    pub target: u32,
    pub previous: Option<u32>,
    pub status: LateRestoreStatus,
}

#[derive(Clone, Copy)]
pub enum LateRestoreStatus {
    Restored,
    Person,
    Coverage,
    Stale,
    WmRefused,
}

use LateRestoreStatus::{Coverage, Person, Restored, Stale, WmRefused};

#[derive(Clone, Copy)]
pub(super) struct History {
    inputs: u64,
    changes: u64,
    target_requests: u64,
    previous_requests: u64,
}

impl History {
    pub(super) fn before_request(seat: &Seat, target: u32, previous: Option<u32>) -> Option<Self> {
        seat.connection.watch_active_window().ok()?;
        let mut observer = seat.observer.try_lock().ok()?;
        seat.consume(&mut observer, None, None).ok()?;
        if seat.connection.active_window().ok()? != previous {
            return None;
        }
        Some(Self {
            inputs: observer.inputs,
            changes: observer.active_changes.count,
            target_requests: observer.watches.get(&target)?.front_requests,
            previous_requests: observer.watches.get(&previous?)?.front_requests,
        })
    }

    fn changes_after(
        self,
        restore: &Restore,
        previous: &WindowRecord,
        requested_restore: bool,
        require_above: bool,
    ) -> Result<ActiveChanges, LateRestoreStatus> {
        let seat = &restore.seat;
        let mut observer = seat.observer.try_lock().map_err(|_| Coverage)?;
        seat.consume(&mut observer, None, None)
            .map_err(|_| Coverage)?;
        if observer.inputs != self.inputs || observer.inputs != restore.sample.inputs {
            return Err(Person);
        }
        // The original request must be visible to this observer, and must be
        // the only request for either XID apart from our own restore write.
        let target = restore.target.observed(&observer).ok_or(Stale)?;
        let previous = previous.observed(&observer).ok_or(Stale)?;
        if require_above
            && restore
                .above
                .as_ref()
                .is_some_and(|window| window.observed(&observer).is_none())
        {
            return Err(Stale);
        }
        if target.front_requests != self.target_requests.wrapping_add(1)
            || previous.front_requests
                != self
                    .previous_requests
                    .wrapping_add(u64::from(requested_restore))
        {
            return Err(Stale);
        }
        Ok(ActiveChanges {
            count: observer.active_changes.count.wrapping_sub(self.changes),
            ..observer.active_changes
        })
    }
}

struct ActivationTransition {
    from: u32,
    to: u32,
    baseline: u64,
    saw_no_active: bool,
}

impl ActivationTransition {
    fn new(from: u32, to: u32, baseline: u64) -> Self {
        Self {
            from,
            to,
            baseline,
            saw_no_active: false,
        }
    }

    fn observe(
        &mut self,
        active: Option<u32>,
        core: Option<u32>,
        read_sequence: u64,
        notifications: ActiveChanges,
    ) -> Result<bool, LateRestoreStatus> {
        let changes = notifications.count.wrapping_sub(self.baseline);
        let [penultimate, latest] = notifications.last_two;
        // The server puts its last processed request sequence on each event
        // to this connection. An event at or after GetProperty's sequence
        // did not change the value returned by that read.
        let one_before_read = match changes {
            1 => latest < read_sequence,
            2 => penultimate < read_sequence && latest >= read_sequence,
            _ => false,
        };
        match active {
            // Some window managers publish None during FocusOut. Accept it
            // only if we actually read it with exactly one notification and
            // core focus is not on another window. PropertyNotify has no
            // value: two notifications followed by the target prove nothing
            // about which window, if any, was active in between.
            None if one_before_read && core.is_none_or(|id| id == self.from || id == self.to) => {
                self.saw_no_active = true;
                Ok(false)
            }
            Some(id) if id == self.to && changes == 1 + u64::from(self.saw_no_active) => Ok(true),
            Some(id) if id == self.from && changes <= 1 && !self.saw_no_active => Ok(false),
            _ => Err(Stale),
        }
    }
}

impl Restore {
    pub(super) fn watch_late(
        &self,
        bound: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> LateRestoreStatus {
        self.try_late(bound, stopped)
            .unwrap_or_else(|status| status)
    }

    fn try_late(
        &self,
        bound: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Result<LateRestoreStatus, LateRestoreStatus> {
        let end = self.origin + bound;
        let _scope = x11::bracket_scope(end);
        let previous = self.previous.as_ref().ok_or(Stale)?;
        let history = self.history.get().copied().flatten().ok_or(Coverage)?;
        let x = &self.seat.connection;
        let target = self.target.id;
        let mut transition = ActivationTransition::new(previous.id, target, 0);
        let mut restore_end = None;
        let mut restacked = false;
        loop {
            let until = restore_end.unwrap_or(end);
            if stopped() {
                return Err(Stale);
            }
            if Instant::now() >= until {
                return Err(if restore_end.is_some() {
                    WmRefused
                } else {
                    Stale
                });
            }
            let _poll = x11::bracket_scope(until);
            let Some(_lane) = self.seat.try_take() else {
                std::thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
                continue;
            };
            let (active, read_sequence) = x.active_window_at().map_err(|_| Coverage)?;
            let core = if active.is_none() {
                x.input_focus().map_err(|_| Coverage)?
            } else {
                None
            };
            let changes = history.changes_after(self, previous, restore_end.is_some(), false)?;
            if transition.observe(active, core, read_sequence, changes)? {
                (self.epoch)().map_err(|_| Coverage)?;
                let expected = active.ok_or(Stale)?;
                let _grab_scope = x11::bracket_scope(until.min(Instant::now() + super::GRAB_LIMIT));
                let _grab = x.grab_server().map_err(|_| Coverage)?;
                if x.active_window().map_err(|_| Coverage)? != Some(expected)
                    || x.input_focus().map_err(|_| Coverage)? != Some(expected)
                    || !previous.viewable_incarnation()
                    || !self.target.viewable_incarnation()
                {
                    return Err(Stale);
                }
                let needs_restack = if restore_end.is_some() {
                    let stack = x.client_stack().map_err(|_| Coverage)?;
                    let index = stack.iter().position(|&id| id == target).ok_or(Stale)?;
                    stack.get(index + 1).copied() != self.above_id
                } else {
                    false
                };
                let will_restack = needs_restack && !restacked;
                if will_restack
                    && self
                        .above
                        .as_ref()
                        .is_some_and(|above| !above.viewable_incarnation())
                {
                    return Err(Stale);
                }
                let final_changes =
                    history.changes_after(self, previous, restore_end.is_some(), will_restack)?;
                if final_changes.count != changes.count || stopped() {
                    return Err(Stale);
                }
                if restore_end.is_none() {
                    x.request_active(previous.id, Some(target))
                        .map_err(|_| WmRefused)?;
                    restore_end = Some(end.min(Instant::now() + RESTORE_WAIT));
                    transition =
                        ActivationTransition::new(target, previous.id, final_changes.count);
                } else if !needs_restack {
                    return Ok(Restored);
                } else if will_restack {
                    x.request_restack(target, self.above_id)
                        .map_err(|_| WmRefused)?;
                    restacked = true;
                }
            }
            drop(_lane);
            std::thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
        }
    }

    pub(super) fn remedy(&self) -> String {
        let _scope = x11::bracket_scope(Instant::now() + super::GRAB_LIMIT);
        let label = |window: &WindowRecord| {
            self.seat
                .connection
                .window_label(window.id)
                .ok()
                .and_then(|label| plain_label(&label))
        };
        let target = label(&self.target).map_or_else(
            || "the requested window".to_owned(),
            |label| format!("\"{label}\""),
        );
        let previous = self.previous.as_ref().and_then(label).map_or_else(
            || "the previous window".to_owned(),
            |label| format!("\"{label}\""),
        );
        if self.late {
            format!(
                "Watch for {target}: it may come forward late; switch back to {previous} if needed"
            )
        } else {
            format!("Could not confirm a return from {target} to {previous}; switch back to {previous} if needed")
        }
    }
}

fn plain_label(label: &str) -> Option<String> {
    let text: String = label
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(80)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_labels_are_short_and_single_line() {
        let long = "é".repeat(100);
        let label = plain_label(&format!("Editor\r\n\x1b\u{2028}\u{202e}{long}")).unwrap();
        assert_eq!(label, format!("Editor{}", "é".repeat(74)));
        assert_eq!(plain_label(" \r\n\t "), None);
    }

    #[test]
    fn one_proven_none_hop_allows_the_expected_window() {
        let notices = |count, last_two| ActiveChanges { count, last_two };
        let mut transition = ActivationTransition::new(1, 2, 0);
        assert!(matches!(
            transition.observe(Some(1), None, 4, notices(0, [0, 0])),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(None, Some(2), 6, notices(1, [0, 5])),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(None, Some(2), 7, notices(1, [0, 5])),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(Some(2), None, 9, notices(2, [5, 8])),
            Ok(true)
        ));

        let mut returning = ActivationTransition::new(2, 1, 2);
        assert!(matches!(
            returning.observe(None, None, 11, notices(3, [8, 10])),
            Ok(false)
        ));
        assert!(matches!(
            returning.observe(Some(1), None, 13, notices(4, [10, 12])),
            Ok(true)
        ));
    }

    #[test]
    fn only_a_notification_before_the_read_can_prove_the_none_hop() {
        let mut transition = ActivationTransition::new(1, 2, 0);
        let both_before = ActiveChanges {
            count: 2,
            last_two: [4, 5],
        };
        assert!(matches!(
            transition.observe(None, Some(2), 6, both_before),
            Err(Stale)
        ));
        let both_after = ActiveChanges {
            count: 2,
            last_two: [6, 7],
        };
        assert!(matches!(
            transition.observe(None, Some(2), 6, both_after),
            Err(Stale)
        ));
        let across_read = ActiveChanges {
            count: 2,
            last_two: [5, 6],
        };
        assert!(matches!(
            transition.observe(None, Some(2), 6, across_read),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(Some(2), None, 8, across_read),
            Ok(true)
        ));
    }

    #[test]
    fn two_notifications_in_one_read_do_not_prove_a_none_hop() {
        let mut transition = ActivationTransition::new(1, 2, 0);
        let changes = ActiveChanges {
            count: 2,
            last_two: [1, 2],
        };
        assert!(matches!(
            transition.observe(Some(2), None, 3, changes),
            Err(Stale)
        ));
    }

    #[test]
    fn a_third_window_is_stale_even_around_a_none_hop() {
        let mut transition = ActivationTransition::new(1, 2, 0);
        let first = ActiveChanges {
            count: 1,
            last_two: [0, 1],
        };
        assert!(matches!(
            transition.observe(None, Some(3), 2, first),
            Err(Stale)
        ));
        assert!(matches!(
            transition.observe(None, Some(2), 2, first),
            Ok(false)
        ));
        let second = ActiveChanges {
            count: 2,
            last_two: [1, 3],
        };
        assert!(matches!(
            transition.observe(Some(3), None, 4, second),
            Err(Stale)
        ));
    }
}
