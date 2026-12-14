//! Window-bound cleanup of a target that the window manager may activate after the reply.

use super::{Restore, Target, WindowRecord, WindowState, POLL, RESTORE_WAIT};
use crate::dispatch::RestoreOutcome;
use crate::platform::linux::input::{ActiveChanges, EndpointFocus};
use cerebellum_linux::x11;
use std::time::{Duration, Instant};

/// The remedy for a restore handed to the late watch after the target was
/// confirmed in front or the return request was already sent.
pub const HANDED_OFF_REMEDY: &str = crate::dispatch::LATE_RESTORE_REMEDY;

pub struct X11RestoreDecision {
    pub outcome: RestoreOutcome,
    pub late: bool,
    pub return_sent: bool,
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
    SentWithInputObserved,
    Person,
    Coverage,
    Stale,
    WmRefused,
}

use LateRestoreStatus::{Coverage, Person, Restored, SentWithInputObserved, Stale, WmRefused};

#[derive(Clone, Copy)]
pub(super) struct History {
    inputs: u64,
    changes: u64,
    target_requests: u64,
    previous_requests: u64,
    focus: CoreTransition,
    /// No active window was published when the front was requested; the
    /// previous window came from X keyboard focus instead.
    initial_none: bool,
    /// The sequence of the active-window read taken with this history.
    sequence: u64,
}

/// The observer's state just before the synchronous return request, so the
/// late watch can keep confirming that return after the reply.
#[derive(Clone, Copy)]
pub(super) struct SentBaseline {
    changes: u64,
    focus: CoreTransition,
    /// The sequence of a `None` active-window read seen after the request.
    pub(super) none: Option<u64>,
    pub(super) restacked: bool,
}

#[derive(Default)]
pub(super) struct WindowLabels {
    target: Option<String>,
    previous: Option<String>,
}

impl WindowLabels {
    pub(super) fn capture(
        seat: &super::Seat,
        target: &WindowRecord,
        previous: Option<&WindowRecord>,
    ) -> Self {
        let end = (Instant::now() + super::GRAB_LIMIT).min(x11::operation_deadline());
        let _scope = x11::bracket_scope(end);
        let Ok(mut observer) = seat.observer.try_lock() else {
            return Self::default();
        };
        let read = |window: &WindowRecord| {
            seat.connection
                .window_label(window.id)
                .ok()
                .and_then(|label| plain_label(&label))
        };
        let target_label = read(target);
        let previous_label = previous.and_then(read);
        // The label reads and destruction notifications use the same X wire.
        // Drain after reading so we keep a label only if its window ID was
        // not reused before the read.
        if seat.consume(&mut observer, None, None).is_err() {
            return Self::default();
        }
        Self {
            target: target_label.filter(|_| target.observed(&observer).is_some()),
            previous: previous_label
                .filter(|_| previous.is_some_and(|window| window.observed(&observer).is_some())),
        }
    }
}

impl History {
    /// Capture the state the return request starts from. Call it under the
    /// server grab that also sends the request.
    pub(super) fn sent_baseline(
        self,
        restore: &Restore,
        previous: &WindowRecord,
    ) -> Result<SentBaseline, LateRestoreStatus> {
        let observed = self.changes_after(restore, previous, false, false)?;
        Ok(SentBaseline {
            changes: observed.active.count,
            focus: observed.focus.reversed(),
            none: None,
            restacked: false,
        })
    }

    /// `initial` is the active window read when the bracket began, `None`
    /// when the previous window came from X keyboard focus. The history is
    /// only usable while that reading still holds.
    pub(super) fn before_request(
        target: &Target<'_>,
        initial: Option<u32>,
        previous: Option<u32>,
    ) -> Option<Self> {
        let previous = previous?;
        let seat = target.seat;
        seat.connection.watch_active_window().ok()?;
        let mut observer = seat.observer.try_lock().ok()?;
        // The window records keep these focus subscriptions until their last
        // owner drops. Subscribe before the front request is sent, so the
        // late watch also sees focus events from before the settle cutoff.
        seat.connection.watch_core_focus(previous).ok()?;
        seat.connection.watch_core_focus(target.window.id).ok()?;
        seat.consume(&mut observer, None, None).ok()?;
        let (active, sequence) =
            super::read_active_window(&seat.connection, Some(&target.none_sequence)).ok()?;
        if active != initial || initial.is_some_and(|id| id != previous) {
            return None;
        }
        let target = observer.watches.get(&target.window.id)?;
        let previous = observer.watches.get(&previous)?;
        Some(Self {
            inputs: observer.inputs,
            changes: observer.active_changes.count,
            target_requests: target.front_requests,
            previous_requests: previous.front_requests,
            focus: CoreTransition {
                from: previous.focus,
                to: target.focus,
            },
            initial_none: initial.is_none(),
            sequence,
        })
    }

