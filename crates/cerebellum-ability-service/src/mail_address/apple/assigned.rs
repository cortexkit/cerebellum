//! Account and Inbox checks for a single question. No answer is kept in the
//! legacy caches or used to skip a later read.

mod open;
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
mod piece;
mod scan;
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
mod tool;

use std::{
    collections::HashMap,
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

#[cfg(any(
    test,
    ability_fixtures,
    all(feature = "desk-probe", target_os = "macos")
))]
use super::super::assigned::attended;
use cerebellum_ability::mail_address::incoming;
use sha2::{Digest, Sha256};

use super::{
    super::{
        assigned::{
            accounts::{Binding, Inventory, Loopback},
            Decide, Decision, Failure, Result,
        },
        SourceError, State,
    },
    asking::{Asking, INBOX_LEAST},
    raw::{EventError, Fact, Inbox, RawMail, Value},
    AppleMail, QuestionMode, STATE_LIMIT,
};

impl<R: RawMail> AppleMail<R> {
    #[cfg(any(test, all(feature = "desk-probe", mail_source_reviewed)))]
    pub(in crate::mail_address) fn for_attended_pair(mut self, mail: R::Process) -> Self {
        self.attended_process = Some(mail);
        self.attended_pair = true;
        self
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    pub(in crate::mail_address) fn for_attended_process(mut self, mail: R::Process) -> Self {
        self.attended_process = Some(mail);
        self
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    pub(super) fn assigned_question<T>(
        &mut self,
        deadline: Instant,
        run: impl FnOnce(&Session<'_, R>) -> Result<T>,
    ) -> Result<T> {
        // A typed refusal is delivered to the caller but does not show that Mail answered.
        self.assigned_question_with_completion(deadline, Result::is_ok, run)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_question_with_completion<T>(
        &mut self,
        deadline: Instant,
        completed: impl FnOnce(&Result<T>) -> bool,
        run: impl FnOnce(&Session<'_, R>) -> Result<T>,
    ) -> Result<T> {
        self.assigned_question_in_mode(deadline, QuestionMode::Assigned, completed, run)
    }

    fn assigned_question_in_mode<T>(
        &mut self,
        deadline: Instant,
        mode: QuestionMode,
        completed: impl FnOnce(&Result<T>) -> bool,
        run: impl FnOnce(&Session<'_, R>) -> Result<T>,
    ) -> Result<T> {
        self.question(deadline, mode, completed, |source, asking| {
            Ok(source.assigned_ready(asking).and_then(|()| {
                let answer = run(&Session {
                    asking,
                    #[cfg(any(
                        any(test, ability_fixtures),
                        all(feature = "desk-probe", mail_source_reviewed)
                    ))]
                    attended_pair: source.attended_pair,
                });
                source.assigned_ready(asking)?;
                answer
            }))
        })?
    }

    fn assigned_ready(&mut self, asking: &Asking<'_, R>) -> Result<()> {
        if self
            .attended_process
            .is_some_and(|mail| mail != asking.mail)
        {
            return Err(Failure::ProcessChanged);
        }
        if asking.left().is_zero() {
            return Err(Failure::Deadline);
        }
        let state = self.assigned_permission(asking);
        #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
        if asking.open.as_ref().is_some_and(|open| !open()) {
            return Err(Failure::Deadline);
        }
        // Permission is passive but may wait. No event may go to a different
        // run of Mail from the one found before that wait.
        match asking.raw.process(asking.deadline) {
            Ok(mail) if mail == asking.mail => {}
            Ok(_) | Err(EventError::NotRunning | EventError::Restarted) => {
                return Err(Failure::ProcessChanged);
            }
            Err(error) => return Err(event_failure(error, Failure::PermissionUnknown)),
        }
        if asking.left().is_zero() {
            return Err(Failure::Deadline);
        }
        Failure::check_permission(state)
    }

    fn assigned_permission(&mut self, asking: &Asking<'_, R>) -> State {
        if self
            .assigned_permission
            .take()
            .is_some_and(|(mail, pending)| {
                if mail == asking.mail
                    && matches!(pending.try_recv(), Err(mpsc::TryRecvError::Empty))
                {
                    self.assigned_permission = Some((mail, pending));
                    true
                } else {
                    false
                }
            })
        {
            // A previous question about this process already stalled. Its
            // eventual answer is not fresh permission for this question.
            return State::Unknown;
        }
        let (send, receive) = mpsc::channel();
        let raw = Arc::clone(&self.raw);
        let mail = asking.mail;
        #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
        let open = asking.open.clone();
        if self
            .start_thread(move || {
                #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
                if open.is_some_and(|open| !open()) {
                    return;
                }
                let _ = send.send(raw.assigned_permission(mail));
            })
            .is_err()
        {
            return State::Unknown;
        }
        match receive.recv_timeout(asking.left().min(STATE_LIMIT)) {
            Ok(state) => state,
            Err(mpsc::RecvTimeoutError::Disconnected) => State::Unknown,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.assigned_permission = Some((mail, receive));
                State::Unknown
            }
        }
    }
}

pub(in crate::mail_address) struct Session<'a, R: RawMail> {
    asking: &'a Asking<'a, R>,
    #[cfg(any(
        any(test, ability_fixtures),
        all(feature = "desk-probe", mail_source_reviewed)
    ))]
    attended_pair: bool,
}

