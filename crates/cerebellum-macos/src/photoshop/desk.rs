//! What only the attended desk check asks Photoshop: to run one of a few fixed
//! scripts, and to run an Action of its own. A build without the `desk-probe`
//! feature has none of it. The check needs the scripts to prepare its documents
//! and Actions and to remove them again, and it measures what a later command for
//! Actions could rely on.
//!
//! No text of a script comes from outside the program. What differs from run to
//! run is sent beside the script, as text that Photoshop doesn't run.

use std::path::Path;
use std::time::{Duration, Instant};

use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::NSString;

use super::{
    checked_exchange, replies, Ended, PhotoshopError, PhotoshopProcess, Reason, RecordedEnd,
    RequestTime,
};
use crate::apple_events::may_ask;
use crate::apple_events::native::{code, Code, Desc, SendError, Ticks, DIRECT};

const RUN_SCRIPT: (Code, Code) = (code(b"misc"), code(b"DjxM"));
const ARGUMENTS: Code = code(b"JArg");
const RUN_ACTION: (Code, Code) = (code(b"misc"), code(b"DoAc"));
const FROM_SET: Code = code(b"from");
/// The kind of text that AppleScript sends to a program.
const UTF16: Code = code(b"utxt");

/// All scripts there are. Each has a file in the folder `desk`, which says what
/// it does and answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeskScript {
    Make,
    Open,
    State,
    Front,
    Busy,
    Close,
    CountActions,
    LoadActions,
    OwnActions,
    CleanupStatus,
}

/// One script file, or two, after the part that all of them share. Together they
/// are one function, so that Photoshop keeps nothing of them. The callers write the
/// `include_str!`, so that the gate can see which file each one reads.
macro_rules! script {
    ($($include:tt)+) => {
        concat!(
            "(function (given) {\n",
            include_str!("desk/common.js"),
            $($include)+,
            "})(arguments);\n"
        )
    };
}

impl DeskScript {
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Make => script!(include_str!("desk/make.js")),
            Self::Open => script!(include_str!("desk/open.js")),
            Self::State => script!(include_str!("desk/state.js")),
            Self::Front => script!(include_str!("desk/front.js")),
            Self::Busy => script!(include_str!("desk/busy.js")),
            Self::Close => script!(
                include_str!("desk/actions.js"),
                include_str!("desk/close.js")
            ),
            Self::CountActions => script!(
                include_str!("desk/actions.js"),
                include_str!("desk/count-actions.js")
            ),
            Self::LoadActions => script!(
                include_str!("desk/actions.js"),
                include_str!("desk/load-actions.js")
            ),
            Self::OwnActions => script!(
                include_str!("desk/actions.js"),
                include_str!("desk/own-actions.js")
            ),
            // Deliberately omit the shared wrapper: it changes displayDialogs.
            Self::CleanupStatus => include_str!("desk/cleanup-status.js"),
        }
    }
}

/// What a script gets besides its own text.
#[derive(Debug, Clone, Copy)]
pub struct DeskInput<'a> {
    /// The folder with the documents of the check.
    pub folder: &'a Path,
    /// The ids that [`DeskScript::Make`] answered.
    pub made: &'a [i32],
    /// What this one script is about, as its file says.
    pub about: &'a str,
}

/// What the check asks to run. The Actions that exist are in the set that it
/// loads itself. None of them has a step that stops for a dialog, because its
/// window would come up in front of the person's other applications, and nothing
/// prevents that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeskAction {
    OneStep,
    ManySteps,
    MissingSet,
    MissingAction,
    WrongCase,
}

impl DeskAction {
    /// The set, and the Action in it.
    pub fn names(self) -> (&'static str, &'static str) {
        const OWN: &str = "ck desk check";
        match self {
            Self::OneStep => (OWN, "Invert once"),
            Self::ManySteps => (OWN, "Invert 400 times"),
            Self::MissingSet => ("ck desk no such set", "Invert once"),
            Self::MissingAction => (OWN, "ck desk no such action"),
            Self::WrongCase => (OWN, "invert ONCE"),
        }
    }
}

/// How such a request ended. It has a type of its own, because the meanings in
/// `replies.rs` belong to the exporting requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskAnswer {
    pub end: RecordedEnd,
    /// The text that a script answered. The answer of an Action is only
    /// described by `end`, because nobody knows what is in it.
    pub text: Option<String>,
}