    fn changes_after(
        self,
        restore: &Restore,
        previous: &WindowRecord,
        requested_restore: bool,
        require_above: bool,
    ) -> Result<Observation, LateRestoreStatus> {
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
        Ok(Observation {
            active: ActiveChanges {
                count: observer.active_changes.count.wrapping_sub(self.changes),
                ..observer.active_changes
            },
            focus: if requested_restore {
                CoreTransition {
                    from: target.focus,
                    to: previous.focus,
                }
            } else {
                CoreTransition {
                    from: previous.focus,
                    to: target.focus,
                }
            },
        })
    }
}

struct Observation {
    active: ActiveChanges,
    focus: CoreTransition,
}

#[derive(Clone, Copy)]
struct CoreTransition {
    from: EndpointFocus,
    to: EndpointFocus,
}

impl CoreTransition {
    fn reversed(self) -> Self {
        Self {
            from: self.to,
            to: self.from,
        }
    }

    fn landed(self, observed: Self, read_sequence: u64) -> Result<bool, LateRestoreStatus> {
        // Endpoint events prove departure from one window and arrival at the
        // other. The property history catches third windows announced by the
        // window manager. A same-user X client can call XSetInputFocus on an
        // unsubscribed window and leave that property untouched; that path
        // can still look like a direct endpoint transition.
        if observed.from.entered.count != self.from.entered.count
            || observed.to.left.count != self.to.left.count
            || observed.from.ambiguous != self.from.ambiguous
            || observed.to.ambiguous != self.to.ambiguous
        {
            return Err(Stale);
        }
        let left = observed.from.left;
        let entered = observed.to.entered;
        match (
            left.count.wrapping_sub(self.from.left.count),
            entered.count.wrapping_sub(self.to.entered.count),
        ) {
            (0, 0) | (1, 0) => Ok(false),
            (1, 1) if left.order < entered.order => {
                Ok(left.sequence < read_sequence && entered.sequence < read_sequence)
            }
            _ => Err(Stale),
        }
    }
}

struct ActivationTransition {
    from: u32,
    to: u32,
    baseline: u64,
    saw_no_active: bool,
    /// No active window was published at the baseline.
    starts_empty: bool,
}

impl ActivationTransition {
    fn new(from: u32, to: u32, baseline: u64) -> Self {
        Self {
            from,
            to,
            baseline,
            saw_no_active: false,
            starts_empty: false,
        }
    }

    fn observe(
        &mut self,
        active: Option<u32>,
        read_sequence: u64,
        notifications: ActiveChanges,
    ) -> Result<bool, LateRestoreStatus> {
        let changes = notifications.count.wrapping_sub(self.baseline);
        match active {
            // Still the empty property the front started from.
            None if self.starts_empty && changes == 0 => Ok(false),
            // Some window managers publish None during FocusOut. Accept it
            // only if the read can be tied to a single notification.
            None if one_before_read(changes, notifications.last_two, read_sequence) => {
                self.saw_no_active = true;
                Ok(false)
            }
            Some(id) if id == self.to && changes == 1 + u64::from(self.saw_no_active) => Ok(true),
            Some(id) if id == self.from && changes <= 1 && !self.saw_no_active => Ok(false),
            _ => Err(Stale),
        }
    }
}

