use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::{AppleMail, Bound, Decision, Failure, Loopback, RawMail, Result, Session, INBOX_LEAST};
use crate::mail_address::{
    apple::QuestionMode,
    source::checks::{Piece, Question},
    LAST_MAIL_MS,
};

impl<R: RawMail> AppleMail<R> {
    pub(in crate::mail_address) fn check_piece(
        &mut self,
        query: Question,
        deadline: Instant,
    ) -> Result<Piece> {
        let mode = QuestionMode::Source(Arc::clone(&query.open));
        self.assigned_question_in_mode(deadline, mode, Result::is_ok, |session| {
            session.piece(query)
        })
    }
}

impl<R: RawMail> Session<'_, R> {
    fn piece(&self, query: Question) -> Result<Piece> {
        let started = self.scan_now();
        let inventory = self.inventory(Loopback::Refuse)?;
        let binding = inventory
            .checked_address(&query.machine, &query.address_id, &query.address)
            .map_err(Failure::Selection)?;
        let bound = Bound {
            session: self,
            binding: &binding,
            loopback: Loopback::Refuse,
        };
        let inventory_time = self.scan_now().saturating_duration_since(started);
        // Only the final piece's listing defines the check's moment. A later
        // dated receipt must stay unknown until a listing can include it.
        let Some(moment) = query.moment() else {
            return Ok(Piece::ClockWrong);
        };
        let listing = bound.listing()?;
        let edge = query.edge(moment);
        let mut ordered = Vec::new();
        let mut dated = true;
        for (&number, &second) in &listing.dates {
            match second {
                None => dated = false,
                Some(second) if !(0..=(LAST_MAIL_MS / 1_000) as i64).contains(&second) => {
                    return Ok(Piece::ClockWrong);
                }
                Some(second) if (edge < second as u64) && (second as u64 <= moment / 1_000) => {
                    ordered.push((number, second as u64));
                }
                Some(_) => {}
            }
        }
        ordered.sort_unstable_by_key(|&(number, second)| (second, number));
        if ordered.iter().all(|key| query.known.contains_key(key)) {
            return Ok(query.complete(binding.account_id(), moment, edge, ordered, dated));
        }

        // Mail reads headers from an Inbox identified by its position, which
        // can change. Reserve time to verify the account and listing again.
        let reserve = inventory_time + listing.before_last_event + INBOX_LEAST;
        let until = self
            .asking
            .deadline
            .checked_sub(reserve)
            .ok_or(Failure::Deadline)?;
        let address = binding.address().to_owned();
        let decide = move |facts: &_, second| {
            if query.rules.admits(&address, facts, second) {
                Decision::Match
            } else {
                Decision::NoMatch
            }
        };
        let mut estimate = Duration::from_millis(100);
        let mut learned = Vec::new();
        for key @ (number, second) in ordered
            .into_iter()
            .filter(|key| !query.known.contains_key(key))
        {
            let now = self.scan_now();
            if until.saturating_duration_since(now) < estimate {
                break;
            }
            let answer = bound.read_with(
                &listing.inbox,
                number,
                second as i64,
                &decide,
                |property| {
                    let limit = self
                        .asking
                        .time_for_a_mail()?
                        .min(until.saturating_duration_since(Instant::now()));
                    bound.fact_with_time(&listing.inbox, number, property, limit)
                },
                None,
            );
            estimate = estimate.max(self.scan_now().saturating_duration_since(now));
            match answer {
                Ok(checked) => learned.push((key, checked.map(|mail| mail.source_evidence()))),
                Err(Failure::Deadline) if !learned.is_empty() => break,
                Err(failure) => return Err(failure),
            }
        }
        if learned.is_empty() {
            return Err(Failure::Deadline);
        }
        let after = bound.full_check([], &decide)?;
        if listing.inbox != after.inbox
            || learned.iter().any(|&((number, second), _)| {
                after.dates.get(&number) != Some(&Some(second as i64))
            })
        {
            return Err(Failure::MessageChanged);
        }
        Ok(Piece::Learned {
            moment,
            edge,
            facts: learned,
        })
    }
}
