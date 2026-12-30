//! Put the text into an outgoing message as a temporary signature.
//!
//! macOS 27 sends a text that a program sets as the message's content as a
//! quote. A text that was set as the message's signature arrives as normal text,
//! and it stays in the message when the signature is deleted. For that moment the
//! signature is in the person's own list, so nothing here may touch another one,
//! and Mail may give it to any message that is made meanwhile.
//! [`Leftovers`] remembers it until Mail no longer names it.

use std::{
    sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError},
    time::Duration,
};

use tokio::time::Instant;

use crate::mail_leftovers::{Expected, Leftovers, Remains};

use super::{Adapter, Kind, MailError, Outcome, Refusal, Work, NOT_CLEANED_UP};

/// Event time for deleting old temporary signatures and asking whether they are
/// gone, before the message is made.
pub(super) const CLEAN_UP_TIMEOUT: Duration = Duration::from_secs(2);
/// Kept for asking whether the deletions worked, however many there were.
const ASK_AGAIN_RESERVE: Duration = Duration::from_millis(500);
/// Event time for the text, until Mail has said that its signature is gone.
pub(super) const TEXT_TIMEOUT: Duration = Duration::from_millis(4_500);
/// The person can see this name for a moment, or until it is removed when that
/// failed at first.
pub(super) const PREFIX: &str = "Alfonso temporary text ";
const BETWEEN_TRIES: Duration = Duration::from_millis(20);

/// Whether an earlier call made this signature. Only the whole name that
/// [`temporary_name`] writes counts, because every other one is the person's.
pub(super) fn is_leftover(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(at, byte)| match at {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
    })
}

pub(super) fn leftovers_in(mut names: Vec<String>) -> Vec<String> {
    names.retain(|name| is_leftover(name));
    names
}

/// Nothing was made in Mail yet.
fn not_cleaned_up() -> Refusal {
    Refusal {
        told: Some(NOT_CLEANED_UP),
        ..Refusal::new("mail_failed")
    }
}

fn temporary_name() -> Result<String, Refusal> {
    let mut id = [0_u8; 16];
    getrandom::getrandom(&mut id).map_err(|_| Refusal::new("internal_error"))?;
    // The two fields that mark a random UUID.
    id[6] = id[6] & 0x0f | 0x40;
    id[8] = id[8] & 0x3f | 0x80;
    let digits: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{PREFIX}{}-{}-{}-{}-{}",
        &digits[..8],
        &digits[8..12],
        &digits[12..16],
        &digits[16..20],
        &digits[20..]
    ))
}

