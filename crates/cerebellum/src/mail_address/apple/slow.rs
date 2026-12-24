//! Which mails Mail doesn't answer for in time, although it answers otherwise.
//!
//! Without this, one such mail would stop every question at the same place: each
//! check for new mail begins behind the last mail that it could read.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

/// An account and Mail's number of the mail.
pub(super) type Mail = (String, u64);

/// An event had to have this much time. Mail needs about 16 milliseconds for one
/// about a single mail, and the longest one measured took 0.27 seconds.
const LEAST: Duration = Duration::from_secs(1);
/// One busy stretch of Mail counts only once, also when several Fonsos ask for the
/// same mail during it. The pause after a silence is at least as long.
const APART: Duration = Duration::from_secs(60);
const PASSED_OVER: Duration = Duration::from_secs(24 * 60 * 60);
/// More are only possible if hundreds of mails are slow within one day.
const MOST: usize = 300;

/// In memory only. A restart of Mail keeps it: Mail uses the same numbers again,
/// and a mail that makes Mail hang would do so again.
#[derive(Default)]
pub(super) struct SlowMails(HashMap<Mail, Silence>);

struct Silence {
    last: Instant,
    /// From the second one on, the mail counts as unreadable. Once isn't enough,
    /// because Mail may have been busy with something else.
    repeated: bool,
}

impl SlowMails {
    /// An event about this mail got no answer within `limit`. Every question first
    /// gets the lists of the inboxes from Mail, so before a second silence Mail has
    /// answered again.
    pub(super) fn unanswered(&mut self, mail: Mail, limit: Duration, now: Instant) {
        if limit < LEAST {
            return;
        }
        self.forget_old(now);
        if let Some(silence) = self.0.get_mut(&mail) {
            if now.duration_since(silence.last) >= APART {
                silence.last = now;
                silence.repeated = true;
            }
            return;
        }
        if self.0.len() >= MOST {
            let oldest = self.0.iter().min_by_key(|(_, silence)| silence.last);
            if let Some(oldest) = oldest.map(|(mail, _)| mail.clone()) {
                self.0.remove(&oldest);
            }
        }
        let first = Silence {
            last: now,
            repeated: false,
        };
        self.0.insert(mail, first);
    }

    /// The mails that Mail isn't asked about now.
    pub(super) fn passed_over(&mut self, now: Instant) -> HashSet<Mail> {
        self.forget_old(now);
        let repeated = self.0.iter().filter(|(_, silence)| silence.repeated);
        repeated.map(|(mail, _)| mail.clone()).collect()
    }

    fn forget_old(&mut self, now: Instant) {
        self.0
            .retain(|_, silence| now.duration_since(silence.last) < PASSED_OVER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(number: u64) -> Mail {
        ("a".into(), number)
    }

    #[test]
    fn only_a_second_silence_later_on_passes_a_mail_over_and_only_for_a_day() {
        let mut slow = SlowMails::default();
        let start = Instant::now();
        slow.unanswered(mail(1), LEAST, start);
        slow.unanswered(mail(2), LEAST, start);
        // The same busy stretch, and an event that was short of time.
        let soon = start + APART - Duration::from_millis(1);
        slow.unanswered(mail(1), LEAST, soon);
        let short = LEAST - Duration::from_millis(1);
        slow.unanswered(mail(1), short, start + APART);
        assert!(slow.passed_over(start + APART).is_empty());

        let second = start + APART;
        slow.unanswered(mail(1), LEAST, second);
        let end = second + PASSED_OVER;
        let before = end - Duration::from_millis(1);
        assert_eq!(slow.passed_over(second), HashSet::from([mail(1)]));
        assert_eq!(slow.passed_over(before), HashSet::from([mail(1)]));
        assert!(slow.passed_over(end).is_empty());
        // Then it takes two again.
        slow.unanswered(mail(1), LEAST, end);
        assert!(slow.passed_over(end).is_empty());
    }

    #[test]
    fn it_never_keeps_more_than_its_limit_and_drops_the_oldest() {
        let mut slow = SlowMails::default();
        let mut now = Instant::now();
        for number in 0..=MOST as u64 {
            slow.unanswered(mail(number), LEAST, now);
            now += Duration::from_millis(1);
        }
        assert_eq!(slow.0.len(), MOST);
        now += APART;
        slow.unanswered(mail(0), LEAST, now);
        slow.unanswered(mail(2), LEAST, now);
        assert_eq!(slow.passed_over(now), HashSet::from([mail(2)]));
        assert_eq!(slow.0.len(), MOST);
    }
}
