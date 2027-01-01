//! How long a store is left alone after it didn't answer in time.

use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const FIRST: Duration = Duration::from_secs(60);
const LONGEST: Duration = Duration::from_secs(15 * 60);

/// An app can go on working on an event whose sender has stopped waiting, and
/// meanwhile answers the person slowly or not at all. So after such an event
/// nobody asks for a while, regardless of which agent made the request.
pub(crate) struct Pause {
    until: Option<Instant>,
    next: Duration,
    count: Arc<AtomicU64>,
}

impl Pause {
    /// `count` is raised by one for each pause.
    pub(crate) fn new(count: Arc<AtomicU64>) -> Self {
        Self {
            until: None,
            next: FIRST,
            count,
        }
    }

    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    pub(super) fn counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.count)
    }

    pub(crate) fn holds(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// Each pause is longer than the one before.
    pub(crate) fn begin(&mut self, now: Instant) {
        self.until = Some(now + self.next);
        self.next = (self.next * 2).min(LONGEST);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    /// A whole question went through. A single answered event isn't enough: an
    /// inbox too large for Mail would else be asked for again every minute,
    /// because Mail always answers the small events in front of it.
    pub(crate) fn answered(&mut self) {
        self.until = None;
        self.next = FIRST;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_double_up_to_fifteen_minutes_until_a_question_is_answered() {
        let count = Arc::new(AtomicU64::new(0));
        let mut pause = Pause::new(Arc::clone(&count));
        let mut now = Instant::now();
        assert!(!pause.holds(now));
        for minutes in [1, 2, 4, 8, 15, 15] {
            pause.begin(now);
            let length = Duration::from_secs(minutes * 60);
            assert!(pause.holds(now + length - Duration::from_millis(1)));
            now += length;
            assert!(!pause.holds(now), "{minutes}");
        }
        pause.answered();
        pause.begin(now);
        assert!(!pause.holds(now + FIRST));
        assert_eq!(count.load(Ordering::Relaxed), 7);
    }
}
