//! What a sequence leaves in the idle history when the observer's marker is
//! the only event it posted into the session.
//!
//! macOS and Windows count that marker in their idle time. Without a carry the
//! next idle gate would read the marker's age and take our own event for the
//! person's. On macOS a pointer sequence records its own carry, from its last
//! pointer event. This one serves every other sequence: a fronted read,
//! keystrokes that go to one process, a needs-front press and a one-way front.
//! On Windows it serves the fronted read, the only sequence there that posts
//! nothing but the marker. Typing and pointer actions leave no carry.
//!
//! The next gate believes a carry over a raw idle time that is up to
//! [`HID_IDLE_TABLE_LAG_MS`] younger than the marker, so a carry could hide a
//! person's input in that stretch. It is recorded only when all of these say
//! that nothing but our own events arrived since the idle reading:
//!
//! - the sequence's own session tap, which sees pointer movement and other
//!   programs' events too, and which must still be enabled;
//! - the process-wide hardware observer, whose coverage must reach back to
//!   the idle reading without a gap;
//! - the hardware table's own time since the last key press, button press or
//!   scroll. Event taps receive no keys while an application has secure
//!   keyboard entry on, and the marker, a pointer move, is not in this time.
//!
//! Windows has no such table. Its last-input time counts every device, touch
//! and pen included, and our marker too. The Windows observer therefore follows
//! that time through the whole sequence and answers for the last point only if
//! nothing but the marker moved it.
//!
//! Anything else clears the carry, and the next gate reads the raw idle time.

use std::time::{Duration, Instant};

use super::{hardware_input_since, FrontingBracketHost, HardwareInputSnapshot, RestoreStatus};
use crate::dispatch::seize::{
    begin_observed_sequence_using, non_self_seen, observed_tail_deadline, HeartbeatProbe,
    ObservedPostRefusal, ObservedSequenceHooks, SeizeWatcher, UserIdleEstimator,
    OBSERVER_HEARTBEAT_BOUND_MS,
};
use crate::fronting_clock::now;
use crate::platform::IdleReading;

/// What a host whose marker counts as input can say about the input that
/// marker might hide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkerTailEvidence {
    /// The sequence's own tap is still enabled. A tap the platform disabled
    /// is never enabled again, so an enabled one has had no gap.
    pub observer_live: bool,
    /// Time since the last key press, button press or scroll in the hardware
    /// table, whoever caused it. On Windows, time since the last input of any
    /// kind that wasn't the marker, and 0 if there may have been some since
    /// the idle reading.
    pub deliberate_idle: IdleReading,
}

/// One sequence's idle reading and marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkerSequence {
    /// Before the idle table was read: input from here on is not in that
    /// reading.
    reading_began: Instant,
    /// The same moment on the host's clock, which the process-wide
    /// observer's timestamps are on.
    reading_began_ms: u64,
    pub(super) user_idle: IdleReading,
    /// The instant `user_idle` is true for.
    pub(super) idle_read_at: Instant,
    marker_at: Instant,
}

impl MarkerSequence {
    pub(super) fn reading_began(&self) -> Instant {
        self.reading_began
    }

    pub(super) fn reading_began_ms(&self) -> u64 {
        self.reading_began_ms
    }
}

/// How a sequence ended, as its idle history needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerSequenceEnd {
    /// It did all it was asked to and the person's application is in front,
    /// so the rest of the marker's tail may be waited for.
    PersonInFront,
    /// It did all it was asked to and the target stays in front. Nothing is
    /// waited for.
    TargetInFront,
    /// It was refused or stopped, the person acted, or their application was
    /// not seen back in front.
    Stopped,
}

impl MarkerSequenceEnd {
    /// The end of a sequence that completed unless `stopped`, by what became
    /// of the person's application.
    pub(super) fn after_restore(stopped: bool, restore: RestoreStatus) -> Self {
        match restore {
            RestoreStatus::Restored | RestoreStatus::NotNeeded if !stopped => Self::PersonInFront,
            _ => Self::Stopped,
        }
    }
}

/// What the idle history does with a finished sequence's marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerOutcome {
    /// The marker is not what the next idle reading sees: this host's marker
    /// does not count as input, or a pointer sequence recorded its own posts.
    NotCounted,
    /// Only our own events arrived: carry the person's idle time over the
    /// marker.
    Carry(MarkerSequence),
    /// Something else arrived, or that could not be ruled out.
    Clear,
}

