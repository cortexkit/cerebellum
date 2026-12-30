//! When a consent answer that grants access for 30 minutes was given.
//!
//! A card's answer is usually applied by the call that waits on it, moments
//! after the person chose. It can also be much later: the computer can sleep in
//! between, and an answer that arrives after that call stopped waiting is
//! applied by the session's next admitted call draining the answers feed. The 30
//! minutes the person was offered run from their answer, so both name the
//! answer's time here while they apply the answer, and the grant writers take
//! their window from it.
//!
//! The wall clock can be set, also between the answer and its use, so it can't say
//! how long ago an answer was given. Only the elapsed reading that Approvals took
//! with the answer can. An answer without one grants nothing for 30 minutes, and
//! the person is asked again, as for a website.
//!
//! The same time says whether a permission that was removed may come back: an
//! answer from before the removal must not write it again.
//!
//! **Which clock decides.** The elapsed clock, which counts sleep and which
//! nobody can set. It starts anew with the computer, and an answer's reading
//! doesn't say in which run of the computer it was taken. So for a card that
//! outlived a restart of this module the wall time is needed as well: together
//! the two say when that run of the computer began.
//!
//! **If the computer's clock was wrong for an afternoon:** nothing changes for a
//! card that is raised after the removal, because the order in which this module
//! did the two proves it, or for one that is answered in the same run of this
//! module. For a card that outlived a restart, the two readings then give a start
//! of the computer that fits no other reading. The order is unclear, so the
//! answer doesn't count and the Fonso asks again. Nothing that was removed comes
//! back. Only an older Approvals, whose answers have no elapsed reading, leaves
//! nothing but the wall time to compare.

use std::cell::Cell;

use serde::{Deserialize, Serialize};

use super::wire::Record;

/// How long a "for 30 minutes" choice grants access.
pub const THIRTY_MINUTES_MS: u64 = 30 * 60 * 1000;

/// What is known about when an answer was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnswerTime {
    /// The consent service's record says when the person answered.
    Answered(u64),
    /// The record carries no answer time, but the card was raised then: the
    /// answer came no earlier, so its 30 minutes end no later than 30 minutes
    /// after this.
    RaisedNoEarlierThan(u64),
    /// Neither time is known (a card raised by an older cerebellum build, and
    /// an answer record from the approval service, Cingulate, that carries no
    /// answer time). No 30-minute window can be bounded,
    /// so such an answer grants nothing.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Applying {
    time: AnswerTime,
    /// The elapsed clock's reading, in milliseconds, when this computer
    /// accepted the answer. `None` when the record doesn't vouch for one.
    uptime_ms: Option<u64>,
    raised: Raised,
}

/// What is known about when the card was raised, apart from any clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Raised {
    /// Whoever applies the answer didn't say.
    Unsaid,
    /// By this run of the module, when it knew this many removals.
    AfterRemovals(u64),
    /// Before this module started, so the answer can be older than the start of
    /// the computer, too.
    BeforeStart,
}

thread_local! {
    static APPLYING: Cell<Option<Applying>> = const { Cell::new(None) };
}

/// Run `apply`, a synchronous application of one answer, with that answer's
/// time in effect for the grant writers it calls.
#[cfg(any(test, permission_fixtures))]
pub(crate) fn applying<T>(
    time: AnswerTime,
    uptime_ms: Option<u64>,
    apply: impl FnOnce() -> T,
) -> T {
    applying_card(time, uptime_ms, Raised::Unsaid, apply)
}

fn apply_as<T>(answer: Applying, apply: impl FnOnce() -> T) -> T {
    struct Restore(Option<Applying>);
    impl Drop for Restore {
        fn drop(&mut self) {
            APPLYING.with(|cell| cell.set(self.0));
        }
    }
    let _restore = Restore(APPLYING.with(|cell| cell.replace(Some(answer))));
    apply()
}

