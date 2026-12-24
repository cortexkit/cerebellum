//! Remove temporary signatures from Mail when no call does it: some time after a
//! call, at the module's start, after a withdrawal, and every two minutes for as
//! long as one may be left.

use std::time::Duration;

use tokio::time::Instant;

use crate::mail_leftovers::{Attempt, Leftovers, Makings};

use super::{
    text::{hold, leftovers_in},
    Adapter, Budget, MailError,
};

/// Event time for one try.
const TRY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a try waits for calls that are putting their text in.
const TRY_WAIT: Duration = Duration::from_secs(20);

/// Remove every temporary signature of a running Mail now. `named_none` is what held
/// when Mail named none a few seconds ago.
pub(super) fn remove_leftovers<A: Adapter>(
    adapter: &mut A,
    leftovers: &Leftovers,
    named_none: Option<Makings>,
) -> Attempt {
    let lock = adapter.text_lock();
    let Ok(_held) = hold(&lock, Instant::now() + TRY_WAIT, &|| Ok(())) else {
        return Attempt::Failed;
    };
    // A call may have removed them meanwhile.
    if !leftovers.may_exist() {
        return Attempt::Removed;
    }
    let mut budget = Budget {
        deadline: Instant::now() + TRY_TIMEOUT,
        remaining: TRY_TIMEOUT,
    };
    let tried = (|| {
        // A Mail that isn't open gets no event: the adapter first looks for its
        // process.
        let found = leftovers_in(budget.event(|time| adapter.signature_names(time))?);
        leftovers.asked(true);
        let Some(mail) = adapter.run() else {
            return Ok(Attempt::Failed);
        };
        // All events of this try go to that run of Mail. Calls make their signatures
        // under the lock, so their number holds until the end of the try as well.
        let makings = leftovers.makings(mail);
        if found.is_empty() {
            return Ok(if named_none != Some(makings) {
                Attempt::NamedNone(makings)
            } else if leftovers.confirm(&found) {
                Attempt::Removed
            } else {
                // A call that runs now still needs the note.
                Attempt::Failed
            });
        }
        for name in &found {
            let _ = budget.event(|time| adapter.delete_signature(time, name));
        }
        // What Mail names afterwards decides, not what it answered above.
        let left = leftovers_in(budget.event(|time| adapter.signature_names(time))?);
        if left.is_empty() {
            return Ok(Attempt::NamedNone(makings));
        }
        leftovers.confirm(&left);
        Ok::<_, MailError>(Attempt::Failed)
    })();
    tried.unwrap_or_else(|error| {
        if error == MailError::AutomationDenied {
            leftovers.asked(false);
        }
        Attempt::Failed
    })
}