impl<'a, R: RawMail> Session<'a, R> {
    pub(in crate::mail_address) fn inventory(&self, loopback: Loopback) -> Result<Inventory> {
        let asking = self.asking;
        asking.time(INBOX_LEAST)?;
        let accounts = asking
            .raw
            .assigned_accounts(asking.mail, asking.deadline)
            .map_err(|error| self.event_error(error.error, error.charged, Failure::Inventory))?;
        #[cfg(any(
            any(test, ability_fixtures),
            all(feature = "desk-probe", mail_source_reviewed)
        ))]
        if self.attended_pair {
            if !attended::only_pair(&accounts) {
                return Err(Failure::Inventory);
            }
            return Inventory::new(accounts, Loopback::AttendedFixture)
                .ok()
                .filter(|inventory| !inventory.incomplete())
                .ok_or(Failure::Inventory);
        }
        #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
        if loopback.permits() && !attended::only_fixture(&accounts) {
            return Err(Failure::Inventory);
        }
        let inventory = Inventory::new(accounts, loopback).map_err(|_| Failure::Inventory)?;
        if loopback.permits() && inventory.incomplete() {
            return Err(Failure::Inventory);
        }
        Ok(inventory)
    }

    pub(in crate::mail_address) fn bind<'b>(
        &'b self,
        binding: &'b Binding,
        loopback: Loopback,
    ) -> Result<Bound<'b, R>> {
        let bound = Bound {
            session: self,
            binding,
            loopback,
        };
        bound.eligible()?;
        Ok(bound)
    }

    fn event_error(&self, error: EventError, limit: Duration, fallback: Failure) -> Failure {
        if error == EventError::TimedOut && !limit.is_zero() {
            self.asking.unanswered.set(Some(limit));
            self.asking.hidden_error.set(Some(SourceError::Deadline));
        }
        event_failure(error, fallback)
    }

    #[cfg(test)]
    pub(super) fn check(&self, check: &super::super::assigned::Check) -> Result<usize> {
        let bound = self.bind(&check.binding, Loopback::Refuse)?;
        let listing = bound.listing()?;
        let mut matched = Vec::new();
        for &number in listing.dates.keys() {
            if let Some(mail) = bound.read(&listing, number, check.decide.as_ref())? {
                matched.push(mail);
            }
        }
        bound.full_check(matched.iter(), check.decide.as_ref())?;
        Ok(matched.len())
    }
}

fn event_failure(error: EventError, fallback: Failure) -> Failure {
    match error {
        EventError::TimedOut => Failure::Deadline,
        EventError::Restarted | EventError::NotRunning => Failure::ProcessChanged,
        EventError::Os(-1743 | -1744) => Failure::NotPermitted(None),
        EventError::Gone | EventError::Unreadable | EventError::Os(_) => fallback,
    }
}

pub(in crate::mail_address) struct Bound<'a, R: RawMail> {
    session: &'a Session<'a, R>,
    binding: &'a Binding,
    loopback: Loopback,
}

enum Candidate {
    Match(Checked),
    Excluded,
    Retry,
    Junk,
}

pub(in crate::mail_address) struct Listing {
    inbox: Inbox,
    pub dates: HashMap<u64, Option<i64>>,
    before_last_event: Duration,
}

impl Listing {
    fn require_message(&self, mail: &Checked) -> Result<()> {
        if self.inbox != mail.inbox {
            return Err(Failure::MessageChanged);
        }
        match self.dates.get(&mail.number) {
            None => Err(Failure::MessageGone),
            Some(date) if *date != Some(mail.second) => Err(Failure::MessageChanged),
            Some(_) => Ok(()),
        }
    }
}

