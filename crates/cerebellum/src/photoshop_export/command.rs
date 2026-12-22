//! Runs the two Photoshop commands: list the open documents, and export one of
//! them. This decides what is asked and in which order, how long it may take,
//! who has to wait, and what each ending means for the caller.
//!
//! Every request can hang, because Photoshop may be showing a dialog. So each
//! call runs on a thread of its own that nobody joins, and `Photoshop` returns
//! by the request's time limit even if the system call behind it never does.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use cerebellum_ability::app_command::{PhotoshopExport, PhotoshopFormat};
use serde_json::{json, Value};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};

use super::{
    file::{remove_leftovers, FileRefusal, PictureKind, PrivateFolder, StagedPicture},
    names::{picture_file_names, NameSource},
};
use crate::ability_use::host_command::Context;

const MAX_LISTED: usize = 50;
const MAX_NAME_CHARS: usize = 255;

const DOCUMENT_NOT_OPEN: &str = "document_not_open";
const EXPIRED: &str = "expired";

/// Whether macOS lets this program control Photoshop.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Automation {
    Allowed,
    Refused,
    /// The next request makes macOS ask the person.
    Undecided,
    /// It couldn't be read, or not in time. The number is macOS's, if any.
    Failed(Option<i32>),
}

/// Why Photoshop gave no result.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Why {
    NotRunning,
    SeveralCopies,
    IdentityRefused,
    Restarted,
    DocumentNotOpen,
    Busy,
    AutomationRefused,
    Expired,
    /// The check directly before the request said no.
    Stopped,
    Failed(Option<i32>),
}