/// Start an observed sequence on `host`, as [`begin_observed_sequence`] does,
/// remembering when idle was read and when the marker went.
///
/// `estimate` gets the raw idle reading and an instant taken after it, never
/// before: opening the tap takes time, and an earlier instant would let the
/// estimator take that much more input for the lag of our own last post.
///
/// [`begin_observed_sequence`]: crate::dispatch::begin_observed_sequence
pub fn begin_marker_sequence<H: FrontingBracketHost>(
    host: &mut H,
    watcher: &mut SeizeWatcher,
    estimate: impl FnOnce(IdleReading, Instant) -> IdleReading,
) -> Result<(Option<H::Tap>, HeartbeatProbe, MarkerSequence), ObservedPostRefusal> {
    let our_pid = host.our_pid();
    let host = std::cell::RefCell::new(host);
    let began = std::cell::Cell::new((now(), 0));
    let idle_read_at = std::cell::Cell::new(now());
    let (tap, user_idle, (probe, marker_at)) = begin_observed_sequence_using(
        |hid_idle| {
            idle_read_at.set(now());
            estimate(hid_idle, idle_read_at.get())
        },
        watcher,
        our_pid,
        ObservedSequenceHooks {
            create_tap: || host.borrow_mut().create_tap(),
            read_idle: || {
                let mut host = host.borrow_mut();
                began.set((now(), host.now_ms()));
                host.read_idle()
            },
            drain: |tap: &Option<H::Tap>| match tap {
                Some(tap) => host.borrow_mut().drain(tap),
                None => Vec::new(),
            },
            post_heartbeat: || (host.borrow_mut().post_heartbeat(), now()),
        },
    )?;
    let (reading_began, reading_began_ms) = began.get();
    Ok((
        tap,
        probe,
        MarkerSequence {
            reading_began,
            reading_began_ms,
            user_idle,
            idle_read_at: idle_read_at.get(),
            marker_at,
        },
    ))
}

/// Decide what `sequence`'s marker leaves behind, once the sequence is over.
///
/// The person's input counts until [`HID_IDLE_TABLE_LAG_MS`] after the marker,
/// and one more [`OBSERVER_HEARTBEAT_BOUND_MS`] passes before the last look,
/// so an event from the end of that stretch has reached the tap. Only a
/// sequence that gave the person's application back waits for the rest of it.
///
/// [`HID_IDLE_TABLE_LAG_MS`]: crate::dispatch::HID_IDLE_TABLE_LAG_MS
pub fn finish_marker_sequence<H: FrontingBracketHost>(
    host: &mut H,
    tap: &H::Tap,
    sequence: MarkerSequence,
    ended: MarkerSequenceEnd,
) -> MarkerOutcome {
    let our_pid = host.our_pid();
    let watched_until = observed_tail_deadline(sequence.marker_at)
        + Duration::from_millis(OBSERVER_HEARTBEAT_BOUND_MS);
    let evidence = loop {
        // Taken before the looks below, so that they cover everything up to
        // `watched_until` once it has passed.
        let looked_at = now();
        let Some(evidence) = host.marker_tail_evidence(tap) else {
            return MarkerOutcome::NotCounted;
        };
        let why = if ended == MarkerSequenceEnd::Stopped {
            Some(ClearedBy::Stopped)
        } else if !evidence.observer_live {
            Some(ClearedBy::TapDisabled)
        } else if deliberate_input_since(evidence.deliberate_idle, sequence.reading_began) {
            Some(ClearedBy::HardwareTable)
        } else if non_self_seen(host.drain(tap), our_pid) {
            Some(ClearedBy::Tap)
        } else {
            None
        };
        if let Some(why) = why {
            return cleared(why, sequence, evidence);
        }
        let left = watched_until.saturating_duration_since(looked_at);
        if left.is_zero() {
            break evidence;
        }
        if ended != MarkerSequenceEnd::PersonInFront {
            return cleared(ClearedBy::NotWaitedFor, sequence, evidence);
        }
        host.pause_ms(ceil_ms(left));
    };
    if observer_may_have_missed_input(host.hardware_input_snapshot(), sequence.reading_began_ms) {
        return cleared(ClearedBy::HardwareObserver, sequence, evidence);
    }
    #[cfg(feature = "desk-probe")]
    probe::note(None, sequence, evidence);
    MarkerOutcome::Carry(sequence)
}