impl<R: RawMail> Bound<'_, R> {
    fn eligible(&self) -> Result<()> {
        self.session
            .inventory(self.loopback)?
            .recheck(self.binding)
            .map(|_| ())
            .map_err(Failure::Selection)
    }

    pub(in crate::mail_address) fn listing(&self) -> Result<Listing> {
        let started = self.session.scan_now();
        let asking = self.session.asking;
        let event = |error, limit| self.session.event_error(error, limit, Failure::Listing);
        let accounts = || {
            let limit = asking.time(INBOX_LEAST)?;
            asking
                .raw
                .assigned_inboxes(asking.mail, limit)
                .map_err(|error| event(error, limit))
        };
        let before = accounts()?;
        let mut places = (1..).zip(&before).filter_map(|(place, account)| {
            (account.as_deref() == Some(self.binding.account_id())).then_some(place)
        });
        let place = places
            .next()
            .filter(|_| places.next().is_none())
            .ok_or(Failure::Listing)?;
        let inbox = Inbox {
            account: self.binding.account_id().to_owned(),
            place,
        };
        let numbers = || {
            let limit = asking.time(INBOX_LEAST)?;
            asking
                .raw
                .assigned_numbers(asking.mail, &inbox, limit)
                .map_err(|error| event(error, limit))
        };
        let first = numbers()?;
        let limit = asking.time(INBOX_LEAST)?;
        let dates = asking
            .raw
            .assigned_dates(asking.mail, &inbox, limit)
            .map_err(|error| event(error, limit))?;
        let last = numbers()?;
        let before_last_event = self.session.scan_now().duration_since(started);
        if accounts()? != before || first != last || first.len() != dates.len() {
            return Err(Failure::Listing);
        }
        let len = first.len();
        let dates: HashMap<_, _> = first.into_iter().zip(dates).collect();
        if dates.len() != len {
            return Err(Failure::Listing);
        }
        Ok(Listing {
            inbox,
            dates,
            before_last_event,
        })
    }

    pub(in crate::mail_address) fn read(
        &self,
        listing: &Listing,
        number: u64,
        decide: &Decide,
    ) -> Result<Option<Checked>> {
        if listing.inbox.account != self.binding.account_id() {
            return Err(Failure::Listing);
        }
        let Some(second) = listing.dates.get(&number).copied().flatten() else {
            return Ok(None);
        };
        self.read_at(&listing.inbox, number, second, decide)
    }

    /// Ask about every admitted mail first: Mail can answer for a number even
    /// after the mail has left the Inbox, so membership must be checked last.
    pub(in crate::mail_address) fn full_check<'a>(
        &self,
        mails: impl IntoIterator<Item = &'a Checked> + Clone,
        decide: &Decide,
    ) -> Result<Listing> {
        for mail in mails.clone() {
            if mail.inbox.account != self.binding.account_id() {
                return Err(Failure::MessageChanged);
            }
            let now = self.read_at(&mail.inbox, mail.number, mail.second, decide)?;
            if now.as_ref() != Some(mail) {
                return Err(Failure::MessageChanged);
            }
        }
        self.eligible()?;
        let listing = self.listing()?;
        for mail in mails {
            listing.require_message(mail)?;
        }
        Ok(listing)
    }

    fn fact(&self, inbox: &Inbox, number: u64, property: Fact) -> Result<Value> {
        self.fact_with_time(
            inbox,
            number,
            property,
            self.session.asking.time_for_a_mail()?,
        )
    }

    fn fact_with_time(
        &self,
        inbox: &Inbox,
        number: u64,
        property: Fact,
        limit: Duration,
    ) -> Result<Value> {
        let asking = self.session.asking;
        if limit.is_zero() {
            return Err(Failure::Deadline);
        }
        asking
            .raw
            .fact(asking.mail, inbox, number, property, limit)
            .map_err(|error| {
                let fallback = if error == EventError::Gone {
                    Failure::MessageGone
                } else {
                    Failure::Fact
                };
                self.session.event_error(error, limit, fallback)
            })
    }

    fn read_at(
        &self,
        inbox: &Inbox,
        number: u64,
        second: i64,
        decide: &Decide,
    ) -> Result<Option<Checked>> {
        Ok(
            match self.read_with(inbox, number, second, decide, |property| {
                self.fact(inbox, number, property)
            })? {
                Candidate::Match(mail) => Some(mail),
                _ => None,
            },
        )
    }

    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    fn candidate(
        &self,
        inbox: &Inbox,
        number: u64,
        second: i64,
        decide: &Decide,
        until: Instant,
    ) -> Result<Candidate> {
        match self.read_with(inbox, number, second, decide, |property| {
            let limit = self
                .session
                .asking
                .time_for_a_mail()?
                .min(until.saturating_duration_since(Instant::now()));
            self.fact_with_time(inbox, number, property, limit)
        }) {
            Err(Failure::Fact | Failure::Deadline | Failure::MessageGone) => Ok(Candidate::Retry),
            answer => answer,
        }
    }

    fn read_with(
        &self,
        inbox: &Inbox,
        number: u64,
        second: i64,
        decide: &Decide,
        read: impl Fn(Fact) -> Result<Value>,
    ) -> Result<Candidate> {
        match read(Fact::Junk)? {
            Value::Flag(true) => return Ok(Candidate::Junk),
            Value::Flag(false) => {}
            _ => return Err(Failure::Fact),
        }
        let text = |property| match read(property)? {
            Value::Text(value) => Ok(value),
            _ => Err(Failure::Fact),
        };
        let texts = |property| match read(property)? {
            Value::Texts(list) => Ok(list),
            _ => Err(Failure::Fact),
        };
        let headers = text(Fact::Headers)?;
        if headers
            .as_deref()
            .is_none_or(|headers| headers.trim().is_empty())
        {
            // Without the header block neither recipient field can prove a match.
            return Ok(Candidate::Retry);
        }
        let sender = text(Fact::Sender)?;
        let subject = text(Fact::Subject)?;
        let to = texts(Fact::ToAddresses)?;
        let cc = texts(Fact::CcAddresses)?;
        let facts = incoming::facts(
            headers.as_deref(),
            sender.as_deref(),
            subject.as_deref(),
            &to,
            &cc,
            Some(self.binding.address()),
        );
        if facts.recipient != incoming::Fact::Value(()) {
            return Ok(if to.iter().chain(&cc).any(Option::is_none) {
                Candidate::Retry
            } else {
                Candidate::Excluded
            });
        }
        match decide(&facts, second) {
            Decision::NoMatch => {
                return Ok(
                    if facts.sender == incoming::Fact::Unavailable
                        || facts.subject == incoming::Fact::Unavailable
                    {
                        Candidate::Retry
                    } else {
                        Candidate::Excluded
                    },
                );
            }
            #[cfg(test)]
            Decision::Undecidable => return Err(Failure::Undecidable),
            Decision::Match => {}
        }
        let message_id = text(Fact::MessageId)?.filter(|id| !id.is_empty());
        let originals = evidence([&headers, &sender, &subject], [&to, &cc]);
        Ok(Candidate::Match(Checked {
            inbox: inbox.clone(),
            number,
            second,
            message_id,
            facts,
            originals,
        }))
    }
}