/// How far the request got.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Ended {
    NotSent,
    /// No answer by the request's time limit. Photoshop may still be working.
    TimedOut,
    /// Sending failed before the time limit, without a reply.
    SendFailed,
    Replied,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RequestError {
    pub(crate) why: Why,
    pub(crate) ended: Ended,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RequestTime {
    pub(crate) deadline: Instant,
    /// This request may make macOS ask the person. Then a read may take longer
    /// than usual, and the request ends one second before the deadline, so that
    /// the Automation state can be read once more.
    pub(crate) person_may_be_asked: bool,
}

/// One running, verified copy of Photoshop. Each call blocks, at most until its
/// deadline. `before` runs directly before the request is sent and after every
/// other wait. If it returns false, nothing is sent. The time a request may
/// take is worked out after that, from what is then left.
pub(crate) trait Photoshop: Send + 'static {
    /// Read without asking the person. The only error is that the copy is gone
    /// or was replaced.
    fn automation(&self, deadline: Instant) -> Result<Automation, RequestError>;
    /// The numbers of all open documents, in Photoshop's order.
    fn document_numbers(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Vec<i32>, RequestError>;
    fn current_document(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Option<i32>, RequestError>;
    fn document_name(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<String, RequestError>;
    fn export(
        &self,
        document: i32,
        format: PhotoshopFormat,
        folder: &Path,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError>;
}

#[derive(Debug)]
pub(crate) struct Refusal {
    code: &'static str,
    /// The error number of Photoshop or macOS. Their text is never passed on.
    error: Option<i32>,
}

impl Refusal {
    fn new(code: &'static str) -> Self {
        Self { code, error: None }
    }
}

impl From<FileRefusal> for Refusal {
    fn from(refusal: FileRefusal) -> Self {
        Self::new(refusal.code())
    }
}

impl From<Why> for Refusal {
    fn from(why: Why) -> Self {
        Self {
            code: match why {
                Why::NotRunning => "photoshop_not_running",
                Why::SeveralCopies => "photoshop_several_copies",
                Why::IdentityRefused => "photoshop_identity_refused",
                Why::Restarted => "photoshop_restarted",
                Why::DocumentNotOpen => DOCUMENT_NOT_OPEN,
                Why::Busy => "photoshop_busy",
                Why::AutomationRefused => "automation_permission_required",
                Why::Expired => EXPIRED,
                Why::Stopped => "cancelled",
                Why::Failed(_) => "photoshop_failed",
            },
            error: match why {
                Why::Failed(number) => number,
                _ => None,
            },
        }
    }
}

#[derive(Default)]
pub(crate) struct Documents {
    documents: Vec<Document>,
    more: bool,
}

struct Document {
    id: i32,
    name: String,
    front: bool,
}

pub(crate) enum Answer {
    Documents(Documents),
    Refused(Refusal),
}

impl Answer {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Documents(_) => "ok",
            Self::Refused(refusal) => refusal.code,
        }
    }

    /// The body, and whether it is a refusal.
    pub(crate) fn reply(&self) -> (Value, bool) {
        match self {
            Self::Documents(Documents { documents, more }) => {
                let documents: Vec<_> = documents
                    .iter()
                    .map(|Document { id, name, front }| json!({"id": id, "name": name, "front": front}))
                    .collect();
                (
                    json!({"result": {"documents": documents, "more": more}}),
                    false,
                )
            }
            Self::Refused(refusal) => {
                let mut reply = json!({"outcome": refusal.code});
                if let Some(number) = refusal.error {
                    reply["error"] = json!(number);
                }
                (reply, true)
            }
        }
    }
}

/// What an export uses besides Photoshop itself.
#[derive(Clone)]
pub(crate) struct Surroundings {
    pub(crate) temporary: PathBuf,
    pub(crate) home: PathBuf,
    /// Holds one permit, so that one export runs at a time.
    pub(crate) turn: Arc<Semaphore>,
    /// The time an export has from its start, waiting for its turn included.
    pub(crate) time: Duration,
    /// Sees width, height, size and first file name of the picture that the
    /// last step gets.
    #[cfg(test)]
    pub(crate) before_finish: Option<Arc<BeforeFinish>>,
}

#[cfg(test)]
pub(crate) type BeforeFinish = dyn Fn((u32, u32, u64), String) + Send + Sync;

/// List the open documents. `find` selects the running copy and must return by
/// the deadline it is given.
pub(crate) async fn documents<P: Photoshop>(
    context: Context,
    time: Duration,
    find: impl FnOnce(Instant) -> Result<P, RequestError> + Send + 'static,
) -> Answer {
    let deadline = deadline(&context, time);
    on_own_thread(move || match list_documents(&context, deadline, find) {
        Ok(documents) => Answer::Documents(documents),
        Err(refusal) => Answer::Refused(refusal),
    })
    .await
}

/// Export one document once no other export is running.
pub(crate) async fn export<P: Photoshop>(
    context: Context,
    request: PhotoshopExport,
    surroundings: Surroundings,
    find: impl FnOnce(Instant) -> Result<P, RequestError> + Send + 'static,
) -> Answer {
    let deadline = deadline(&context, surroundings.time);
    let turn = match wait_for_turn(&context, &surroundings.turn, deadline).await {
        Ok(turn) => turn,
        Err(refusal) => return Answer::Refused(refusal),
    };
    on_own_thread(move || {
        let answer = save_picture(&context, &request, &surroundings, deadline, find)
            .unwrap_or_else(Answer::Refused);
        // Given back only here, when all file work has ended. A caller that has
        // gone doesn't change that.
        drop(turn);
        answer
    })
    .await
}

fn deadline(context: &Context, time: Duration) -> Instant {
    let own = Instant::now() + time;
    context
        .deadline
        .map_or(own, |call| own.min(call.into_std()))
}

/// Run `work` on a thread that nobody joins. The runtime waits for its own
/// blocking threads when the module ends, so one of those could keep the module
/// alive for as long as Photoshop hangs.
async fn on_own_thread(work: impl FnOnce() -> Answer + Send + 'static) -> Answer {
    let (answer, answered) = oneshot::channel();
    let started = std::thread::Builder::new()
        .name("photoshop-command".to_owned())
        .spawn(move || {
            let _ = answer.send(work());
        });
    let answer = match started {
        Ok(_) => answered.await.ok(),
        Err(_) => None,
    };
    answer.unwrap_or_else(|| Answer::Refused(Refusal::new("internal_error")))
}

async fn wait_for_turn(
    context: &Context,
    turn: &Arc<Semaphore>,
    deadline: Instant,
) -> Result<OwnedSemaphorePermit, Refusal> {
    let waiting = || Refusal::new("export_waiting");
    tokio::select! {
        biased;
        // The call was answered without this export, for example after a stop.
        _ = context.terminal.watch_reply() => {}
        _ = context.guard.wait_for_refusal() => {}
        // Before the timer: with a free turn, a call that is out of time didn't
        // wait for another export, and is refused later for the time alone.
        turn = Arc::clone(turn).acquire_owned() => {
            return turn.map_err(|_| Refusal::new("internal_error"));
        }
        () = tokio::time::sleep_until(deadline.into()) => return Err(waiting()),
    }
    Err(match context.check_live() {
        Err(EXPIRED) => waiting(),
        Err(code) => Refusal::new(code),
        Ok(()) => Refusal::new("withdrawn"),
    })
}

fn list_documents<P: Photoshop>(
    context: &Context,
    deadline: Instant,
    find: impl FnOnce(Instant) -> Result<P, RequestError>,
) -> Result<Documents, Refusal> {
    let mut asking = Asking::start(context, deadline, find)?;
    let numbers = asking.ask(|app, time, before| app.document_numbers(time, before))?;
    if numbers.is_empty() {
        return Ok(Documents::default());
    }
    let front = asking.ask(|app, time, before| app.current_document(time, before))?;
    let mut documents = Vec::new();
    for &id in numbers.iter().take(MAX_LISTED) {
        match asking.ask(|app, time, before| app.document_name(id, time, before)) {
            Ok(name) => documents.push(Document {
                id,
                name: name.chars().take(MAX_NAME_CHARS).collect(),
                front: front == Some(id),
            }),
            // Closed since the list was read. No later document takes its place.
            Err(unanswered) if unanswered.refusal.code == DOCUMENT_NOT_OPEN => {}
            Err(unanswered) => return Err(unanswered.refusal),
        }
    }
    Ok(Documents {
        documents,
        more: numbers.len() > MAX_LISTED,
    })
}

fn save_picture<P: Photoshop>(
    context: &Context,
    request: &PhotoshopExport,
    surroundings: &Surroundings,
    deadline: Instant,
    find: impl FnOnce(Instant) -> Result<P, RequestError>,
) -> Result<Answer, Refusal> {
    let Surroundings {
        temporary, home, ..
    } = surroundings;
    remove_leftovers(temporary, home, SystemTime::now());

    let mut asking = Asking::start(context, deadline, find)?;
    let (document, format) = (request.document(), request.format());
    let document_name;
    let source = match request.name() {
        Some(name) => NameSource::Requested(name),
        None => {
            document_name =
                asking.ask(|app, time, before| app.document_name(document, time, before))?;
            NameSource::Document(&document_name)
        }
    };

    let kind = match format {
        PhotoshopFormat::Png => PictureKind::Png,
        PhotoshopFormat::Jpeg { .. } => PictureKind::Jpeg,
    };
    let folder = PrivateFolder::create(temporary, kind)?;
    let path = folder
        .target()
        .parent()
        .expect("the picture is in the folder");
    if let Err(unanswered) =
        asking.ask(|app, time, before| app.export(document, format, path, time, before))
    {
        match unanswered.ended {
            Ended::NotSent | Ended::Replied => folder.remove(),
            // Photoshop may still be writing. A later export removes the folder.
            Ended::TimedOut | Ended::SendFailed => {}
        }
        return Err(unanswered.refusal);
    }
    let staged = folder
        .take()
        .map_err(Refusal::from)
        .and_then(|picture| picture.stage(home, || asking.check(), || asking.check_stop()));
    // Only now, because removing the picture's name changes its file times, and
    // the copy compares those.
    folder.remove();
    let staged = staged?;

    let names = picture_file_names(source, format);
    #[cfg(test)]
    let mut names = names;
    #[cfg(test)]
    if let Some(look) = &surroundings.before_finish {
        let picture = staged.picture();
        look(
            (picture.width, picture.height, picture.bytes),
            names.next().expect("a first name"),
        );
    }
    Ok(finish(staged, names))
}

/// The last step of an export. `staged` is the complete, checked picture under
/// a temporary name in Pictures › Alfonso.
///
/// To publish it, this step has to check the permission, the connection, a stop
/// and the time a last time, commit the call to the export in a way that
/// decides against a stop or a withdrawal arriving at the same moment, give the
/// picture the first free one of `names`, and answer with its path and size.
/// None of that exists yet, so nothing is published: dropping `staged` removes
/// the temporary file, and the export is refused.
fn finish(staged: StagedPicture, _names: impl Iterator<Item = String>) -> Answer {
    drop(staged);
    Answer::Refused(Refusal::new("internal_error"))
}

/// A request without a result.
struct Unanswered {
    refusal: Refusal,
    ended: Ended,
}

impl From<Unanswered> for Refusal {
    fn from(unanswered: Unanswered) -> Self {
        unanswered.refusal
    }
}

/// The requests of one call to one copy of Photoshop.
struct Asking<'a, P> {
    app: P,
    context: &'a Context,
    deadline: Instant,
    /// macOS had no decision when it was read, and nothing was sent since.
    undecided: bool,
}

impl<'a, P: Photoshop> Asking<'a, P> {
    /// Select the copy and make sure that macOS hasn't refused. Nothing is
    /// sent, and macOS asks nothing.
    fn start(
        context: &'a Context,
        deadline: Instant,
        find: impl FnOnce(Instant) -> Result<P, RequestError>,
    ) -> Result<Self, Refusal> {
        context.check_live().map_err(Refusal::new)?;
        // The deadline can cut these checks short. They then report an ordinary
        // failure, but the real reason is the time.
        let unless_late = |why: Why| {
            if Instant::now() >= deadline {
                Refusal::new(EXPIRED)
            } else {
                why.into()
            }
        };
        let app = find(deadline).map_err(|error| match error.why {
            why @ (Why::IdentityRefused | Why::Failed(_)) => unless_late(why),
            why => why.into(),
        })?;
        let undecided = match app.automation(deadline).map_err(|error| error.why)? {
            Automation::Allowed => false,
            Automation::Undecided => true,
            Automation::Refused => return Err(Why::AutomationRefused.into()),
            Automation::Failed(number) => return Err(unless_late(Why::Failed(number))),
        };
        Ok(Self {
            app,
            context,
            deadline,
            undecided,
        })
    }

    fn ask<T>(
        &mut self,
        request: impl FnOnce(&P, RequestTime, &mut dyn FnMut() -> bool) -> Result<T, RequestError>,
    ) -> Result<T, Unanswered> {
        // Only the first request can make macOS ask.
        let person_may_be_asked = std::mem::take(&mut self.undecided);
        let time = RequestTime {
            deadline: self.deadline,
            person_may_be_asked,
        };
        let mut stopped = None;
        let mut before = || match self.context.check_live() {
            Ok(()) => true,
            Err(code) => {
                stopped = Some(code);
                false
            }
        };
        let result = request(&self.app, time, &mut before);
        result.map_err(|RequestError { why, ended }| {
            let refusal = match (why, stopped) {
                (Why::Stopped, Some(code)) => Refusal::new(code),
                (Why::Restarted, _) => why.into(),
                _ if person_may_be_asked && ended == Ended::TimedOut => self.after_silence(),
                _ => why.into(),
            };
            Unanswered { refusal, ended }
        })
    }

    /// A request that made macOS ask, or could have, got no answer at all.
    /// Either the person didn't answer macOS, or allowed it and Photoshop then
    /// didn't finish. Only the state tells which. Nothing more is sent.
    fn after_silence(&self) -> Refusal {
        match self.app.automation(self.deadline) {
            Ok(Automation::Allowed) => Why::Expired,
            Ok(Automation::Refused | Automation::Undecided | Automation::Failed(_)) => {
                Why::AutomationRefused
            }
            Err(error) => error.why,
        }
        .into()
    }

    /// The permission, the connection, a stop and the time.
    fn check(&self) -> Result<(), Refusal> {
        self.context.check_live().map_err(Refusal::new)?;
        self.check_time()
    }

    /// Like `check`, without reading the saved permission, so that it can run
    /// often.
    fn check_stop(&self) -> Result<(), Refusal> {
        self.context.check_connected().map_err(Refusal::new)?;
        self.check_time()
    }

    fn check_time(&self) -> Result<(), Refusal> {
        if Instant::now() >= self.deadline {
            return Err(Refusal::new(EXPIRED));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::{documents as native_documents, export as native_export};

#[cfg(target_os = "macos")]
mod native {
    use std::sync::LazyLock;

    use cerebellum_macos::photoshop::{self, AutomationState, PhotoshopError, PhotoshopProcess};

    use super::*;

    const DOCUMENTS_TIME: Duration = Duration::from_secs(10);
    const EXPORT_TIME: Duration = Duration::from_secs(60);

    /// A data home has one running module, and another account has its own
    /// Photoshop, so a lock in this process is enough.
    static TURN: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));

    pub(crate) async fn documents(context: Context) -> Answer {
        super::documents(context, DOCUMENTS_TIME, find).await
    }

    pub(crate) async fn export(context: Context, request: PhotoshopExport) -> Answer {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Answer::Refused(FileRefusal::NotSaved.into());
        };
        let surroundings = Surroundings {
            temporary: std::env::temp_dir(),
            home,
            turn: Arc::clone(&TURN),
            time: EXPORT_TIME,
            #[cfg(test)]
            before_finish: None,
        };
        super::export(context, request, surroundings, find).await
    }

    fn find(deadline: Instant) -> Result<PhotoshopProcess, RequestError> {
        Ok(PhotoshopProcess::running(deadline)?)
    }

    impl From<PhotoshopError> for RequestError {
        fn from(error: PhotoshopError) -> Self {
            use photoshop::{Ended as NativeEnded, Reason};
            Self {
                why: match error.reason {
                    Reason::NotRunning => Why::NotRunning,
                    Reason::SeveralCopies => Why::SeveralCopies,
                    Reason::IdentityRefused => Why::IdentityRefused,
                    Reason::Restarted => Why::Restarted,
                    Reason::DocumentNotOpen => Why::DocumentNotOpen,
                    Reason::Busy => Why::Busy,
                    Reason::AutomationRefused => Why::AutomationRefused,
                    Reason::Expired => Why::Expired,
                    Reason::Stopped => Why::Stopped,
                    Reason::Failed(number) => Why::Failed(number),
                    Reason::EventsClosed => Why::Failed(None),
                },
                ended: match error.ended {
                    NativeEnded::NotSent => Ended::NotSent,
                    NativeEnded::TimedOut => Ended::TimedOut,
                    NativeEnded::SendFailed => Ended::SendFailed,
                    NativeEnded::Replied => Ended::Replied,
                },
            }
        }
    }

    impl From<RequestTime> for photoshop::RequestTime {
        fn from(time: RequestTime) -> Self {
            if time.person_may_be_asked {
                Self::while_macos_asks(time.deadline)
            } else {
                Self::until(time.deadline)
            }
        }
    }

    impl Photoshop for PhotoshopProcess {
        fn automation(&self, deadline: Instant) -> Result<Automation, RequestError> {
            Ok(match self.automation(deadline)? {
                AutomationState::Allowed => Automation::Allowed,
                AutomationState::Refused => Automation::Refused,
                AutomationState::Undecided => Automation::Undecided,
                AutomationState::Failed(number) => Automation::Failed(number),
            })
        }

        fn document_numbers(
            &self,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<Vec<i32>, RequestError> {
            Ok(self.document_numbers(time.into(), before)?)
        }

        fn current_document(
            &self,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<Option<i32>, RequestError> {
            Ok(self.current_document(time.into(), before)?)
        }

        fn document_name(
            &self,
            document: i32,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<String, RequestError> {
            Ok(self.document_name(document, time.into(), before)?)
        }

        fn export(
            &self,
            document: i32,
            format: PhotoshopFormat,
            folder: &Path,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<(), RequestError> {
            let format = match format {
                PhotoshopFormat::Png => photoshop::ExportFormat::Png,
                PhotoshopFormat::Jpeg { quality } => photoshop::ExportFormat::Jpeg { quality },
            };
            Ok(self.export(document, format, folder, time.into(), before)?)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A test build never opens Apple Events, so the real copy isn't even
        /// looked for.
        #[test]
        fn a_test_build_never_finds_the_real_photoshop() {
            let error = find(Instant::now() + DOCUMENTS_TIME).err().unwrap();
            assert!(matches!(error.why, Why::Failed(None)), "{error:?}");
            assert_eq!(error.ended, Ended::NotSent);
        }
    }
}
