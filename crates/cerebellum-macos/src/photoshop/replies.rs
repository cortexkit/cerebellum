//! What Photoshop's replies and error numbers mean.

use super::{Ended, PhotoshopError, Reason};
use crate::apple_events::native::{reply_status, Desc, ReplyError, SendError, DIRECT};

/// The table of error numbers, from a reply or from sending. No answer of
/// Photoshop has been recorded yet, so every row is an assumption from the
/// general meaning that macOS's headers give the number. A person has to run
/// each case with the real Photoshop before anyone can rely on this table.
fn reason(number: i32) -> Reason {
    match number {
        // Assumption: errAENoSuchObject, no document has this number or none is open.
        -1728 => Reason::DocumentNotOpen,
        // Assumption: errAENoUserInteraction, an answer from the person is
        // needed, but the request doesn't let Photoshop ask for one.
        -1713 => Reason::Busy,
        // Assumption: errAEEventNotPermitted and
        // errAEEventWouldRequireUserConsent, macOS stopped the request.
        -1743 | -1744 => Reason::AutomationRefused,
        n => Reason::Failed(Some(n)),
    }
}

/// Without a reply. A timeout is only the send's own. The same number inside a
/// reply is an answer.
pub(super) fn send_error(error: SendError) -> PhotoshopError {
    match error {
        SendError::Closed => PhotoshopError::not_sent(Reason::EventsClosed),
        SendError::TimedOut => PhotoshopError {
            reason: Reason::Expired,
            ended: Ended::TimedOut,
        },
        SendError::Status(n) => PhotoshopError {
            reason: reason(n),
            ended: Ended::SendFailed,
        },
    }
}

pub(super) fn answer<T>(
    reply: &Desc,
    decode: impl FnOnce(&Desc) -> Option<T>,
) -> Result<T, PhotoshopError> {
    let replied = |reason| PhotoshopError {
        reason,
        ended: Ended::Replied,
    };
    reply_status(reply).map_err(|error| {
        replied(match error {
            ReplyError::Status(n) => reason(n),
            ReplyError::Malformed => Reason::Failed(None),
        })
    })?;
    decode(reply).ok_or(replied(Reason::Failed(None)))
}

/// Assumption: Photoshop answers a read of its documents with "no such object"
/// if none is open. That is a result, not a failure.
pub(super) fn unless_none_open<T>(
    result: Result<T, PhotoshopError>,
    none: T,
) -> Result<T, PhotoshopError> {
    match result {
        Err(PhotoshopError {
            reason: Reason::DocumentNotOpen,
            ..
        }) => Ok(none),
        result => result,
    }
}

/// Assumption: the numbers of all documents arrive as one list of integers.
pub(super) fn numbers(reply: &Desc) -> Option<Vec<i32>> {
    let list = reply.get(DIRECT).ok()?;
    let numbers = list.items()?.map(|item| document_number(&item?)).collect();
    numbers
}

pub(super) fn number(reply: &Desc) -> Option<i32> {
    document_number(&reply.get(DIRECT).ok()?)
}

fn document_number(value: &Desc) -> Option<i32> {
    value.as_i32().filter(|number| *number > 0)
}

pub(super) fn text(reply: &Desc) -> Option<String> {
    reply.get(DIRECT).ok()?.as_text()
}
