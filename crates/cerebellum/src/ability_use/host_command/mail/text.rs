//! Put the text into an outgoing message as a temporary signature.
//!
//! macOS 27 sends a text that a program sets as the message's content as a
//! quote. A text that was set as the message's signature arrives as normal text,
//! and it stays in the message when the signature is deleted. For that moment the
//! signature is in the person's own list, so nothing here may touch another one.

use std::{
    sync::{Mutex, MutexGuard, TryLockError},
    time::Duration,
};

use tokio::time::Instant;

use super::{Adapter, MailError, Refusal, Work};

/// Event time from the clean-up of old signatures to the deletion of this one.
pub(super) const TEXT_TIMEOUT: Duration = Duration::from_secs(4);
/// The person can see this name for a moment, or until the next command when a
/// crash leaves the signature behind.
pub(super) const PREFIX: &str = "Alfonso temporary text ";
const BETWEEN_TRIES: Duration = Duration::from_millis(20);

/// Whether an earlier call made this signature. Only the whole name that
/// [`temporary_name`] writes counts, because every other one is the person's.
fn is_leftover(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(at, byte)| match at {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
    })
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
fn hold<'a>(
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

impl<A: Adapter> Work<A> {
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
        let made = self.budget.event_in(&mut left, A::EVENT_TIMEOUT, |time| {
            self.adapter.make_signature(time, &name, text)
        });
        if made.is_err_and(|error| !error.may_have_issued()) {
            return made.map_err(MailError::refusal);
        }
        let set = made
            .map_err(MailError::refusal)
            .and_then(|()| self.use_signature(&name, &mut left, check_before_write));
        // On every way out, also after a withdrawal: the text must not stay in
        // the person's list. If this fails, the next call deletes it.
        let _ = self.budget.event_in(&mut left, Duration::ZERO, |time| {
            self.adapter.delete_signature(time, &name)
        });
        set
    }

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
        // Each event leaves the time of one for the deletion.
        let reserve = A::EVENT_TIMEOUT;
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
        if has != name {
            return Err(Refusal::mismatch("content"));
        }
        Ok(())
    }
}