/// Run `apply`, a synchronous application of an answer that the consent service
/// recorded, with that answer's time in effect for the grant writers it calls.
/// This computer raised the card at `raised_at_ms`.
pub(crate) fn applying_recorded<T>(
    record: &Record,
    raised_at_ms: Option<u64>,
    apply: impl FnOnce() -> T,
) -> T {
    applying_recorded_card(record, raised_at_ms, Raised::Unsaid, apply)
}

/// [`applying_recorded`] for a card of which it's known whether this run of the
/// module raised it.
pub(crate) fn applying_recorded_card<T>(
    record: &Record,
    raised_at_ms: Option<u64>,
    raised: Raised,
    apply: impl FnOnce() -> T,
) -> T {
    let answered_at_ms = record
        .raw
        .get("answered_at_ms")
        .and_then(serde_json::Value::as_u64);
    let time = match answered_at_ms {
        Some(at) => AnswerTime::Answered(at),
        None => raised_at_ms.map_or(AnswerTime::Unknown, AnswerTime::RaisedNoEarlierThan),
    };
    apply_as(
        Applying {
            time,
            uptime_ms: record.answered_uptime_ms(),
            raised,
        },
        apply,
    )
}

/// [`applying`] for a card of which it's known whether this run of the module
/// raised it.
#[cfg(any(test, permission_fixtures))]
pub(crate) fn applying_card<T>(
    time: AnswerTime,
    uptime_ms: Option<u64>,
    raised: Raised,
    apply: impl FnOnce() -> T,
) -> T {
    apply_as(
        Applying {
            time,
            uptime_ms,
            raised,
        },
        apply,
    )
}

/// What is known about when the card of the answer that is being applied now was
/// raised.
pub(crate) fn raised() -> Raised {
    APPLYING
        .with(Cell::get)
        .map_or(Raised::Unsaid, |answer| answer.raised)
}

/// The time of the answer that is being applied now, for a row that keeps it and
/// for a writer that only runs after its application is over and calls
/// `applying_again`.
pub(crate) fn current() -> Option<Applying> {
    APPLYING.with(Cell::get)
}

/// Run `apply` with the answer's time that [`current`] returned in effect.
#[cfg(takeover_timed_approval_reviewed)]
pub(crate) fn applying_again<T>(answer: Option<Applying>, apply: impl FnOnce() -> T) -> T {
    match answer {
        Some(answer) => apply_as(answer, apply),
        None => apply(),
    }
}

impl Applying {
    /// The elapsed reading of the answer. One from after `uptime_ms`, which is
    /// the reading now, or from before the clock began can't place it.
    fn placed_at(&self, uptime_ms: u64) -> Option<u64> {
        self.uptime_ms
            .filter(|answered| (1..=uptime_ms).contains(answered))
    }

    /// Whether it's certain that the answer, which was applied at `applied`, was given
    /// after `wall_ms`. The wall clock can have been set between the answer and its
    /// use, so an elapsed reading has to fit to the wall time.
    pub(crate) fn was_given_after(&self, wall_ms: u64, applied: Moment) -> bool {
        let (at, fits) = match self.time {
            AnswerTime::Answered(at) => {
                let answered = Moment {
                    uptime_ms: self.uptime_ms,
                    wall_ms: at,
                };
                let fits =
                    self.uptime_ms.is_none() || applied.clock_moved_since(answered).is_some();
                (at, fits)
            }
            AnswerTime::RaisedNoEarlierThan(at) => (at, true),
            AnswerTime::Unknown => return false,
        };
        fits && (wall_ms + 1..=applied.wall_ms).contains(&at)
    }
}

/// One moment on both clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Moment {
    /// The elapsed clock in milliseconds. `None` when it can't be read.
    pub(crate) uptime_ms: Option<u64>,
    pub(crate) wall_ms: u64,
}

