//! How long Mail is left alone after it didn't answer in time.

use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use super::slow;

const FIRST: Duration = Duration::from_secs(60);
const LONGEST: Duration = Duration::from_secs(15 * 60);

/// Mail goes on working on an event whose sender has stopped waiting, and
/// meanwhile answers the person slowly or not at all. So after such an event
/// nobody asks for a while, whichever Fonso the call is for.
pub(super) struct Pause {
    until: Option<Instant>,
    next: Duration,
    /// The mail that the last silence was about, if it was about one.
    about: Option<slow::Mail>,
    count: Arc<AtomicU64>,
}

impl Pause {
    /// `count` is raised by one for each pause.
    pub(super) fn new(count: Arc<AtomicU64>) -> Self {
        Self {
            until: None,
            next: FIRST,
            about: None,
            count,
        }
    }

    pub(super) fn holds(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// Each pause is longer than the one before. But a silence about another mail
    /// than the last one says that Mail is over with that one, so the pauses begin
    /// anew. Otherwise a few slow mails in a row would keep everybody from reading
    /// for hours.
    pub(super) fn begin(&mut self, now: Instant, about: Option<slow::Mail>) {
        if about.is_some() && self.about.is_some() && about != self.about {
            self.next = FIRST;
        }
        self.about = about;
        self.until = Some(now + self.next);
        self.next = (self.next * 2).min(LONGEST);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    /// A whole question went through. A single answered event isn't enough: an
    /// inbox too large for Mail would else be asked for again every minute,
    /// because Mail always answers the small events in front of it.
    pub(super) fn answered(&mut self) {
        self.until = None;
        self.next = FIRST;
        self.about = None;
    }

    #[cfg(test)]
    pub(super) fn end_now(&mut self) {
        self.until = None;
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
            pause.begin(now, None);
            let length = Duration::from_secs(minutes * 60);
            assert!(pause.holds(now + length - Duration::from_millis(1)));
            now += length;
            assert!(!pause.holds(now), "{minutes}");
        }
        pause.answered();
        pause.begin(now, None);
        assert!(!pause.holds(now + FIRST));
        assert_eq!(count.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn a_silence_about_another_mail_does_not_lengthen_the_pause() {
        let mut pause = Pause::new(Arc::default());
        let now = Instant::now();
        let mail = |number| Some(("a".to_owned(), number));
        for (about, minutes) in [
            (mail(1), 1),
            (mail(1), 2),
            (mail(2), 1),
            (mail(2), 2),
            // Not about a mail: this can be an inbox too large for Mail.
            (None, 4),
            (None, 8),
            (mail(2), 15),
            (mail(1), 1),
        ] {
            pause.begin(now, about.clone());
            let end = now + Duration::from_secs(minutes * 60);
            assert!(pause.holds(end - Duration::from_millis(1)), "{about:?}");
            assert!(!pause.holds(end), "{about:?}");
        }
    }
}
