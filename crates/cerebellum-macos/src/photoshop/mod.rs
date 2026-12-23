//! Native Apple Events for one running copy of Photoshop: reading its open
//! documents and exporting one of them. Every call blocks, at most until its
//! time limit. The caller owns consent, the folder and what is done with the
//! file. The codes come from `dictionary.md` beside this file.

#[cfg(feature = "desk-probe")]
mod desk;
mod replies;
mod requests;

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub use crate::apple_events::automation::AutomationState;
use crate::apple_events::native::{Desc, SendError, Ticks};
#[cfg(feature = "desk-probe")]
pub use crate::apple_events::send_without_question_for_attended_check;
use crate::apple_events::{automation, may_ask, ProcessError, RunningProcess};
#[cfg(feature = "desk-probe")]
pub use desk::{bundle_identifier, DeskAction, DeskAnswer, DeskInput, DeskScript};
#[cfg(feature = "desk-probe")]
pub use replies::{take_recorded_ends, RecordedEnd};
use requests::Request;

const BUNDLE: &str = "com.adobe.Photoshop";
const REQUIREMENT: &str = "identifier \"com.adobe.Photoshop\" and anchor apple generic and \
                           certificate leaf[subject.OU] = \"JQ525L2MZD\"";

/// The most time one read request may take, unless macOS may show its question.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// What a request that may show macOS's question leaves of the call's time, so
/// that the Automation state can be read once more if the question isn't answered.
pub const AFTER_QUESTION: Duration = Duration::from_secs(1);

/// Why a call has no result. It never carries text from Photoshop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NotRunning,
    SeveralCopies,
    /// The running program isn't signed as Adobe's Photoshop. It wasn't asked.
    IdentityRefused,
    /// Photoshop quit or restarted after this copy was selected.
    Restarted,
    DocumentNotOpen,
    /// Photoshop said that it needs the person, or a read used up
    /// [`READ_TIMEOUT`] while the caller still had time.
    Busy,
    /// macOS refused the request.
    AutomationRefused,
    /// The caller's own time ran out.
    Expired,
    /// The caller's check directly before the request said no.
    Stopped,
    /// Any other failure, with the error number if there is one.
    Failed(Option<i32>),
    /// This program never opened Apple Events.
    EventsClosed,
}

/// How far the request got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// No request was sent.
    NotSent,
    /// The request ran into its time limit without an answer. Photoshop may
    /// still be working on it.
    TimedOut,
    /// Sending ended with an error before the time limit, without a reply.
    SendFailed,
    /// Photoshop replied.
    Replied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhotoshopError {
    pub reason: Reason,
    pub ended: Ended,
}

impl PhotoshopError {
    fn not_sent(reason: Reason) -> Self {
        Self {
            reason,
            ended: Ended::NotSent,
        }
    }
}

impl From<ProcessError> for PhotoshopError {
    fn from(error: ProcessError) -> Self {
        Self::not_sent(match error {
            ProcessError::EventsClosed => Reason::EventsClosed,
            ProcessError::Expired => Reason::Expired,
            ProcessError::NotRunning => Reason::NotRunning,
            ProcessError::SeveralCopies => Reason::SeveralCopies,
            ProcessError::LookupFailed => Reason::Failed(None),
            ProcessError::SignatureRefused => Reason::IdentityRefused,
            ProcessError::IdentityChanged => Reason::Restarted,
        })
    }
}

/// The time a request may use.
#[derive(Debug, Clone, Copy)]
pub struct RequestTime {
    deadline: Instant,
    question: bool,
}

impl RequestTime {
    /// A request that ends by the caller's deadline.
    pub fn until(deadline: Instant) -> Self {
        Self {
            deadline,
            question: false,
        }
    }

    /// The first request while [`AutomationState::Undecided`]. macOS may ask
    /// the person, so a read isn't held to [`READ_TIMEOUT`], and
    /// [`AFTER_QUESTION`] of the caller's time is left over.
    pub fn while_macos_asks(deadline: Instant) -> Self {
        Self {
            deadline,
            question: true,
        }
    }

    /// When a request sent at `now` must end, and why it has no answer by then.
    fn limit(self, now: Instant, most: Option<Duration>) -> Option<(Instant, Reason)> {
        let kept = if self.question {
            AFTER_QUESTION
        } else {
            Duration::ZERO
        };
        let left = self
            .deadline
            .saturating_duration_since(now)
            .saturating_sub(kept);
        if left.is_zero() {
            return None;
        }
        Some(match most {
            Some(most) if !self.question && most < left => (now + most, Reason::Busy),
            _ => (now + left, Reason::Expired),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// PNG-24 with transparency.
    Png,
    /// The quality goes from 1 to 100.
    Jpeg { quality: u8 },
}

impl ExportFormat {
    /// The name of the file that Photoshop is told to write.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Png => "export.png",
            Self::Jpeg { .. } => "export.jpg",
        }
    }
}

/// One running copy, selected and with its signature checked, without opening
/// Photoshop or bringing it to the front.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PhotoshopProcess(RunningProcess);

impl PhotoshopProcess {
    pub fn running(deadline: Instant) -> Result<Self, PhotoshopError> {
        Ok(Self(RunningProcess::verified(
            BUNDLE,
            REQUIREMENT,
            deadline,
        )?))
    }