impl Moment {
    /// By how many milliseconds the wall clock was moved between the two. `None` if it was
    /// more than [`SAME_RUN_MS`], if the computer started again in between, or if an
    /// elapsed reading is missing: then no two wall times can be compared.
    pub(crate) fn clock_moved_since(self, other: Self) -> Option<u64> {
        let (one, two) = self.uptime_ms.zip(other.uptime_ms)?;
        let moved = run_began(self.wall_ms, one) - run_began(other.wall_ms, two);
        (moved.abs() <= SAME_RUN_MS).then_some(moved.unsigned_abs() as u64)
    }
}

/// How far apart two readings may put the start of the same run of the computer.
/// The two clocks drift by seconds in a week.
const SAME_RUN_MS: i128 = 2 * 60 * 1000;

/// The wall time at which this run of the computer began, by these readings.
fn run_began(wall_ms: u64, uptime_ms: u64) -> i128 {
    i128::from(wall_ms) - i128::from(uptime_ms)
}

/// Whether the computer wasn't started again between these two readings. Then the
/// elapsed clock says how much time lies between them.
pub(crate) fn in_the_same_run(earlier: Moment, now: Moment) -> bool {
    earlier
        .uptime_ms
        .zip(now.uptime_ms)
        .is_some_and(|(then, uptime)| {
            let began = run_began(earlier.wall_ms, then);
            then <= uptime && (began - run_began(now.wall_ms, uptime)).abs() <= SAME_RUN_MS
        })
}

/// Whether the answer that is being applied at `now` was given in the present run of
/// the computer, as far as both of its readings say so.
pub(crate) fn answered_in_this_run(now: Moment) -> bool {
    APPLYING
        .with(Cell::get)
        .is_none_or(|answer| match answer.time {
            AnswerTime::Answered(wall_ms) => in_the_same_run(
                Moment {
                    uptime_ms: answer.uptime_ms,
                    wall_ms,
                },
                now,
            ),
            AnswerTime::RaisedNoEarlierThan(_) | AnswerTime::Unknown => false,
        })
}

/// Whether the answer being applied at `now` was given after a permission was
/// `removed`. An answer that can't be shown to be later counts as an earlier
/// one. Without an answer's time in effect the answer is being applied as it is
/// given, so it is later.
///
/// The elapsed readings decide if both exist, because the wall clock can be set.
/// A wall time later than now shows that it was set back since the answer, so it
/// can't be compared with the removal's.
pub(crate) fn answered_after(removed: Moment, now: Moment) -> bool {
    let Some(answer) = APPLYING.with(Cell::get) else {
        return true;
    };
    let answered = now.uptime_ms.and_then(|now| answer.placed_at(now));
    if let (Some(answered), Some(removed)) = (answered, removed.uptime_ms) {
        return answered > removed;
    }
    match answer.time {
        AnswerTime::Answered(at) | AnswerTime::RaisedNoEarlierThan(at) => {
            at > removed.wall_ms && at <= now.wall_ms
        }
        AnswerTime::Unknown => false,
    }
}

/// [`answered_after`] for a card or a removal from before this module started.
/// The computer can have started again since, too, and then two elapsed readings
/// can't be compared.
///
/// They can if both put the start of the computer at the same time. Otherwise the
/// answer is later only if the run of the computer in which it was given began
/// after the removal. A run that began later than the present one never was: the
/// wall clock was ahead when the person answered.
pub(crate) fn answered_after_across_starts(removed: Moment, now: Moment) -> bool {
    let Some(answer) = APPLYING.with(Cell::get) else {
        return true;
    };
    let at = match answer.time {
        AnswerTime::Answered(at) | AnswerTime::RaisedNoEarlierThan(at) => at,
        AnswerTime::Unknown => return false,
    };
    if at > now.wall_ms {
        return false;
    }
    let (Some(answered), Some(removed_uptime)) =
        (answer.uptime_ms.filter(|ms| *ms > 0), removed.uptime_ms)
    else {
        return at > removed.wall_ms;
    };
    let answers_run = run_began(at, answered);
    if (answers_run - run_began(removed.wall_ms, removed_uptime)).abs() <= SAME_RUN_MS {
        return answered > removed_uptime;
    }
    let possible = now
        .uptime_ms
        .is_none_or(|uptime| answers_run <= run_began(now.wall_ms, uptime) + SAME_RUN_MS);
    possible && answers_run > i128::from(removed.wall_ms)
}

