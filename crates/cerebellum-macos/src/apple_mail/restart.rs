//! What a restart of Mail needs: what is open in it, the event that asks it to
//! quit, and the app that it was started from. None of it makes macOS ask the
//! person for a permission, because a restart only happens while nobody is
//! there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{direct, wire, EventWindow, MailError, MailProcess, EVENT_TIMEOUT, REQUIREMENT};
use crate::apple_events::native::{code, Code, Desc, SendMode, Ticks};

/// The class of all windows, and the property of a main window that names its
/// window.
const WINDOW: Code = code(b"cwin");
/// A main window of Mail, with the list of mails.
const VIEWER: Code = code(b"mvwr");
const OUTBOX: Code = code(b"oumb");
/// Longer than reading the seal of an app on a busy computer takes.
const SIGNATURE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum event time for [`MailProcess::contents`].
pub const CONTENTS_TIMEOUT: Duration = Duration::from_secs(4);

/// Numbers only. No title or subject is read. A list is `None` when Mail answers
/// with -1728, that it can't find the objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailContents {
    /// The id of every window, also of a minimised one: a message that the person
    /// writes, an opened mail and the settings are windows, too.
    pub windows: Option<Vec<i32>>,
    /// The id of the window of every main window.
    pub viewer_windows: Option<Vec<i32>>,
    /// The number of windows, asked by an event of its own.
    pub window_count: usize,
    pub outbox: usize,
}

impl MailProcess {
    pub fn pid(&self) -> u32 {
        self.process.pid() as u32
    }

    /// When it was started, as the kernel says it, in microseconds.
    pub fn started(&self) -> u64 {
        self.process.started()
    }

    /// The app that this process was started from. `None` if it can't be read or
    /// if its files aren't signed as Mail now.
    pub fn app(&self) -> Option<PathBuf> {
        let executable = crate::process_executable_path(self.pid()).ok()??;
        // The process id may belong to another program by now.
        self.process.same_process().ok()?;
        let app = executable
            .ancestors()
            .find(|path| path.extension().is_some_and(|kind| kind == "app"))?;
        signed_as_mail(app).then(|| app.to_owned())
    }

    pub fn contents(&self, window: &mut EventWindow) -> Result<MailContents, MailError> {
        Ok(MailContents {
            // The main windows come first. One that closes in between is missing
            // in the list of all windows, and that is harmless.
            viewer_windows: ids(self.plain_exchange(window, viewer_window_ids(self.process.pid())))?,
            windows: ids(self.plain_exchange(window, window_ids(self.process.pid())))?,
            window_count: self.count(window, window_count(self.process.pid()))?,
            outbox: self.count(window, outbox_count(self.process.pid()))?,
        })
    }

    fn count(
        &self,
        window: &mut EventWindow,
        question: Result<Desc, i32>,
    ) -> Result<usize, MailError> {
        let reply = self.plain_exchange(window, question)?;
        direct(&reply)?
            .as_i32()
            .and_then(|count| usize::try_from(count).ok())
            .ok_or(MailError::BadReply)
    }

    /// Ask this process, and no other that is Mail now, to quit. Mail may end
    /// before it answers, so an error doesn't say that it goes on running: only
    /// [`MailError::Reply`] is an answer. Unsaved text makes Mail ask the person
    /// and answer that it doesn't quit.
    pub fn quit(&self, timeout: Duration) -> Result<(), MailError> {
        let event = quit_event(self.process.pid()).map_err(|_| MailError::BuildFailed)?;
        let ticks = Ticks::within(timeout).ok_or(MailError::Expired)?;
        self.process.same_process()?;
        let reply = event.send(ticks, SendMode::QUIT, || Ok::<_, MailError>(()))?;
        wire::reply_status(&reply)
    }
}

/// Open this app without bringing it to the front, if its files are still signed
/// as Mail, and wait until its process is there. An app that already runs is
/// left as it is.
pub fn open_in_background(app: &Path, timeout: Duration) -> bool {
    signed_as_mail(app)
        && crate::open_application(
            app,
            super::BUNDLE,
            false,
            timeout,
            // Mail opens its windows by itself, and nothing here needs one.
            Duration::ZERO,
            timeout,
        )
        .is_ok()
}

fn signed_as_mail(app: &Path) -> bool {
    matches!(
        crate::bundle_code_satisfies_requirement(app, REQUIREMENT, SIGNATURE_TIMEOUT),
        Ok(crate::RequirementCheck::Satisfied)
    )
}

/// The ids in an answer. That these lists hold a minimised message was measured.
pub(super) fn ids(reply: Result<Desc, MailError>) -> Result<Option<Vec<i32>>, MailError> {
    if matches!(reply, Err(MailError::ObjectGone)) {
        return Ok(None);
    }
    let list = direct(&reply?)?;
    let ids = list.items().ok_or(MailError::BadReply)?;
    ids.map(|id| id?.as_i32())
        .collect::<Option<_>>()
        .map(Some)
        .ok_or(MailError::BadReply)
}

/// `id of every window`
pub(super) fn window_ids(pid: i32) -> Result<Desc, i32> {
    wire::read(
        pid,
        wire::property(wire::all(wire::root()?, WINDOW)?, wire::ID)?,
    )
}

/// `id of window of every message viewer`. The id of a message viewer itself is
/// another number.
pub(super) fn viewer_window_ids(pid: i32) -> Result<Desc, i32> {
    let windows = wire::property(wire::all(wire::root()?, VIEWER)?, WINDOW)?;
    wire::read(pid, wire::property(windows, wire::ID)?)
}

/// `count every window`
pub(super) fn window_count(pid: i32) -> Result<Desc, i32> {
    wire::count(pid, wire::root()?, WINDOW)
}

pub(super) fn outbox_count(pid: i32) -> Result<Desc, i32> {
    wire::count(pid, wire::property(wire::root()?, OUTBOX)?, wire::MESSAGE)
}

/// Apple's ordinary quit event. It never says what to do with unsaved text,
/// because with `saving no` Mail would throw the person's words away.
pub(super) fn quit_event(pid: i32) -> Result<Desc, i32> {
    Desc::event(pid, code(b"aevt"), code(b"quit"))
}

const _: () = assert!(CONTENTS_TIMEOUT.as_millis() == 4 * EVENT_TIMEOUT.as_millis());