impl PhotoshopProcess {
    /// The error says why nothing was sent, or that this copy is gone.
    pub fn run_desk_script(
        &self,
        script: DeskScript,
        input: DeskInput,
        time: Duration,
    ) -> Result<DeskAnswer, Reason> {
        let pid = self.pid();
        let (folder, made) = (input.folder.to_owned(), input.made.to_owned());
        let about = input.about.to_owned();
        let event = move || {
            let input = DeskInput {
                folder: &folder,
                made: &made,
                about: &about,
            };
            script_event(pid, script, input)
        };
        self.desk_request(event, time, true)
    }

    pub fn run_desk_action(
        &self,
        action: DeskAction,
        time: Duration,
    ) -> Result<DeskAnswer, Reason> {
        let pid = self.pid();
        self.desk_request(move || action_event(pid, action), time, false)
    }

    fn desk_request(
        &self,
        event: impl FnOnce() -> Result<Desc, i32> + Send + 'static,
        time: Duration,
        with_text: bool,
    ) -> Result<DeskAnswer, Reason> {
        let time = RequestTime::until(Instant::now() + time);
        let answered = checked_exchange(
            || self.0.same_process().is_ok(),
            || true,
            |now| time.limit(now, None),
            move |limit| {
                let event = event()
                    .map_err(|number| PhotoshopError::not_sent(Reason::Failed(Some(number))))?;
                let ticks = Ticks::within(limit.saturating_duration_since(Instant::now()))
                    .ok_or(PhotoshopError::not_sent(Reason::Expired))?;
                let sent = event.send(ticks, may_ask(), || Ok::<(), SendError>(()));
                let text = match &sent {
                    Ok(reply) if with_text => replies::text(reply),
                    _ => None,
                };
                let end = replies::end(sent.as_ref().map_err(|error| *error));
                Ok(DeskAnswer { end, text })
            },
        );
        match answered {
            Ok(answer) => Ok(answer),
            Err(PhotoshopError {
                reason: Reason::Expired,
                ended: Ended::TimedOut,
            }) => Ok(DeskAnswer {
                end: RecordedEnd::TimedOut,
                text: None,
            }),
            Err(error) => Err(error.reason),
        }
    }
}

pub(super) fn script_event(pid: i32, script: DeskScript, input: DeskInput) -> Result<Desc, i32> {
    let folder = input.folder.to_str().ok_or(-50)?;
    let made: Vec<_> = input.made.iter().map(i32::to_string).collect();
    let mut event = text_event(pid, RUN_SCRIPT, script.text())?;
    let beside = [text(folder)?, text(&made.join(","))?, text(input.about)?];
    event.put(ARGUMENTS, &Desc::list(&beside)?)?;
    Ok(event)
}

pub(super) fn action_event(pid: i32, action: DeskAction) -> Result<Desc, i32> {
    let (set, name) = action.names();
    let mut event = text_event(pid, RUN_ACTION, name)?;
    event.put(FROM_SET, &text(set)?)?;
    Ok(event)
}

fn text_event(pid: i32, (class, kind): (Code, Code), direct: &str) -> Result<Desc, i32> {
    let mut event = Desc::event(pid, class, kind)?;
    event.put(DIRECT, &text(direct)?)?;
    Ok(event)
}

fn text(value: &str) -> Result<Desc, i32> {
    let units: Vec<_> = value.encode_utf16().flat_map(u16::to_ne_bytes).collect();
    Desc::data(UTF16, &units)
}

/// The bundle identifier of a running program, for the log of which one is in
/// front. `None` if it has none or is gone.
pub fn bundle_identifier(pid: i32) -> Option<String> {
    autoreleasepool(|_| {
        let class = AnyClass::get(c"NSRunningApplication")?;
        // SAFETY: a documented class query that only reads. Both results may be
        // nil, and they are retained while they are used.
        let app: Option<Retained<AnyObject>> =
            unsafe { msg_send![class, runningApplicationWithProcessIdentifier: pid] };
        let identifier: Option<Retained<NSString>> = unsafe { msg_send![&*app?, bundleIdentifier] };
        identifier.map(|identifier| identifier.to_string())
    })
}
