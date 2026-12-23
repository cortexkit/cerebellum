//! Asks Mail the reader's questions about one mail each, many thousand times,
//! and says what happened around every slow answer. The question behind it:
//! does Mail stop answering everything for a moment, or does it leave only one
//! question open while it answers the others?

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};

use cerebellum_macos::apple_mail::ReceivedField;

use super::run::{failed, Outcome, Probe};

/// The reader gives up much earlier. Here the true length matters.
const LIMIT: Duration = Duration::from_secs(20);
const SLOW: Duration = Duration::from_millis(500);
const FIELDS: [ReceivedField; 10] = [
    ReceivedField::Junk,
    ReceivedField::MessageId,
    ReceivedField::ToAddresses,
    ReceivedField::CcAddresses,
    ReceivedField::ToNames,
    ReceivedField::CcNames,
    ReceivedField::Sender,
    ReceivedField::Subject,
    ReceivedField::Read,
    ReceivedField::AttachmentNames,
];

struct Asked {
    index: usize,
    from: Duration,
    to: Duration,
    error: Option<String>,
}

impl Probe {
    /// `count` questions, `at_once` at a time, about the newest 200 mails.
    pub fn soak(&mut self, count: usize, at_once: usize) -> Outcome<()> {
        let mail = self.process;
        let mut numbers = match mail.inbox_numbers(1, LIMIT) {
            Ok(numbers) if !numbers.is_empty() => numbers,
            other => return failed(format!("the numbers of the inbox: {other:?}")),
        };
        numbers.sort_unstable();
        let numbers: Vec<_> = numbers.into_iter().rev().take(200).collect();
        let started = Instant::now();
        let next = AtomicUsize::new(0);
        let asked = Mutex::new(Vec::with_capacity(count));
        std::thread::scope(|scope| {
            for _ in 0..at_once {
                scope.spawn(|| loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count {
                        break;
                    }
                    let number = numbers[index / FIELDS.len() % numbers.len()];
                    let from = started.elapsed();
                    let answer = mail.received(1, number, FIELDS[index % FIELDS.len()], LIMIT);
                    asked.lock().unwrap().push(Asked {
                        index,
                        from,
                        to: started.elapsed(),
                        error: answer.err().map(|error| format!("{error:?}")),
                    });
                });
            }
        });
        let total = started.elapsed();
        let asked = asked.into_inner().unwrap();
        let mut lengths: Vec<_> = asked.iter().map(|one| one.to - one.from).collect();
        lengths.sort_unstable();
        let at = |part: usize| lengths[(lengths.len() - 1) * part / 1000].as_millis();
        self.line(format!(
            "{count} questions, {at_once} at a time: {:.1} s in all; ms for one: median {}, 95 of 100 {}, 99 of 100 {}, 999 of 1000 {}, longest {}",
            total.as_secs_f64(),
            at(500),
            at(950),
            at(990),
            at(999),
            at(1000),
        ))?;
        let mut slow: Vec<_> = asked
            .iter()
            .filter(|one| one.error.is_some() || one.to - one.from >= SLOW)
            .collect();
        slow.sort_unstable_by_key(|one| one.from);
        for one in &slow {
            // The answers that others got while this one was open.
            let mut others: Vec<_> = asked
                .iter()
                .filter(|other| {
                    other.index != one.index && other.to > one.from && other.to < one.to
                })
                .map(|other| other.to)
                .collect();
            others.sort_unstable();
            let marks: Vec<_> = [one.from]
                .into_iter()
                .chain(others.iter().copied())
                .chain([one.to])
                .collect();
            let gap = marks.windows(2).map(|pair| pair[1] - pair[0]).max();
            self.line(format!(
                "  question {} ({:?}) at {:.1} s took {} ms{}; others answered meanwhile: {}, longest time without any answer: {} ms",
                one.index,
                FIELDS[one.index % FIELDS.len()],
                one.from.as_secs_f64(),
                (one.to - one.from).as_millis(),
                one.error.as_ref().map_or(String::new(), |error| format!(", {error}")),
                others.len(),
                gap.unwrap_or_default().as_millis(),
            ))?;
        }
        self.line(format!("  {} of {count} were slow or failed", slow.len()))
    }
}
