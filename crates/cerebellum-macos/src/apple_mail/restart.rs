//! What a restart of Mail needs: what is open in it, the event that asks it to
//! quit, and the app that it was started from. None of it makes macOS ask the
//! person for a permission, because a restart only happens while nobody is
//! there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::native::{code, Code, Desc, SendMode, Ticks};
use super::{direct, wire, EventWindow, MailError, MailProcess, EVENT_TIMEOUT, REQUIREMENT};

const WINDOW: Code = code(b"cwin");
/// A main window of Mail, with the list of mails.
const VIEWER: Code = code(b"mvwr");
const OUTBOX: Code = code(b"oumb");
/// Longer than reading the seal of an app on a busy computer takes.
const SIGNATURE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum event time for [`MailProcess::contents`].
pub const CONTENTS_TIMEOUT: Duration = Duration::from_secs(3);

/// Numbers only. No title or subject is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailContents {
    /// Every window, also a minimised one: a message that the person writes, an
    /// opened mail and the settings are windows, too.
    pub windows: usize,
    /// Mail's main windows, which are also among `windows`.
    pub viewers: usize,
    pub outbox: usize,
}

impl MailProcess {
    pub fn pid(&self) -> u32 {
        self.pid as u32
    }

    /// When it was started, as the kernel says it, in microseconds.
    pub fn started(&self) -> u64 {
        self.started
    }

    /// The app that this process was started from. `None` if it can't be read or
    /// if its files aren't signed as Mail now.
    pub fn app(&self) -> Option<PathBuf> {
        let executable = crate::process_executable_path(self.pid()).ok()??;
        // The process id may belong to another program by now.
        self.same_process().ok()?;
        let app = executable
            .ancestors()
            .find(|path| path.extension().is_some_and(|kind| kind == "app"))?;
        signed_as_mail(app).then(|| app.to_owned())
    }

    pub fn contents(&self, window: &mut EventWindow) -> Result<MailContents, MailError> {
        Ok(MailContents {
            windows: self.count_every(window, WINDOW)?,
            viewers: self.count_every(window, VIEWER)?,
            outbox: self.outbox(window)?,
        })
    }

    /// Counts the ids that Mail lists, as a script does that asks for its
    /// windows. That these lists hold a minimised message was measured.
    fn count_every(&self, window: &mut EventWindow, class: Code) -> Result<usize, MailError> {
        match self.plain_exchange(window, every_id(self.pid, class)) {
            // Mail says that it can't find the objects when there is none.
            Err(MailError::ObjectGone) => Ok(0),
            reply => Ok(direct(&reply?)?.items().ok_or(MailError::BadReply)?.count()),
        }
    }

    fn outbox(&self, window: &mut EventWindow) -> Result<usize, MailError> {
        let reply = self.plain_exchange(window, outbox_count(self.pid))?;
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
        let event = quit_event(self.pid).map_err(|_| MailError::BuildFailed)?;
        let ticks = Ticks::within(timeout).ok_or(MailError::Expired)?;
        self.same_process()?;
        let reply = event.send(ticks, SendMode::QUIT, || Ok(()))?;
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

pub(super) fn every_id(pid: i32, class: Code) -> Result<Desc, i32> {
    wire::read(
        pid,
        wire::property(wire::all(wire::root()?, class)?, wire::ID)?,
    )
}

pub(super) fn outbox_count(pid: i32) -> Result<Desc, i32> {
    wire::count(pid, wire::property(wire::root()?, OUTBOX)?, wire::MESSAGE)
}

/// Apple's ordinary quit event. It never says what to do with unsaved text,
/// because with `saving no` Mail would throw the person's words away.
pub(super) fn quit_event(pid: i32) -> Result<Desc, i32> {
    Desc::event(pid, code(b"aevt"), code(b"quit"))
}

const _: () = assert!(CONTENTS_TIMEOUT.as_millis() == 3 * EVENT_TIMEOUT.as_millis());
