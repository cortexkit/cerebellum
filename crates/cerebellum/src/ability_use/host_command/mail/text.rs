//! Put the text into an outgoing message as a temporary signature.
//!
//! macOS 27 sends a text that a program sets as the message's content as a
//! quote. A text that was set as the message's signature arrives as normal text,
//! and it stays in the message when the signature is deleted. For that moment the
//! signature is in the person's own list, so nothing here may touch another one.
//! [`Leftovers`] remembers it until Mail no longer names it.

use std::{
    sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError},
    time::Duration,
};

use tokio::time::Instant;

use crate::mail_leftovers::{Leftovers, Remains};

use super::{Adapter, Kind, MailError, Outcome, Refusal, Work};

/// Event time from the clean-up of old signatures until Mail has said that this
/// one is gone.
pub(super) const TEXT_TIMEOUT: Duration = Duration::from_secs(5);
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

/// Wait for the other calls. Each holds the lock for a few seconds at most.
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
    pub(in super::super) fn end(&self, outcome: Outcome) -> Outcome {
        let name = self.name.get();
        let Some(remains) = self.leftovers.call_ended(name.map(String::as_str)) else {
            return outcome;
        };
        Outcome::TextMayRemain {
            outcome: Box::new(outcome),
            signature: name.filter(|_| remains == Remains::Own).cloned(),
        }
    }
}

impl<A: Adapter, K: Kind> Work<A, K> {
    pub(super) fn put_text(
        &mut self,
        check_before_write: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let lock = self.adapter.text_lock();
        let _held = hold(&lock, self.commit_cutoff(), check_before_write)?;
        check_before_write()?;
        let name = temporary_name()?;
        let mut left = TEXT_TIMEOUT;
        self.delete_leftovers(&mut left);
        check_before_write()?;
        let text = self.draft.body();
        self.temporary.making(&name);
        let made = self
            .budget
            .event_in(&mut left, Self::REMOVAL_RESERVE, |time| {
                self.adapter.make_signature(time, &name, text)
            });
        if made.is_err_and(|error| !error.may_have_issued()) {
            self.temporary.leftovers.never_made(&name);
            return made.map_err(MailError::refusal);
        }
        let set = made
            .map_err(MailError::refusal)
            .and_then(|()| self.use_signature(&name, &mut left, check_before_write));
        // On every way out, also after a withdrawal: the text must not stay in
        // the person's list. What Mail names afterwards decides, because a
        // deletion that wasn't answered in time may still have happened.
        let _ = self.budget.event_in(&mut left, A::EVENT_TIMEOUT, |time| {
            self.adapter.delete_signature(time, &name)
        });
        self.expected = None;
        let names = self.budget.event_in(&mut left, Duration::ZERO, |time| {
            self.adapter.signature_names(time)
        });
        if let Ok(names) = names {
            self.temporary.leftovers.confirm(&leftovers_in(names));
        }
        set
    }

    /// The deletion, and the question whether it worked.
    const REMOVAL_RESERVE: Duration = A::EVENT_TIMEOUT.saturating_mul(2);

    /// Delete what a crashed call left. A failure is no reason to stop, and all
    /// of it gets the time of one event, so the text always has enough.
    fn delete_leftovers(&mut self, left: &mut Duration) {
        let mut cleaning = A::EVENT_TIMEOUT;
        let names = self.budget.event_in(&mut cleaning, Duration::ZERO, |time| {
            self.adapter.signature_names(time)
        });
        for name in names.iter().flatten().filter(|name| is_leftover(name)) {
            let _ = self.budget.event_in(&mut cleaning, Duration::ZERO, |time| {
                self.adapter.delete_signature(time, name)
            });
        }
        *left = left.saturating_sub(A::EVENT_TIMEOUT - cleaning);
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
            .map_err(MailError::refusal)?;
        let text = self.draft.body();
        // Mail adds one space unless the text ends with a line break.
        if read != text && read.strip_suffix(' ') != Some(text) {
            return Err(Refusal::mismatch("content"));
        }
        let target = self.message.as_mut().expect("constructed message");
        check_before_write()?;
        self.budget
            .event_in(left, reserve, |time| {
                self.adapter.set_message_signature(time, target, name)
            })
            .map_err(MailError::refusal)?;
        check_before_write()?;
        let has = self
            .budget
            .event_in(left, reserve, |time| {
                self.adapter.message_signature(time, target)
            })
            .map_err(MailError::refusal)?;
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
            .map_err(MailError::refusal)?;
        // Mail may go on naming the deleted one.
        if has.is_some() && has.as_ref() != self.temporary.name.get() {
            return Err(Refusal::mismatch("content"));
        }
        Ok(())
    }
}
