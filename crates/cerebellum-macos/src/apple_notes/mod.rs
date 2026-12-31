//! Apple Events and Accessibility readings from a pinned Apple Notes process.

mod events;
mod field;
mod wire;
mod words;

use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::apple_events::{ProcessError, RunningProcess};
use crate::ax_actions::AX_ERROR_CANNOT_COMPLETE;
use crate::AxElementActionError;

#[cfg(feature = "desk-probe")]
pub use crate::apple_events::open_events_for_attended_check;
pub use crate::apple_events::open_events_for_module;
pub use crate::apple_events::MODULE_CAN_SEND;
pub use events::{Account, Container, Folder, NoteFacts, NoteFlag};
pub use field::{Attachment, Field, FieldElement, Run};
pub use words::NotesWords;

pub const BUNDLE: &str = "com.apple.Notes";
const REQUIREMENT: &str = "identifier \"com.apple.Notes\" and anchor apple";
const APP: &str = "/System/Applications/Notes.app";
const ONE_NOTE: Duration = Duration::from_secs(1);
const FOLDER_TIME: Duration = Duration::from_secs(2);
const MAKE_TIME: Duration = Duration::from_secs(5);
const WINDOW_TIME: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotesError {
    NotRunning,
    ProcessChanged,
    Unavailable,
    Expired,
    Locked,
    NoWindow,
    Build,
    BadReply,
    Unanswered,
    Send(i32),
    Reply(i32),
    Ax(AxElementActionError),
}

impl From<ProcessError> for NotesError {
    fn from(error: ProcessError) -> Self {
        match error {
            ProcessError::NotRunning => Self::NotRunning,
            ProcessError::IdentityChanged => Self::ProcessChanged,
            ProcessError::Expired => Self::Expired,
            _ => Self::Unavailable,
        }
    }
}

impl From<AxElementActionError> for NotesError {
    fn from(error: AxElementActionError) -> Self {
        Self::Ax(error)
    }
}

pub struct NotesProcess {
    process: RunningProcess,
    send_error: Cell<Option<NotesError>>,
    may_ask: bool,
}

impl NotesProcess {
    pub fn running(deadline: Instant) -> Result<Self, NotesError> {
        Ok(Self {
            process: RunningProcess::verified(BUNDLE, REQUIREMENT, deadline)?,
            send_error: Cell::new(None),
            may_ask: crate::apple_events::may_ask(),
        })
    }

    pub fn pid(&self) -> u32 {
        self.process.pid() as u32
    }

    /// Start a verified Notes process without requiring Accessibility or a window.
    pub fn running_or_start_hidden(deadline: Instant) -> Result<Self, NotesError> {
        let deadline = deadline.min(Instant::now() + WINDOW_TIME);
        match Self::running(deadline) {
            Err(NotesError::NotRunning) => start_hidden(deadline, &[])?,
            result => return result,
        }
        loop {
            match Self::running(deadline) {
                Err(NotesError::NotRunning) => pause(deadline)?,
                result => return result,
            }
        }
    }

    pub fn event_unanswered(&self) -> bool {
        self.send_error.get() == Some(NotesError::Unanswered)
    }

    pub fn without_question(mut self) -> Self {
        self.may_ask = false;
        self
    }

    /// Ask macOS about Automation access without sending anything to Notes.
    pub fn automation_status(&self, ask: bool) -> Result<i32, NotesError> {
        self.process.same_process()?;
        crate::apple_events::native::permission(self.process.pid(), ask)
            .map_err(|_| NotesError::Unavailable)
    }

    pub fn running_with_window(deadline: Instant) -> Result<Self, NotesError> {
        let deadline = deadline.min(Instant::now() + WINDOW_TIME);
        match Self::running(deadline) {
            Ok(notes) => {
                notes.ensure_window(deadline)?;
                Ok(notes)
            }
            Err(NotesError::NotRunning) => {
                start_hidden(deadline, &[])?;
                loop {
                    match Self::running(deadline) {
                        Ok(notes) => {
                            notes.wait_for_window(deadline)?;
                            return Ok(notes);
                        }
                        Err(NotesError::NotRunning) => pause(deadline)?,
                        Err(error) => return Err(error),
                    }
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Reopen only this process, without activating it.
    pub fn ensure_window(&self, deadline: Instant) -> Result<(), NotesError> {
        let deadline = deadline.min(Instant::now() + WINDOW_TIME);
        if self.has_window(deadline)? {
            return Ok(());
        }
        signed_bundle(deadline)?;
        self.process.same_process()?;
        let opened = crate::request_application_reopen(Path::new(APP), false)
            .map_err(|_| NotesError::Unavailable)?;
        let pid = opened
            .recv_timeout(remaining(deadline)?)
            .map_err(|_| NotesError::Expired)?
            .map_err(|_| NotesError::Unavailable)?;
        if pid != self.pid() {
            return Err(NotesError::ProcessChanged);
        }
        self.wait_for_window(deadline)
    }

    fn wait_for_window(&self, deadline: Instant) -> Result<(), NotesError> {
        loop {
            match self.has_window(deadline) {
                Ok(true) => return Ok(()),
                // Notes doesn't answer Accessibility yet while it starts.
                Ok(false)
                | Err(NotesError::Ax(AxElementActionError::Failed {
                    ax_error: AX_ERROR_CANNOT_COMPLETE,
                })) => {}
                Err(error) => return Err(error),
            }
            pause(deadline).map_err(|_| NotesError::NoWindow)?;
        }
    }

    #[cfg(feature = "desk-probe")]
    pub fn start_in_german_for_probe(deadline: Instant) -> Result<Self, NotesError> {
        if !matches!(Self::running(deadline), Err(NotesError::NotRunning)) {
            return Err(NotesError::Unavailable);
        }
        start_hidden(deadline, &["-AppleLanguages", "(de)"])?;
        loop {
            match Self::running(deadline) {
                Ok(notes) => {
                    notes.wait_for_window(deadline)?;
                    return Ok(notes);
                }
                Err(NotesError::NotRunning) => pause(deadline)?,
                Err(error) => return Err(error),
            }
        }
    }
}

fn remaining(deadline: Instant) -> Result<Duration, NotesError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    (!remaining.is_zero())
        .then_some(remaining)
        .ok_or(NotesError::Expired)
}

fn pause(deadline: Instant) -> Result<(), NotesError> {
    std::thread::sleep(remaining(deadline)?.min(Duration::from_millis(25)));
    Ok(())
}

fn signed_bundle(deadline: Instant) -> Result<(), NotesError> {
    let timeout = remaining(deadline)?.min(ONE_NOTE);
    match crate::bundle_code_satisfies_requirement(Path::new(APP), REQUIREMENT, timeout) {
        Ok(crate::RequirementCheck::Satisfied) => Ok(()),
        _ => Err(NotesError::Unavailable),
    }
}

fn start_hidden(deadline: Instant, arguments: &[&str]) -> Result<(), NotesError> {
    use std::process::{Command, Stdio};

    signed_bundle(deadline)?;
    let mut command = Command::new("/usr/bin/open");
    command.args(["-g", "-j", "-a", APP]);
    if !arguments.is_empty() {
        command.arg("--args").args(arguments);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| NotesError::Unavailable)?;
    loop {
        if let Some(status) = child.try_wait().map_err(|_| NotesError::Unavailable)? {
            return status
                .success()
                .then_some(())
                .ok_or(NotesError::Unavailable);
        }
        if let Err(error) = pause(deadline) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    }
}
