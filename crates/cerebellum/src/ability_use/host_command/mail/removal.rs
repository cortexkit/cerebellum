//! Remove temporary signatures from Mail when no call does it: some time after a
//! call, at the module's start and after a withdrawal.

use std::time::Duration;

use tokio::time::Instant;

use crate::mail_leftovers::{Attempt, Leftovers};

use super::{
    text::{hold, leftovers_in},
    Adapter, Budget, MailError,
};

/// Event time for one try.
const TRY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a try waits for calls that are putting their text in.
const TRY_WAIT: Duration = Duration::from_secs(20);

/// Remove every temporary signature of a running Mail now.
pub(super) fn remove_leftovers<A: Adapter>(adapter: &mut A, leftovers: &Leftovers) -> Attempt {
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
    let removed = (|| {
        let mut left = leftovers_in(budget.event(|time| adapter.signature_names(time))?);
        if !left.is_empty() {
            for name in &left {
                let deleted = budget.event(|time| adapter.delete_signature(time, name));
                if deleted == Err(MailError::AutomationDenied) {
                    return Err(MailError::AutomationDenied);
                }
            }
            // What Mail names afterwards decides, not what it answered above.
            left = leftovers_in(budget.event(|time| adapter.signature_names(time))?);
        }
        Ok(leftovers.confirm(&left))
    })();
    match removed {
        Ok(true) => Attempt::Removed,
        Err(MailError::AutomationDenied) => Attempt::Refused,
        Ok(false) | Err(_) => Attempt::Failed,
    }
}
