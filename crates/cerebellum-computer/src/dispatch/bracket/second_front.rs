//! The one further front a call may make after a front that only measured how
//! long the previous application takes to come back.
//!
//! A front needs time set aside for its restore. Without a measured restore
//! the bracket either brings the target forward only to measure one, or finds
//! once the target is in front that the full allowance leaves no time to act.
//! In both cases nothing was sent, and the measurement is what the action was
//! missing. If that front ended well, the same call goes on instead of
//! making its caller, and for a one-time approval the person, start again.
//!
//! The person was in their own application between the two fronts, so the
//! second one is a new front and not a continuation. Before it, in this
//! order:
//!
//! 1. The bracket's ordinary checks at the start of a chunk: cancellation,
//!    input the call's tap saw, the target's window, and that a restore and
//!    the unit now fit the bound.
//! 2. The host ([`FrontingBracketHost::prepare_second_front`]): the first
//!    restore is confirmed and nothing of it is pending; the fronting lock is
//!    taken again without waiting; the action's approval is still valid. Only
//!    then does the host discard the first front's spent cutoff gate and
//!    restore obligation, so the next request makes new ones.
//! 3. The person's input since the idle gate read the idle time, by every
//!    observer there is: the tap, the hardware table's time since the last
//!    key, button or scroll, and the process-wide hardware observer.
//! 4. The application in front now, which becomes the one to put back.
//! 5. Cancellation again.
//!
//! The next thing the bracket does is request the front.
//!
//! One tap covers both fronts: it was opened before the idle gate and is
//! drained here and between posts as it is between chunks, so there is no
//! moment it did not see. A new observed sequence would post a second marker
//! and read the idle time again, and that reading would show the first
//! marker, which is our own event, as recent use. Bringing an application
//! forward posts no input event, so the first front cannot look like the
//! person either.
//!
//! No wait is added between the fronts: a bracket with several chunks adds
//! none either. The restore was confirmed by seeing the previous application
//! in front, and the target had been seen in front before it, so no
//! activation is still due.

use std::cell::RefCell;

use super::marker_idle::{deliberate_input_since, observer_may_have_missed_input};
use super::{BracketStop, FrontingBracketHost, MarkerSequence};
use crate::dispatch::seize::{observe_drained_events, AbortReason, SeizeWatcher};
use crate::platform::IdleReading;

/// The bracket's state that the checks before a second front read.
pub(super) struct SecondFront<'a, T> {
    pub(super) tap: &'a T,
    pub(super) watcher: &'a mut SeizeWatcher,
    pub(super) marker: MarkerSequence,
    pub(super) target: u32,
    pub(super) next_unit: usize,
    pub(super) cancelled: &'a dyn Fn() -> bool,
}

/// Steps 2 to 5 of the module documentation. Returns the application now in
/// front, or why the bracket stops with nothing sent.
///
/// A refusal that is neither the person's nor the caller's stops as a
/// measuring front with no further front does: [`BracketStop::BoundExceeded`].
pub(super) fn prepare<H: FrontingBracketHost>(
    host: &RefCell<&mut H>,
    front: SecondFront<'_, H::Tap>,
) -> Result<u32, BracketStop> {
    let SecondFront {
        tap,
        watcher,
        marker,
        target,
        next_unit,
        cancelled,
    } = front;
    let mut host = host.borrow_mut();
    if !host.prepare_second_front() {
        return Err(BracketStop::BoundExceeded);
    }

    let our_pid = host.our_pid();
    let drained = host.drain(tap);
    observe_drained_events(watcher, drained, our_pid, next_unit);
    let since_ms = marker.reading_began_ms();
    let table = host.observer_evidence(tap);
    let snapshot = host.hardware_input_snapshot();
    let covered = snapshot.is_some_and(|snapshot| snapshot.coverage_start_ms <= since_ms);
    let table_readable = table.is_none_or(|table| {
        table.observer_live && matches!(table.deliberate_idle, IdleReading::Milliseconds(_))
    });
    let used = table_readable
        && table.is_some_and(|table| {
            deliberate_input_since(table.deliberate_idle, marker.reading_began())
        });
    if used || (covered && observer_may_have_missed_input(snapshot, since_ms)) {
        watcher.abort(AbortReason::UserSeizedControl, next_unit, None);
    }
    if let Some(abort) = watcher.abort_decision() {
        return Err(BracketStop::Aborted(abort));
    }
    // No input was seen, but an observer cannot vouch for all of the time.
    if !covered || !table_readable {
        return Err(BracketStop::BoundExceeded);
    }

    // With the target already in front there would be nothing to put back,
    // and nothing here says who brought it forward.
    let previous = host
        .frontmost_pid()
        .filter(|previous| *previous != target)
        .ok_or(BracketStop::BoundExceeded)?;
    if cancelled() {
        return Err(BracketStop::Cancelled);
    }
    Ok(previous)
}