/// Wait for the other calls and tries. A call holds the lock for the time of its
/// events from the clean-up to the end of the text, about 17 seconds at most. A
/// call that saves a rule first reads Mail's accounts and waits for the lock of
/// the rules in that time, too.
pub(super) fn hold<'a>(
    lock: &'a Mutex<()>,
    cutoff: Instant,
    check: &impl Fn() -> Result<(), Refusal>,
) -> Result<MutexGuard<'a, ()>, Refusal> {
    loop {
        match lock.try_lock() {
            Ok(held) => return Ok(held),
            // The lock guards no value, and a signature that the panicked call
            // left behind is removed like any other.
            Err(TryLockError::Poisoned(held)) => return Ok(held.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        check()?;
        if Instant::now() >= cutoff {
            return Err(Refusal::new("expired"));
        }
        std::thread::sleep(BETWEEN_TRIES);
    }
}

/// Refreshes between writes and a rule's fresh check share the same wait time.
/// The rule task runs only while the text worker is waiting for its answer.
#[derive(Default)]
pub(super) struct TextWait(Mutex<Duration>);

impl TextWait {
    pub(super) async fn prepare(
        &self,
        context: &super::Context,
        cutoff: Instant,
        fresh: bool,
    ) -> Result<(), Refusal> {
        let began = Instant::now();
        let remaining = super::send::ASKED_BEFORE_QUIT.saturating_sub(*self.0.lock().unwrap());
        let end = cutoff.min(began + remaining);
        let answer = context.prepare_mail(end, fresh, false).await;
        *self.0.lock().unwrap() += began.elapsed();
        answer
    }

    pub(super) fn check(&self, context: &super::Context, cutoff: Instant) -> Result<(), Refusal> {
        loop {
            let result = context.check_local_before(cutoff);
            if !result.as_ref().is_err_and(|why| why.retryable) || Instant::now() >= cutoff {
                return result;
            }
            tokio::runtime::Handle::current().block_on(self.prepare(context, cutoff, false))?;
        }
    }
}

/// The temporary signature of one call.
pub(in super::super) struct Temporary {
    pub(super) leftovers: Arc<Leftovers>,
    /// Set once Mail may have been asked to make it.
    name: OnceLock<String>,
}

impl Temporary {
    pub(in super::super) fn new(leftovers: Arc<Leftovers>) -> Self {
        Self {
            leftovers,
            name: OnceLock::new(),
        }
    }

    fn making(&self, name: &str) {
        let _ = self.name.set(name.to_owned());
        self.leftovers.making(name);
    }

    /// Say in the reply when the text of this call or of an earlier one may
    /// still be in the person's list, and see to it that it doesn't stay there.
    pub(in super::super) fn end(&self, outcome: Outcome, reached_mail: bool) -> Outcome {
        let name = self.name.get();
        let Some(remains) = self.leftovers.call_ended(name.map(String::as_str)) else {
            return outcome;
        };
        // A withdrawal while waiting for the text lock did not look at the
        // other call's signature. It still leaves cleanup to that call.
        if !reached_mail && name.is_none() && outcome.code() == "withdrawn" {
            return outcome;
        }
        Outcome::TextMayRemain {
            outcome: Box::new(outcome),
            signature: name.filter(|_| remains == Remains::Own).cloned(),
        }
    }
}

impl<A: Adapter, K: Kind> Work<A, K> {
    pub(super) fn put_text(
        &mut self,
        expected: Expected,
        check_before_write: &impl Fn() -> Result<(), Refusal>,
        while_temporary: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        check_before_write()?;
        let name = temporary_name()?;
        let mut left = TEXT_TIMEOUT;
        let text = self.draft.body();
        self.temporary.making(&name);
        let made = self
            .budget
            .event_in(&mut left, Self::REMOVAL_RESERVE, |time| {
                self.adapter.make_signature(time, &name, text)
            });
        if made.is_err_and(|error| !error.may_have_issued()) {
            self.temporary.leftovers.never_made(&name);
            return made.map_err(|error| self.adapter.refusal(self.budget.deadline, error));
        }
        if made.is_err() {
            self.temporary.leftovers.may_come_late(&name);
        }
        let set = made
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))
            .and_then(|()| self.use_signature(&name, &mut left, while_temporary));
        // On every way out, also after a withdrawal: the text must not stay in
        // the person's list. What Mail names afterwards decides, because a
        // deletion that wasn't answered in time may still have happened.
        let _ = self.budget.event_in(&mut left, A::EVENT_TIMEOUT, |time| {
            self.adapter.delete_signature(time, &name)
        });
        drop(expected);
        let names = self.budget.event_in(&mut left, Duration::ZERO, |time| {
            self.adapter.signature_names(time)
        });
        if let Ok(names) = names {
            let left = leftovers_in(names);
            self.temporary.leftovers.named_in_call(&left);
        }
        set.and_then(|()| while_temporary())
    }

    /// The deletion, and the question whether it worked.
    const REMOVAL_RESERVE: Duration = A::EVENT_TIMEOUT.saturating_mul(2);

    /// Delete what a crashed call left. Unless Mail then names no temporary
    /// signature, nothing may be made: Mail could give the message one of them.
    pub(super) fn delete_leftovers(
        &mut self,
        check_before_make: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let mut left = CLEAN_UP_TIMEOUT;
        let found = self.old_signatures(&mut left)?;
        if found.is_empty() {
            return Ok(());
        }
        for name in &found {
            check_before_make()?;
            // What Mail names afterwards decides.
            let _ = self.budget.event_in(&mut left, ASK_AGAIN_RESERVE, |time| {
                self.adapter.delete_signature(time, name)
            });
        }
        check_before_make()?;
        if self.old_signatures(&mut left)?.is_empty() {
            Ok(())
        } else {
            Err(not_cleaned_up())
        }
    }

    /// A leftover that Mail names here is also in the reply, if the call ends
    /// before Mail has named none.
    fn old_signatures(&mut self, left: &mut Duration) -> Result<Vec<String>, Refusal> {
        let names = self.budget.event_in(left, Duration::ZERO, |time| {
            self.adapter.signature_names(time)
        });
        let names = names.map(leftovers_in).map_err(|error| match error {
            MailError::NotRunning | MailError::IdentityChanged | MailError::AutomationDenied => {
                error.refusal()
            }
            _ => self
                .adapter
                .restart_needed(self.budget.deadline, error)
                .unwrap_or_else(not_cleaned_up),
        })?;
        self.temporary.leftovers.named_in_call(&names);
        Ok(names)
    }

    /// Nothing can read the text out of the finished message, so what the
    /// signature holds and which one the message has are the only proof.
    fn use_signature(
        &mut self,
        name: &str,
        left: &mut Duration,
        check_before_write: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        // Each event leaves the time for removing the signature.
        let reserve = Self::REMOVAL_RESERVE;
        check_before_write()?;
        let read = self
            .budget
            .event_in(left, reserve, |time| {
                self.adapter.signature_text(time, name)
            })
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?;
        let text = self.draft.body();
        // Mail adds one space unless the text ends with a line break.
        if read != text && read.strip_suffix(' ') != Some(text) {
            return Err(Refusal::mismatch("content"));
        }
        let target = self.message.as_mut().expect("constructed message");
        check_before_write()?;
        // The person's own signature may be there, because the temporary one
        // replaces it. The text of another email may not, whoever put it into
        // the list since the clean-up: nobody has measured that it goes, too.
        let before = self
            .budget
            .event_in(left, reserve, |time| {
                self.adapter.message_signature(time, target)
            })
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?;
        if before.is_some_and(|before| before.starts_with(PREFIX) && before != name) {
            return Err(Refusal::mismatch("content"));
        }
        check_before_write()?;
        self.budget
            .event_in(left, reserve, |time| {
                self.adapter.set_message_signature(time, target, name)
            })
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?;
        check_before_write()?;
        let has = self
            .budget
            .event_in(left, reserve, |time| {
                self.adapter.message_signature(time, target)
            })
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?;
        if has.as_deref() != Some(name) {
            return Err(Refusal::mismatch("content"));
        }
        Ok(())
    }

    /// Mail could answer the deletion by giving the message the person's own
    /// default signature. Another text than the approved one would go out then.
    pub(super) fn check_signature(&mut self) -> Result<(), Refusal> {
        let target = self.message.as_mut().expect("constructed message");
        let has = self
            .budget
            .event(|time| self.adapter.message_signature(time, target))
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?;
        // Mail may go on naming the deleted one.
        if has.is_some() && has.as_ref() != self.temporary.name.get() {
            return Err(Refusal::mismatch("content"));
        }
        Ok(())
    }
}