/// The condition that ended a sequence without a carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearedBy {
    /// The sequence was refused or stopped, or the person acted in it.
    Stopped,
    /// The sequence's own tap was disabled.
    TapDisabled,
    /// The hardware table showed a key, button or scroll, or was unreadable.
    HardwareTable,
    /// The tap saw an event that was not ours.
    Tap,
    /// The target stayed in front, so the marker's tail was not waited for.
    NotWaitedFor,
    /// The process-wide observer saw input or could not vouch for the time.
    HardwareObserver,
}

fn cleared(
    why: ClearedBy,
    sequence: MarkerSequence,
    evidence: MarkerTailEvidence,
) -> MarkerOutcome {
    #[cfg(feature = "desk-probe")]
    probe::note(Some(why), sequence, evidence);
    #[cfg(not(feature = "desk-probe"))]
    let _ = (why, sequence, evidence);
    MarkerOutcome::Clear
}

/// What finished sequences left behind, for the desk probe's log.
#[cfg(feature = "desk-probe")]
pub mod probe {
    use std::collections::VecDeque;
    use std::sync::{Mutex, PoisonError};
    use std::time::Instant;

    use super::{ClearedBy, MarkerSequence, MarkerTailEvidence};
    use crate::fronting_clock::now;

    /// How one sequence's marker was decided.
    #[derive(Debug, Clone, Copy)]
    pub struct MarkerEnd {
        /// `None` when the person's idle time was carried over the marker.
        pub cleared_by: Option<ClearedBy>,
        pub reading_began: Instant,
        pub marker_at: Instant,
        pub decided_at: Instant,
        pub evidence: MarkerTailEvidence,
    }

    /// Enough for one measurement of the probe; a longer one keeps the newest.
    const KEPT: usize = 32;

    static ENDS: Mutex<VecDeque<MarkerEnd>> = Mutex::new(VecDeque::new());

    pub(super) fn note(
        cleared_by: Option<ClearedBy>,
        sequence: MarkerSequence,
        evidence: MarkerTailEvidence,
    ) {
        let mut ends = ENDS.lock().unwrap_or_else(PoisonError::into_inner);
        if ends.len() == KEPT {
            ends.pop_front();
        }
        ends.push_back(MarkerEnd {
            cleared_by,
            reading_began: sequence.reading_began,
            marker_at: sequence.marker_at,
            decided_at: now(),
            evidence,
        });
    }

    /// The ends since the last call, oldest first.
    pub fn take() -> Vec<MarkerEnd> {
        ENDS.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }
}

/// Whether the hardware table shows a key press, button press or scroll since
/// `since`. An unreadable table counts as one. The marker doesn't, because it is
/// a pointer movement.
pub fn deliberate_input_since(deliberate_idle: IdleReading, since: Instant) -> bool {
    // `now` is read after the table, and rounded up against a reading that
    // was rounded down: both can only make older input look newer.
    let elapsed = ceil_ms(now().saturating_duration_since(since));
    !matches!(deliberate_idle, IdleReading::Milliseconds(idle) if idle > elapsed)
}

/// Whether the process-wide observer saw hardware input since `since_ms`, or
/// cannot vouch for all of that time.
pub(super) fn observer_may_have_missed_input(
    snapshot: Option<HardwareInputSnapshot>,
    since_ms: u64,
) -> bool {
    // Input from before the host's clock began is reported as 0, which is
    // also the reading's own millisecond when the reading came that early.
    // The hardware table, already checked, tells the two apart.
    let snapshot = snapshot.map(|snapshot| HardwareInputSnapshot {
        last_input_ms: snapshot.last_input_ms.filter(|last| *last > 0),
        ..snapshot
    });
    hardware_input_since(snapshot, since_ms)
}

fn ceil_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

impl UserIdleEstimator {
    /// Take over what a finished sequence's marker left behind.
    pub fn apply_marker(&mut self, outcome: MarkerOutcome) {
        match outcome {
            MarkerOutcome::NotCounted => {}
            MarkerOutcome::Clear => self.clear_carry(),
            // Another sequence can start once this one gave up the fronting
            // lock. Its later post is the one the next reading sees.
            MarkerOutcome::Carry(sequence) if self.posted_after(sequence.marker_at) => {}
            MarkerOutcome::Carry(sequence) => self.sequence_finished(
                sequence.marker_at,
                sequence.user_idle,
                sequence
                    .marker_at
                    .saturating_duration_since(sequence.idle_read_at),
            ),
        }
    }
}
