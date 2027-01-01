use std::time::{Duration, Instant};

#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
use super::AppleMail;
use super::{Failure, Loopback, RawMail, Result, Session, INBOX_LEAST};
use crate::mail_address::{
    assigned::scan::{Continuation, Reference, ReleasedPage, Row, Scan, ScanPage},
    page::{Direction, Position},
    PAGE_SIZE, SCAN_LIMIT,
};
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
use {
    super::{tool::Selection, Candidate},
    crate::mail_address::source::tool::NonMatch,
};

/// Initial estimate: about 2.5 seconds for the facts of 25 messages.
const FIRST_FACTS_ESTIMATE: Duration = Duration::from_millis(100);

#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
impl<R: RawMail> AppleMail<R> {
    pub(in crate::mail_address) fn scan_assigned(
        &mut self,
        scan: Scan,
        loopback: Loopback,
        deadline: Instant,
    ) -> Result<ScanPage> {
        // A continuation from a different query is refused even before preflight.
        let start = scan.start()?;
        let answer = self.assigned_question_with_completion(
            deadline,
            |result| matches!(result, Ok(ScanPage::Complete(_) | ScanPage::More(..))),
            |session| {
                session.scan(
                    &scan,
                    loopback,
                    &start,
                    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
                    None,
                )
            },
        );
        Ok(answer.unwrap_or_else(|reason| ScanPage::incomplete(reason, start, Vec::new())))
    }
}

enum End {
    Complete,
    More,
    Stopped(Failure),
}

impl<R: RawMail> Session<'_, R> {
    pub(super) fn scan_now(&self) -> Instant {
        #[cfg(any(test, ability_fixtures))]
        {
            self.asking.raw.scan_now()
        }
        #[cfg(not(any(test, ability_fixtures)))]
        {
            Instant::now()
        }
    }

    pub(super) fn scan(
        &self,
        scan: &Scan,
        loopback: Loopback,
        start: &Continuation,
        #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))] mut selection: Option<
            &mut Selection,
        >,
    ) -> Result<ScanPage> {
        let started = self.scan_now();
        let bound = self.bind(&scan.binding, loopback)?;
        let inventory_time = self.scan_now().duration_since(started);
        let listing = bound.listing()?;
        // The final event in the Inbox listing must start with INBOX_LEAST remaining.
        let release_time = inventory_time + listing.before_last_event + INBOX_LEAST;
        let query = start.query();
        let mut candidates: Vec<_> = listing
            .dates
            .iter()
            .filter_map(|(&number, &second)| {
                let position = Position::for_number(scan.binding.account_id(), number, second?);
                #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
                if selection.as_ref().is_some_and(|selection| {
                    !selection.includes(scan.binding.account_id(), number, position.received_second)
                }) {
                    return None;
                }
                query.includes(position).then_some((position, number))
            })
            .collect();
        candidates.sort_unstable_by_key(|&(position, _)| position);
        if query.direction == Direction::NewestFirst {
            candidates.reverse();
        }

        let decide = scan.decide.as_ref();
        let mut reads_time = FIRST_FACTS_ESTIMATE;
        let mut examined = Vec::new();
        #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
        let mut excluded = Vec::new();
        let mut pending = Vec::new();
        let mut resume = start.clone();
        let mut candidates = candidates.into_iter().enumerate();
        let end = loop {
            let Some((index, (position, number))) = candidates.next() else {
                break End::Complete;
            };
            if index == SCAN_LIMIT {
                break End::Stopped(Failure::ScanLimit);
            }
            // A candidate can cost one facts read now and a second one at release,
            // even when the page is full and the candidate would only prove `more`.
            let reads = pending.len() as u32 + 2;
            let left = self
                .asking
                .deadline
                .saturating_duration_since(self.scan_now());
            if left < release_time + reads_time * reads {
                break End::Stopped(Failure::Deadline);
            }
            examined.push((number, position.received_second));
            let started = self.scan_now();
            #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
            let read = if selection.is_some() {
                let until =
                    self.asking.deadline - (release_time + reads_time * pending.len() as u32);
                match bound.candidate(
                    &listing.inbox,
                    number,
                    position.received_second,
                    decide,
                    until,
                ) {
                    Ok(Candidate::Match(mail)) => Ok(Some(mail)),
                    Ok(other) => {
                        let fact = match other {
                            Candidate::Excluded => NonMatch::Excluded,
                            Candidate::Retry => NonMatch::Retry,
                            Candidate::Junk => NonMatch::Junk,
                            Candidate::Match(_) => unreachable!(),
                        };
                        excluded.push((number, position.received_second, fact));
                        Ok(None)
                    }
                    Err(reason) => Err(reason),
                }
            } else {
                bound.read(&listing, number, decide)
            };
            #[cfg(not(any(any(test, ability_fixtures), mail_source_reviewed)))]
            let read = bound.read(&listing, number, decide);
            reads_time = reads_time.max(self.scan_now().duration_since(started));
            match read {
                Ok(Some(checked)) => {
                    pending.push(checked);
                    if pending.len() > PAGE_SIZE {
                        break End::More;
                    }
                }
                Ok(None) => {}
                Err(reason @ (Failure::NotPermitted(_) | Failure::ProcessChanged)) => {
                    return Err(reason);
                }
                Err(reason) => break End::Stopped(reason),
            }
            resume.advance(position);
        };

        if let (End::Stopped(reason), true) = (&end, examined.is_empty()) {
            // There is nothing to release, and not enough time for a candidate and its check.
            return Ok(ScanPage::incomplete(*reason, resume, Vec::new()));
        }
        let released = bound.full_check(&pending, decide)?;
        // A newly arrived mail does not change the first listing's range. A mail
        // with no match may leave, but a changed second could move it across the cursor.
        if examined.iter().any(|(number, second)| {
            released
                .dates
                .get(number)
                .is_some_and(|date| *date != Some(*second))
        }) {
            return Err(Failure::MessageChanged);
        }
        #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
        if let Some(selection) = selection
            .as_mut()
            .filter(|_| released.inbox == listing.inbox)
        {
            selection.learn(
                scan.binding.account_id(),
                excluded.into_iter().filter(|(number, second, _)| {
                    released.dates.get(number) == Some(&Some(*second))
                }),
            );
        }
        let rows = pending
            .into_iter()
            .take(PAGE_SIZE)
            .map(|checked| Row {
                reference: Reference {
                    binding: scan.binding.clone(),
                    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
                    revision: scan.revision.clone(),
                    checked,
                },
            })
            .collect();
        let page = ReleasedPage {
            rows,
            #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
            inbox_count: listing.dates.len(),
        };
        Ok(match end {
            End::Complete => ScanPage::Complete(page),
            End::More => ScanPage::More(page, resume),
            End::Stopped(reason) => ScanPage::incomplete(reason, resume, page.rows),
        })
    }
}