fn one_before_read(changes: u64, [penultimate, latest]: [u64; 2], read_sequence: u64) -> bool {
    // The server puts its last processed request sequence on each event
    // to this connection. An event at or after GetProperty's sequence
    // did not change the value returned by that read.
    match changes {
        1 => latest < read_sequence,
        2 => penultimate < read_sequence && latest >= read_sequence,
        _ => false,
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
        if self.late_coverage_lost || !self.seat.is_live() {
            return Err(Coverage);
        }
        #[cfg(feature = "test-support")]
        self.seat
            .restore_checkpoint(super::super::restore_fixture::Checkpoint::WatchStart);
        let previous = self.previous.as_ref().ok_or(Stale)?;
        let history = self.history.get().copied().flatten().ok_or(Coverage)?;
        let x = &self.seat.connection;
        let target = self.target.id;
        let mut transition = ActivationTransition::new(previous.id, target, 0);
        transition.starts_empty = history.initial_none;
        // A None read before the history was taken is the empty property
        // the front started from, not a transition to prove.
        let mut earlier_none = self
            .none_sequence
            .get()
            .copied()
            .filter(|&sequence| !(history.initial_none && sequence <= history.sequence));
        let mut focus = history.focus;
        let mut restore_end = None;
        let mut restacked = false;
        if let Some(sent) = self.sent {
            // The synchronous path already asked for the previous window but
            // could not confirm the return. Keep confirming that one request
            // from the state it was sent in; never send a second.
            transition = ActivationTransition::new(target, previous.id, sent.changes);
            earlier_none = sent.none;
            focus = sent.focus;
            restore_end = Some(end);
            restacked = sent.restacked;
        }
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
            let (active, read_sequence) = self.read_active().map_err(|_| Coverage)?;
            let observed = match history.changes_after(self, previous, restore_end.is_some(), false)
            {
                Err(Person) if restore_end.is_some() => return Ok(SentWithInputObserved),
                result => result?,
            };
            if let Some(sequence) = earlier_none.take() {
                // The target may already be active on the watcher's first
                // poll. Prove the earlier None using the same wire's sequence.
                transition.observe(None, sequence, observed.active)?;
            }
            let landed = transition.observe(active, read_sequence, observed.active)?;
            let core_landed = focus.landed(observed.focus, read_sequence)?;
            if landed && core_landed {
                let expected = active.ok_or(Stale)?;
                // The session check can use other X connections, which the
                // server grab below would stall: check it first.
                (self.epoch)().map_err(|_| Coverage)?;
                let _finish = x11::read_cleanup_scope(end);
                let reads = x11::bracket_scope(until.min(Instant::now() + super::GRAB_LIMIT));
                let grab = x.grab_server().map_err(|_| Coverage)?;
                let decided = (|| -> Result<Option<LateRestoreStatus>, LateRestoreStatus> {
                    // Every fact below comes from one snapshot under this grab.
                    let snapshot = self.read_snapshot().map_err(|_| Coverage)?;
                    let read_sequence = snapshot.sequence;
                    let landing = if restore_end.is_some() {
                        previous.id
                    } else {
                        target
                    };
                    if snapshot.active != Some(expected)
                        || !snapshot.focus_in(landing)
                        || !snapshot
                            .previous
                            .is_some_and(|state| state.is_ok_and(WindowState::usable))
                        || !snapshot.target.usable()
                    {
                        return Err(Stale);
                    }
                    let needs_restack = if restore_end.is_some() {
                        if !snapshot.stack.contains(&target) {
                            return Err(Stale);
                        }
                        !snapshot.stack_restored(target, self.above_id)
                    } else {
                        false
                    };
                    let will_restack = needs_restack && !restacked;
                    if will_restack
                        && snapshot
                            .above
                            .is_some_and(|above| !above.is_ok_and(WindowState::usable))
                    {
                        return Err(Stale);
                    }
                    let final_observed = match history.changes_after(
                        self,
                        previous,
                        restore_end.is_some(),
                        will_restack,
                    ) {
                        Err(Person) if restore_end.is_some() => {
                            return Ok(Some(SentWithInputObserved))
                        }
                        result => result?,
                    };
                    if final_observed.active.count != observed.active.count
                        || !focus.landed(final_observed.focus, read_sequence)?
                        || stopped()
                    {
                        return Err(Stale);
                    }
                    if restore_end.is_none() || will_restack || !needs_restack {
                        // Grab-safe: no request on another X connection.
                        // It also runs before reporting `restored`, so the
                        // proof is from the session still in use.
                        (self.revalidate)().map_err(|_| Coverage)?;
                        #[cfg(feature = "test-support")]
                        self.seat.restore_checkpoint(
                            super::super::restore_fixture::Checkpoint::LateRestoreRevalidated,
                        );
                        // A new call on either app can stop the watch during
                        // the session recheck. Check again before the write.
                        if stopped() {
                            return Err(Stale);
                        }
                        if Instant::now() >= until {
                            return Err(WmRefused);
                        }
                    }
                    if restore_end.is_none() {
                        x.request_active(previous.id, Some(target))
                            .map_err(|_| WmRefused)?;
                        #[cfg(feature = "test-support")]
                        self.seat.restore_checkpoint(
                            super::super::restore_fixture::Checkpoint::RestoreSent,
                        );
                        match history.changes_after(self, previous, true, false) {
                            Err(Person) => return Ok(Some(SentWithInputObserved)),
                            result => {
                                result?;
                            }
                        }
                        restore_end = Some(end.min(Instant::now() + RESTORE_WAIT));
                        transition = ActivationTransition::new(
                            target,
                            previous.id,
                            final_observed.active.count,
                        );
                        focus = final_observed.focus.reversed();
                    } else if !needs_restack {
                        return Ok(Some(Restored));
                    } else if will_restack {
                        x.request_restack(target, self.above_id)
                            .map_err(|_| WmRefused)?;
                        restacked = true;
                    }
                    Ok(None)
                })();
                super::snapshot::release(reads, grab);
                if let Some(status) = decided? {
                    return Ok(status);
                }
            }
            drop(_lane);
            std::thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
        }
    }

    pub(super) fn remedy(&self, confirmed: bool) -> String {
        let target = self.labels.target.as_deref().map_or_else(
            || "the requested window".to_owned(),
            |label| format!("\"{label}\""),
        );
        let previous = self.labels.previous.as_deref().map_or_else(
            || "the previous window".to_owned(),
            |label| format!("\"{label}\""),
        );
        if self.late && !confirmed && self.sent.is_none() {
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
            transition.observe(Some(1), 4, notices(0, [0, 0])),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(None, 6, notices(1, [0, 5])),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(None, 7, notices(1, [0, 5])),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(Some(2), 9, notices(2, [5, 8])),
            Ok(true)
        ));

        let mut returning = ActivationTransition::new(2, 1, 2);
        assert!(matches!(
            returning.observe(None, 11, notices(3, [8, 10])),
            Ok(false)
        ));
        assert!(matches!(
            returning.observe(Some(1), 13, notices(4, [10, 12])),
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
            transition.observe(None, 6, both_before),
            Err(Stale)
        ));
        let both_after = ActiveChanges {
            count: 2,
            last_two: [6, 7],
        };
        assert!(matches!(
            transition.observe(None, 6, both_after),
            Err(Stale)
        ));
        let across_read = ActiveChanges {
            count: 2,
            last_two: [5, 6],
        };
        assert!(matches!(
            transition.observe(None, 6, across_read),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(Some(2), 8, across_read),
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
            transition.observe(Some(2), 3, changes),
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
        assert!(matches!(transition.observe(None, 2, first), Ok(false)));
        let second = ActiveChanges {
            count: 2,
            last_two: [1, 3],
        };
        assert!(matches!(transition.observe(Some(3), 4, second), Err(Stale)));
    }

    #[test]
    fn a_second_none_notification_is_stale() {
        let mut transition = ActivationTransition::new(1, 2, 0);
        assert!(matches!(
            transition.observe(
                None,
                2,
                ActiveChanges {
                    count: 1,
                    last_two: [0, 1]
                }
            ),
            Ok(false)
        ));
        assert!(matches!(
            transition.observe(
                None,
                4,
                ActiveChanges {
                    count: 2,
                    last_two: [1, 3]
                }
            ),
            Err(Stale)
        ));
    }

    #[test]
    fn a_landing_needs_ordered_core_events_before_the_property_read() {
        use crate::platform::linux::input::FocusNotices;
        let baseline = CoreTransition {
            from: EndpointFocus::default(),
            to: EndpointFocus::default(),
        };
        let mut seen = baseline;
        seen.from.left = FocusNotices {
            sequence: 10,
            order: 1,
            count: 1,
        };
        assert!(matches!(baseline.landed(seen, 11), Ok(false)));
        seen.to.entered = FocusNotices {
            sequence: 11,
            order: 2,
            count: 1,
        };
        assert!(matches!(baseline.landed(seen, 11), Ok(false)));
        assert!(matches!(baseline.landed(seen, 12), Ok(true)));
        seen.from.entered.count += 1;
        assert!(matches!(baseline.landed(seen, 12), Err(Stale)));
    }
}