    /// Lets the attended check see whether Photoshop came to the front.
    #[cfg(feature = "desk-probe")]
    pub fn pid(&self) -> i32 {
        self.0.pid()
    }

    /// macOS's Automation state for this copy, read without asking the person.
    /// The only error is that the copy is gone or was replaced.
    pub fn automation(&self, deadline: Instant) -> Result<AutomationState, PhotoshopError> {
        let state = automation::read(self.0, deadline);
        if matches!(state, AutomationState::Failed(_)) {
            self.0.same_process()?;
        }
        Ok(state)
    }

    /// The numbers of all open documents, in Photoshop's order.
    ///
    /// `before` runs directly before the request is sent, here and in the
    /// other requests. If it returns false, nothing is sent.
    pub fn document_numbers(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Vec<i32>, PhotoshopError> {
        let numbers = self.exchange(time, before, Request::DocumentNumbers, replies::numbers);
        replies::unless_none_open(numbers, Vec::new())
    }

    /// The number of the document in front, or `None` if no document is open.
    pub fn current_document(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Option<i32>, PhotoshopError> {
        let number = self.exchange(time, before, Request::CurrentDocument, |reply| {
            replies::number(reply).map(Some)
        });
        replies::unless_none_open(number, None)
    }

    pub fn document_name(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<String, PhotoshopError> {
        self.exchange(time, before, Request::Name { document }, replies::text)
    }

    /// Ask Photoshop to write one document to [`ExportFormat::file_name`] in
    /// `folder`, an absolute path. A success means only that Photoshop replied
    /// without an error, so the caller still has to check the file.
    pub fn export(
        &self,
        document: i32,
        format: ExportFormat,
        folder: &Path,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), PhotoshopError> {
        let request = Request::Export {
            document,
            format,
            folder: folder.to_owned(),
        };
        self.exchange(time, before, request, |_| Some(()))
    }

    fn exchange<T: Send + 'static>(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
        request: Request,
        decode: fn(&Desc) -> Option<T>,
    ) -> Result<T, PhotoshopError> {
        let most = match request {
            Request::Export { .. } => None,
            _ => Some(READ_TIMEOUT),
        };
        let pid = self.0.pid();
        checked_exchange(
            || self.0.same_process().is_ok(),
            before,
            |now| time.limit(now, most),
            move |limit| send(pid, &request, limit, decode),
        )
    }
}

/// Check the copy, ask the caller, set the limit, and only then send. The send
/// has its own thread, which nobody joins: a system call that never returns
/// delays neither the caller nor the end of the process, and what returns after
/// the limit is thrown away.
fn checked_exchange<T: Send + 'static>(
    same_process: impl Fn() -> bool,
    before: impl FnOnce() -> bool,
    limit: impl FnOnce(Instant) -> Option<(Instant, Reason)>,
    send: impl FnOnce(Instant) -> Result<T, PhotoshopError> + Send + 'static,
) -> Result<T, PhotoshopError> {
    if !same_process() {
        return Err(PhotoshopError::not_sent(Reason::Restarted));
    }
    if !before() {
        return Err(PhotoshopError::not_sent(Reason::Stopped));
    }
    let (limit, out_of_time) =
        limit(Instant::now()).ok_or(PhotoshopError::not_sent(Reason::Expired))?;
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("photoshop-request".to_owned())
        .spawn(move || {
            let _ = sender.send(send(limit));
        })
        .map_err(|_| PhotoshopError::not_sent(Reason::Failed(None)))?;
    let result = match receiver.recv_timeout(limit.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(PhotoshopError {
            reason: out_of_time,
            ended: Ended::TimedOut,
        }),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(PhotoshopError {
            reason: Reason::Failed(None),
            ended: Ended::SendFailed,
        }),
    };
    result.map_err(|mut error| {
        if error.ended == Ended::TimedOut {
            error.reason = out_of_time;
        }
        // Without a reply, Photoshop may have quit during the request.
        if matches!(error.ended, Ended::TimedOut | Ended::SendFailed) && !same_process() {
            error.reason = Reason::Restarted;
        }
        error
    })
}

fn send<T>(
    pid: i32,
    request: &Request,
    limit: Instant,
    decode: fn(&Desc) -> Option<T>,
) -> Result<T, PhotoshopError> {
    let event = requests::event(pid, request)
        .map_err(|_| PhotoshopError::not_sent(Reason::Failed(None)))?;
    let ticks = Ticks::within(limit.saturating_duration_since(Instant::now()))
        .ok_or(PhotoshopError::not_sent(Reason::Expired))?;
    let sent = event.send(ticks, may_ask(), || Ok::<(), SendError>(()));
    #[cfg(feature = "desk-probe")]
    replies::record_end(request, sent.as_ref().map_err(|error| *error));
    let reply = sent.map_err(replies::send_error)?;
    replies::answer(&reply, decode)
}

#[cfg(test)]
mod tests;