/// A body-only replacement with identical metadata and header inputs cannot
/// be detected by these reads. The fingerprint is evidence, not an identity.
#[derive(Clone, Eq, PartialEq)]
pub(in crate::mail_address) struct Checked {
    inbox: Inbox,
    pub number: u64,
    pub second: i64,
    pub message_id: Option<String>,
    pub facts: incoming::Facts,
    originals: [u8; 32],
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
impl Checked {
    pub(in crate::mail_address) fn source_evidence(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"cerebellum/assigned-mail/notice-evidence/v1\0");
        hash.update(self.originals);
        if let Some(id) = &self.message_id {
            hash.update([1]);
            hash.update((id.len() as u64).to_le_bytes());
            hash.update(id.as_bytes());
        } else {
            hash.update([0]);
        }
        hash.finalize().into()
    }
}

fn evidence(texts: [&Option<String>; 3], lists: [&[Option<String>]; 2]) -> [u8; 32] {
    fn field(hash: &mut Sha256, text: &Option<String>) {
        if let Some(text) = text {
            hash.update([1]);
            hash.update((text.len() as u64).to_le_bytes());
            hash.update(text.as_bytes());
        } else {
            hash.update([0]);
        }
    }
    let mut hash = Sha256::new();
    hash.update(b"cerebellum assigned mail header inputs v1\0");
    for text in texts {
        field(&mut hash, text);
    }
    for list in lists {
        hash.update((list.len() as u64).to_le_bytes());
        for entry in list {
            field(&mut hash, entry);
        }
    }
    hash.finalize().into()
}
