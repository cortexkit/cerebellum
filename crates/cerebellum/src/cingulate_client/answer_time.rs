//! When a consent answer that grants access for 30 minutes was given.
//!
//! A card's answer is usually applied by the call that waits on it, moments
//! after the person chose. An answer that arrives after that call stopped
//! waiting is applied later, by the session's next admitted call draining the
//! answers feed, possibly long after the person answered. The 30 minutes the
//! person was offered run from their answer, not from that later drain, so the
//! drain names the answer's time here while it applies the answer, and the
//! grant writers take their window from it.

use std::cell::Cell;

/// How long a "for 30 minutes" choice grants access.
pub(crate) const THIRTY_MINUTES_MS: u64 = 30 * 60 * 1000;

/// What the drain knows about when an answer was given.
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

#[derive(Clone, Copy)]
struct Applying {
    time: AnswerTime,
    /// The elapsed clock's reading, in milliseconds, when this computer
    /// accepted the answer. `None` when the record doesn't vouch for one.
    #[cfg_attr(
        not(any(windows, test)),
        expect(dead_code, reason = "only Windows keeps 30-minute approvals in memory")
    )]
    uptime_ms: Option<u64>,
}

thread_local! {
    static APPLYING: Cell<Option<Applying>> = const { Cell::new(None) };
}

/// Run `apply`, a synchronous application of one drained answer, with that
/// answer's time in effect for the 30-minute grant writers it calls.
pub(crate) fn applying<T>(
    time: AnswerTime,
    uptime_ms: Option<u64>,
    apply: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<Applying>);
    impl Drop for Restore {
        fn drop(&mut self) {
            APPLYING.with(|cell| cell.set(self.0));
        }
    }
    let _restore = Restore(APPLYING.with(|cell| cell.replace(Some(Applying { time, uptime_ms }))));
    apply()
}

/// The start and end of a 30-minute grant being written at `now_ms`, or `None`
/// when its 30 minutes have already passed and nothing may be granted.
///
/// Outside a drain the answer is being applied as it is given, so the window
/// starts now. Inside one it starts at the answer, never later than now (a
/// clock that runs ahead must not lengthen the window).
pub(crate) fn thirty_minute_window(now_ms: u64) -> Option<(u64, u64)> {
    let start = match APPLYING.with(Cell::get).map(|applying| applying.time) {
        None => now_ms,
        Some(AnswerTime::Answered(at)) => at.min(now_ms),
        Some(AnswerTime::RaisedNoEarlierThan(at)) => at.min(now_ms),
        Some(AnswerTime::Unknown) => return None,
    };
    let end = start.saturating_add(THIRTY_MINUTES_MS);
    (end > now_ms).then_some((start, end))
}

/// How many milliseconds are left of a 30-minute approval that is kept in memory
/// and measured on the elapsed clock, which reads `uptime_ms` now. `None` when
/// they have passed.
///
/// In a drain the elapsed reading of the answer decides, so that setting the
/// wall clock can't lengthen the approval. An answer without one is placed by
/// its wall time, as for a grant with a wall expiry.
#[cfg(any(windows, test))]
pub(crate) fn thirty_minutes_left(uptime_ms: u64, now_ms: u64) -> Option<u64> {
    let answered = APPLYING
        .with(Cell::get)
        .and_then(|applying| applying.uptime_ms)
        .filter(|answered| (1..=uptime_ms).contains(answered));
    match answered {
        Some(answered) => THIRTY_MINUTES_MS
            .checked_sub(uptime_ms - answered)
            .filter(|left| *left > 0),
        None => thirty_minute_window(now_ms).map(|(_, end)| end - now_ms),
    }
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
        applying(AnswerTime::Answered(twenty_minutes_ago), None, || {
            assert_eq!(
                thirty_minute_window(now),
                Some((twenty_minutes_ago, now + 10 * 60 * 1000))
            );
        });
        applying(AnswerTime::Answered(now - THIRTY_MINUTES_MS), None, || {
            assert_eq!(thirty_minute_window(now), None);
        });
        applying(
            AnswerTime::RaisedNoEarlierThan(now - 31 * 60 * 1000),
            None,
            || {
                assert_eq!(thirty_minute_window(now), None);
            },
        );
        applying(AnswerTime::Answered(now + 60_000), None, || {
            assert_eq!(
                thirty_minute_window(now),
                Some((now, now + THIRTY_MINUTES_MS))
            );
        });
        applying(AnswerTime::Unknown, None, || {
            assert_eq!(thirty_minute_window(now), None);
        });
        assert_eq!(
            thirty_minute_window(now),
            Some((now, now + THIRTY_MINUTES_MS))
        );
    }

    #[test]
    fn the_elapsed_reading_of_an_answer_decides_over_its_wall_time() {
        const MINUTE: u64 = 60 * 1000;
        let (uptime, wall) = (100 * MINUTE, 1000 * MINUTE);
        let left = |answer: Option<(AnswerTime, Option<u64>)>| match answer {
            None => thirty_minutes_left(uptime, wall),
            Some((time, at)) => applying(time, at, || thirty_minutes_left(uptime, wall)),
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
        // A reading from after now, or none, can't place the answer.
        for reading in [None, Some(0), Some(uptime + 1)] {
            let answered = AnswerTime::Answered(wall - 20 * MINUTE);
            assert_eq!(left(Some((answered, reading))), Some(10 * MINUTE));
        }
    }
}
