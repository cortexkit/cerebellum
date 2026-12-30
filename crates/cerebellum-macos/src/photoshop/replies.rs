//! What Photoshop's replies and error numbers mean.

use super::{requests::DIALOGS, Dialogs, Ended, PhotoshopError, Reason};
use crate::apple_events::native::{reply_status, Desc, ReplyError, SendError, DIRECT, ENUM};

/// The table of error numbers, from a reply or from sending. The numbers without
/// "assumption" are what Photoshop 2026 answered on 23 December 2026. The program
/// `photoshop_desk_check` of the `cerebellum` crate, which a person starts on a Mac
/// with the real Photoshop, asks for them again.
fn reason(number: i32) -> Reason {
    match number {
        // Only the document in front inside Photoshop can be exported.
        8100 => Reason::NotInFront,
        // "User cancelled the operation". It came after a person had closed a
        // window that Photoshop showed because of an error.
        8007 => Reason::WindowClosed,
        // "This functionality may not be available". A document that isn't open
        // gets this, but so does anything else that can't be done just now.
        n @ 8800 => Reason::NotAvailable(n),
        // The folder for the picture isn't there.
        n @ -120 => Reason::NoFolder(n),
        // No document is open at all.
        -1728 => Reason::DocumentNotOpen,
        // Assumption: errAENoUserInteraction, an answer from the person is
        // needed, but the request doesn't let Photoshop ask for one.
        -1713 => Reason::Busy,
        // macOS stopped the request. Assumption: errAEEventNotPermitted, the
        // person refused. Measured: -1744, macOS would have to ask first.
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

/// Photoshop answers a read of its documents with "no such object" if none is
/// open. That is a result, not a failure.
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

/// The numbers of all documents arrive as one list of integers.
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

pub(super) fn enumeration(reply: &Desc) -> Option<[u8; 4]> {
    Some(reply.get(DIRECT).ok()?.as_code(ENUM)?.to_be_bytes())
}

/// A value that isn't in the table couldn't be put back later, so it is an
/// unreadable reply.
pub(super) fn dialogs(reply: &Desc) -> Option<Dialogs> {
    let answered = reply.get(DIRECT).ok()?.as_code(ENUM)?;
    let known = DIALOGS.iter().find(|(_, value)| *value == answered);
    known.map(|(dialogs, _)| *dialogs)
}

#[cfg(feature = "desk-probe")]
pub(super) use recorded::{end, record_end};
#[cfg(feature = "desk-probe")]
pub use recorded::{take_recorded_ends, RecordedEnd};

/// How each request really ended, before the table above gives it a meaning.
/// The attended check compares the two. No text of Photoshop is recorded.
#[cfg(feature = "desk-probe")]
mod recorded {
    use std::sync::{Mutex, PoisonError};

    use super::super::requests::Request;
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum RecordedEnd {
        /// Apple Events are closed in this program, so nothing was sent.
        Closed,
        /// The send's own time ran out without a reply.
        TimedOut,
        /// Sending failed with this number, without a reply.
        SendError(i32),
        /// Photoshop replied with this error number.
        ReplyError(i32),
        /// The type of the result, and for a list how many items of which
        /// types it has.
        Result(String),
    }

    static ENDS: Mutex<Vec<(&'static str, RecordedEnd)>> = Mutex::new(Vec::new());

    /// The ends of all requests since the last call, each with the name of its
    /// request, in the order they ended.
    pub fn take_recorded_ends() -> Vec<(&'static str, RecordedEnd)> {
        std::mem::take(&mut *ENDS.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(in super::super) fn record_end(request: &Request, sent: Result<&Desc, SendError>) {
        let request = match request {
            Request::DocumentNumbers => "document numbers",
            Request::CurrentDocument => "current document",
            Request::Name { .. } => "document name",
            Request::Mode { .. } => "document mode",
            Request::BitsPerChannel { .. } => "bits per channel",
            Request::Export { .. } => "export",
            Request::Dialogs => "dialogs",
            Request::SetDialogs(_) => "set dialogs",
            Request::SetCurrentDocument { .. } => "set current document",
        };
        ENDS.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((request, end(sent)));
    }

    pub(in super::super) fn end(sent: Result<&Desc, SendError>) -> RecordedEnd {
        let reply = match sent {
            Ok(reply) => reply,
            Err(SendError::Closed) => return RecordedEnd::Closed,
            Err(SendError::TimedOut) => return RecordedEnd::TimedOut,
            Err(SendError::Status(number)) => return RecordedEnd::SendError(number),
        };
        match reply_status(reply) {
            Err(ReplyError::Status(number)) => RecordedEnd::ReplyError(number),
            Err(ReplyError::Malformed) => RecordedEnd::Result("not a readable reply".to_owned()),
            Ok(()) => RecordedEnd::Result(match reply.get(DIRECT) {
                Err(number) => format!("no result ({number})"),
                Ok(value) => shape(&value),
            }),
        }
    }

    fn shape(value: &Desc) -> String {
        let Some(items) = value.items() else {
            return kind(value);
        };
        let kinds: Vec<_> = items
            .map(|item| item.as_ref().map_or("unreadable".to_owned(), kind))
            .collect();
        let count = kinds.len();
        let mut different = kinds;
        different.sort();
        different.dedup();
        format!("list of {count} ({})", different.join(", "))
    }

    fn kind(value: &Desc) -> String {
        value.kind().to_be_bytes().escape_ascii().to_string()
    }
}