/// Whether the answer being applied at `now` was given before this module started
/// at `started`. One of unknown time doesn't count as that, because otherwise the
/// person would be asked again and again.
pub(crate) fn answered_before(started: Moment, now: Moment) -> bool {
    let Some(answer) = APPLYING.with(Cell::get) else {
        return false;
    };
    let answered = now.uptime_ms.and_then(|now| answer.placed_at(now));
    if let (Some(answered), Some(started)) = (answered, started.uptime_ms) {
        return answered < started;
    }
    match answer.time {
        AnswerTime::Answered(at) | AnswerTime::RaisedNoEarlierThan(at) => at < started.wall_ms,
        AnswerTime::Unknown => false,
    }
}

/// The start and end of a 30-minute grant being written at `now_ms`, or `None`
/// when its 30 minutes have already passed and nothing may be granted.
///
/// Without an answer's time in effect the answer is being applied as it is
/// given, so the window starts now. Otherwise it starts at the answer, never
/// later than now (a clock that runs ahead must not lengthen the window). An
/// answer without an elapsed reading gets no window.
pub(crate) fn thirty_minute_window(now_ms: u64) -> Option<(u64, u64)> {
    let start = match APPLYING.with(Cell::get) {
        None => now_ms,
        Some(Applying {
            uptime_ms: None, ..
        }) => return None,
        Some(applying) => match applying.time {
            AnswerTime::Answered(at) | AnswerTime::RaisedNoEarlierThan(at) => at.min(now_ms),
            AnswerTime::Unknown => return None,
        },
    };
    let end = start.saturating_add(THIRTY_MINUTES_MS);
    (end > now_ms).then_some((start, end))
}

/// How many milliseconds are left of a 30-minute approval that is kept in memory
/// and measured on the elapsed clock, which reads `uptime_ms` now. `None` when
/// they have passed, or when the answer has no elapsed reading that can place it.
///
/// Without an answer's time in effect the answer is being applied as it is given,
/// so all of them are left.
pub(crate) fn thirty_minutes_left(uptime_ms: u64) -> Option<u64> {
    let Some(answer) = APPLYING.with(Cell::get) else {
        return Some(THIRTY_MINUTES_MS);
    };
    THIRTY_MINUTES_MS
        .checked_sub(uptime_ms - answer.placed_at(uptime_ms)?)
        .filter(|left| *left > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_runs_from_the_answer_and_closes_after_thirty_minutes() {
        let now = 10 * THIRTY_MINUTES_MS;
        assert_eq!(
            thirty_minute_window(now),
            Some((now, now + THIRTY_MINUTES_MS))
        );
        let twenty_minutes_ago = now - 20 * 60 * 1000;
        applying(AnswerTime::Answered(twenty_minutes_ago), Some(1), || {
            assert_eq!(
                thirty_minute_window(now),
                Some((twenty_minutes_ago, now + 10 * 60 * 1000))
            );
        });
        // The wall time alone doesn't say how long ago the person answered.
        applying(AnswerTime::Answered(twenty_minutes_ago), None, || {
            assert_eq!(thirty_minute_window(now), None);
        });
        applying(
            AnswerTime::Answered(now - THIRTY_MINUTES_MS),
            Some(1),
            || {
                assert_eq!(thirty_minute_window(now), None);
            },
        );
        applying(
            AnswerTime::RaisedNoEarlierThan(now - 31 * 60 * 1000),
            Some(1),
            || {
                assert_eq!(thirty_minute_window(now), None);
            },
        );
        applying(AnswerTime::Answered(now + 60_000), Some(1), || {
            assert_eq!(
                thirty_minute_window(now),
                Some((now, now + THIRTY_MINUTES_MS))
            );
        });
        applying(AnswerTime::Unknown, Some(1), || {
            assert_eq!(thirty_minute_window(now), None);
        });
        assert_eq!(
            thirty_minute_window(now),
            Some((now, now + THIRTY_MINUTES_MS))
        );
    }

    /// The removal was made 300 minutes after the computer started, which was at minute
    /// 9,700 of the wall clock.
    #[test]
    fn across_starts_an_answer_is_later_only_if_both_clocks_fit_together() {
        const MINUTE: u64 = 60 * 1000;
        let moment = |wall: u64, uptime: Option<u64>| Moment {
            wall_ms: wall * MINUTE,
            uptime_ms: uptime.map(|minutes| minutes * MINUTE),
        };
        let removed = moment(10_000, Some(300));
        let same_run = moment(10_100, Some(400));
        let days_later = moment(14_320, Some(4_620));
        let next_run = moment(10_100, Some(50));
        let removed_in_next_run = moment(10_060, Some(10));
        for (case, removed, now, wall, uptime, later) in [
            ("later", removed, same_run, 10_001, Some(301), true),
            (
                "at the same time",
                removed,
                same_run,
                10_000,
                Some(300),
                false,
            ),
            ("earlier", removed, same_run, 9_999, Some(299), false),
            (
                "later, wall time only",
                removed,
                same_run,
                10_001,
                None,
                true,
            ),
            (
                "equal, wall time only",
                removed,
                same_run,
                10_000,
                None,
                false,
            ),
            ("later than now", removed, same_run, 10_101, None, false),
            // The clock was ahead when the person answered, and was set right before the
            // removal.
            ("an hour ahead", removed, same_run, 10_059, Some(299), false),
            ("a day ahead", removed, days_later, 11_439, Some(299), false),
            // The computer was started again in between, so the elapsed clock began anew.
            ("in the next run", removed, next_run, 10_060, Some(10), true),
            (
                "in the run before",
                removed,
                next_run,
                9_990,
                Some(290),
                false,
            ),
            (
                "before the removal in the next run",
                removed_in_next_run,
                next_run,
                9_999,
                Some(299),
                false,
            ),
        ] {
            let answered = moment(wall, uptime);
            let time = AnswerTime::Answered(answered.wall_ms);
            assert_eq!(
                applying(time, answered.uptime_ms, || {
                    answered_after_across_starts(removed, now)
                }),
                later,
                "{case}"
            );
        }
        applying(AnswerTime::Unknown, Some(301 * MINUTE), || {
            assert!(!answered_after_across_starts(removed, same_run));
        });
        assert!(answered_after_across_starts(removed, same_run));
    }

    #[test]
    fn only_the_elapsed_reading_of_an_answer_says_how_much_is_left() {
        const MINUTE: u64 = 60 * 1000;
        let (uptime, wall) = (100 * MINUTE, 1000 * MINUTE);
        let left = |answer: Option<(AnswerTime, Option<u64>)>| match answer {
            None => thirty_minutes_left(uptime),
            Some((time, at)) => applying(time, at, || thirty_minutes_left(uptime)),
        };
        let on_time = AnswerTime::Answered(wall);
        assert_eq!(left(None), Some(30 * MINUTE));
        assert_eq!(
            left(Some((on_time, Some(uptime - 20 * MINUTE)))),
            Some(10 * MINUTE)
        );
        assert_eq!(left(Some((on_time, Some(uptime - 30 * MINUTE)))), None);
        assert_eq!(
            left(Some((AnswerTime::Unknown, Some(uptime)))),
            Some(30 * MINUTE)
        );
        // A reading from after now, or none, can't place the answer, whatever its
        // wall time says.
        for reading in [None, Some(0), Some(uptime + 1)] {
            let answered = AnswerTime::Answered(wall - 20 * MINUTE);
            assert_eq!(left(Some((answered, reading))), None);
        }
    }
}
