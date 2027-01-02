//! Runs the two Photoshop commands: list the open documents, and export one of
//! them. This decides what is asked and in which order, how long it may take,
//! who has to wait, and what each ending means for the caller.
//!
//! Every request can hang, because Photoshop may be showing a dialog. So each
//! call runs on a thread of its own that nobody joins, and `Photoshop` returns
//! by the request's time limit even if the system call behind it never does.
//! `front.rs` says what an export changes in Photoshop and puts back.
//!
//! An export commits in two steps. First it takes the gate of the call's
//! terminal arbiter, which alone decides against a stop or a closed connection.
//! Then it marks the call's dispatch witness while the permission is held,
//! which decides against a withdrawal, the end of the time and a lost worker.
//! Only after the mark does the picture get its final name.

#![cfg_attr(
    not(any(test, target_os = "macos")),
    allow(dead_code, reason = "a pretend Photoshop doesn't fail in every way")
)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use cerebellum_ability::app_command::{AppCommand, PhotoshopExport, PhotoshopFormat};
use cerebellum_core::dispatch_witness::DispatchWitness;
use serde_json::{json, Value};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};

use super::{
    file::{
        remove_leftovers, FileRefusal, PictureKind, PrivateFolder, PublishedPicture, MIN_FREE_BYTES,
    },
    front::{with_document_in_front, DialogsBefore, InFront},
    names::{picture_file_names, NameSource},
    texts,
};
use crate::{ability_grants::GuardRefusal, ability_use::host_command::Context};
use cerebellum_core::call::MutationDenied;

const MAX_LISTED: usize = 50;
const MAX_NAME_CHARS: usize = 255;

const DOCUMENT_NOT_OPEN: &str = "document_not_open";
const EXPIRED: &str = "expired";
const INTERNAL_ERROR: &str = "internal_error";

/// One export's right to mark its call as committed. It can be used once.
///
/// The thread that saves the picture can outlive the worker that answers the
/// call. Whoever gives up on that thread takes the right away first. Then
/// either the thread has already used it and the picture may exist, or nothing
/// is ever published.
#[derive(Default)]
pub(crate) struct MarkRight(Mutex<Right>);

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Right {
    #[default]
    Unused,
    Used,
    TakenAway,
}

impl MarkRight {
    fn lock(&self) -> std::sync::MutexGuard<'_, Right> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Mark the witness. False if the right was used or taken away before.
    fn mark(&self, witness: &DispatchWitness) -> bool {
        // Held until the witness is marked, so that nobody can take the right
        // away in between.
        let mut right = self.lock();
        if *right != Right::Unused {
            return false;
        }
        *right = Right::Used;
        witness.mark_committed();
        true
    }

    /// True if the export never marked its call, and now never will.
    pub(crate) fn take_away(&self) -> bool {
        let mut right = self.lock();
        if *right == Right::Used {
            return false;
        }
        *right = Right::TakenAway;
        true
    }

    pub(crate) fn is_taken_away(&self) -> bool {
        *self.lock() == Right::TakenAway
    }
}

/// Whether macOS lets this program control Photoshop.
#[derive(Clone, Copy, Debug)]
pub enum Automation {
    Allowed,
    Refused,
    /// The next request makes macOS ask the person.
    Undecided,
    /// It couldn't be read, or not in time. The number is macOS's, if any.
    Failed(Option<i32>),
}

/// Why Photoshop gave no result.
#[derive(Clone, Copy, Debug)]
pub enum Why {
    NotRunning,
    SeveralCopies,
    IdentityRefused,
    Restarted,
    DocumentNotOpen,
    /// Another document is in front inside Photoshop.
    NotInFront,
    /// Photoshop ended the request itself, for example because a window of it
    /// was closed.
    WindowClosed,
    /// What was asked for isn't there or can't be done now. Photoshop says the
    /// same about a document that isn't open, so only its list tells.
    NotAvailable(i32),
    /// The private folder is gone.
    NoFolder(i32),
    Busy,
    AutomationRefused,
    Expired,
    /// The check directly before the request said no.
    Stopped,
    Failed(Option<i32>),
}

/// How far the request got.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ended {
    NotSent,
    /// No answer by the request's time limit. Photoshop may still be working.
    TimedOut,
    /// Sending failed before the time limit, without a reply.
    SendFailed,
    Replied,
}

/// Whether Photoshop shows its windows while another program controls it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dialogs {
    Always,
    /// Only for errors.
    Errors,
    Never,
}

#[derive(Clone, Copy, Debug)]
pub struct RequestError {
    pub why: Why,
    pub ended: Ended,
}

#[derive(Clone, Copy, Debug)]
pub struct RequestTime {
    pub deadline: Instant,
    /// This request may make macOS ask the person. Then a read may take longer
    /// than usual, and the request ends one second before the deadline, so that
    /// the Automation state can be read once more.
    pub person_may_be_asked: bool,
}

/// One running, verified copy of Photoshop. Each call blocks, at most until its
/// deadline. `before` runs directly before the request is sent and after every
/// other wait. If it returns false, nothing is sent. The time a request may
/// take is worked out after that, from what is then left.
pub trait Photoshop: Send + 'static {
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
    fn document_mode(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<[u8; 4], RequestError>;
    fn document_bits_per_channel(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<[u8; 4], RequestError>;
    /// Works only for the document in front inside Photoshop.
    fn export(
        &self,
        document: i32,
        format: PhotoshopFormat,
        folder: &Path,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError>;
    fn dialogs(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Dialogs, RequestError>;
    fn set_dialogs(
        &self,
        dialogs: Dialogs,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError>;
    /// Put one document in front of the others inside Photoshop. It must have
    /// been in the list just before, because for another number Photoshop can
    /// show a window and answer nothing until a person closes it.
    fn set_current_document(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError>;
    /// Whether Photoshop is the application in front on this computer. Photoshop
    /// isn't asked.
    fn is_in_front(&self) -> bool;
}

#[derive(Debug)]
pub struct Refusal {
    code: &'static str,
    /// The error number of Photoshop or macOS. Their text is never passed on.
    error: Option<i32>,
    message: Option<String>,
}

impl Refusal {
    fn new(code: &'static str) -> Self {
        Self {
            code,
            error: None,
            message: None,
        }
    }

    fn with_message(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            ..Self::new(code)
        }
    }

    fn document_kind(detail: &str) -> Self {
        Self::with_message("photoshop_failed", texts::document_kind(detail))
    }

    fn temporary_disk(before_changes: bool) -> Self {
        Self::with_message("export_invalid", texts::temporary_disk(before_changes))
    }

    /// The person is working in another document.
    pub(super) fn photoshop_in_use() -> Self {
        Self::new("photoshop_in_use")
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
                Why::NotInFront => "document_not_in_front",
                Why::WindowClosed => "photoshop_window_closed",
                Why::NoFolder(_) => "export_invalid",
                Why::Busy => "photoshop_busy",
                Why::AutomationRefused => "automation_permission_required",
                Why::Expired => EXPIRED,
                Why::Stopped => "cancelled",
                Why::NotAvailable(_) | Why::Failed(_) => "photoshop_failed",
            },
            error: match why {
                Why::Failed(number) => number,
                Why::NotAvailable(number) | Why::NoFolder(number) => Some(number),
                _ => None,
            },
            message: None,
        }
    }
}

#[derive(Default)]
pub struct Documents {
    documents: Vec<Document>,
    more: bool,
}

struct Document {
    id: i32,
    name: String,
    front: bool,
}

pub enum Answer {
    Documents(Documents),
    Exported(PublishedPicture),
    /// The export was lost after it had committed.
    Uncertain,
    Refused(AppCommand, Refusal),
    /// The export ended like this, and the document that was in front inside
    /// Photoshop couldn't be brought back.
    OtherDocumentInFront(Box<Answer>),
}

impl Answer {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Documents(_) | Self::Exported(_) => "ok",
            Self::Uncertain => "uncertain",
            Self::Refused(_, refusal) => refusal.code,
            Self::OtherDocumentInFront(answer) => answer.code(),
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
            Self::Exported(PublishedPicture { path, picture }) => (
                json!({"result": {
                    "file": path.to_string_lossy(),
                    "width": picture.width,
                    "height": picture.height,
                    "bytes": picture.bytes,
                }}),
                false,
            ),
            Self::Uncertain => (
                json!({
                    "result": {"status": self.code()},
                    "effect_status": "effect_indeterminate",
                    "message": texts::MAY_BE_SAVED,
                }),
                false,
            ),
            Self::Refused(command, refusal) => {
                let mut reply = json!({"outcome": refusal.code});
                if let Some(sentence) = refusal
                    .message
                    .as_deref()
                    .or_else(|| texts::refusal(*command, refusal.code))
                {
                    reply["message"] = json!(sentence);
                }
                if let Some(number) = refusal.error {
                    reply["error"] = json!(number);
                }
                (reply, true)
            }
            Self::OtherDocumentInFront(answer) => {
                let (mut reply, refused) = answer.reply();
                let mut message = match reply["message"].as_str() {
                    Some(message) => format!("{message} "),
                    None => String::new(),
                };
                message.push_str(texts::OTHER_DOCUMENT_IN_FRONT);
                reply["message"] = json!(message);
                (reply, refused)
            }
        }
    }
}

/// What an export uses besides Photoshop itself.
#[derive(Clone)]
pub struct Surroundings {
    pub(crate) temporary: PathBuf,
    pub(crate) home: PathBuf,
    /// Holds one permit, so that one export runs at a time.
    pub(crate) turn: Arc<Semaphore>,
    /// Shared by all exports of this process.
    pub(crate) dialogs_before: DialogsBefore,
    /// The time an export has from its start, waiting for its turn included.
    pub(crate) time: Duration,
    /// Runs on the export's own thread at each of these moments.
    #[cfg(all(
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    ))]
    pub(crate) watch: Option<Arc<dyn Fn(Moment) + Send + Sync>>,
    /// Lets the pretend app's tests change free space without filling a disk.
    #[cfg(all(
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    ))]
    pub(crate) free_space: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
}

#[cfg(all(
    photoshop_export_reviewed,
    any(test, ability_fixtures, app_commands_test_support)
))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Moment {
    BeforeBlock,
    /// The copy is complete and synced. The last check comes next.
    Staged,
    GateTaken,
    Marked,
    /// Just before the picture is renamed to this.
    Renaming(String),
}

#[cfg(all(
    photoshop_export_reviewed,
    any(test, ability_fixtures, app_commands_test_support)
))]
impl Surroundings {
    fn reached(&self, moment: Moment) {
        if let Some(watch) = &self.watch {
            watch(moment);
        }
    }
}

impl Surroundings {
    fn has_enough_space(&self, folder: &PrivateFolder) -> bool {
        #[cfg(all(
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        ))]
        let free = self.free_space.as_ref().map(|measure| measure());
        #[cfg(not(all(
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        )))]
        let free = None;
        free.or_else(|| folder.available_space())
            .is_some_and(|bytes| bytes >= MIN_FREE_BYTES)
    }
}

/// List the open documents. `find` selects the running copy and must return by
/// the deadline it is given.
pub async fn documents<P: Photoshop>(
    context: Context,
    time: Duration,
    find: impl FnOnce(Instant) -> Result<P, RequestError> + Send + 'static,
) -> Answer {
    let deadline = deadline(&context, time);
    on_own_thread(
        AppCommand::PhotoshopDocuments,
        Arc::clone(&context.mark_right),
        move || list_documents(&context, deadline, find).map(Answer::Documents),
    )
    .await
}

/// Export one document once no other export is running.
pub async fn export<P: Photoshop>(
    context: Context,
    request: PhotoshopExport,
    surroundings: Surroundings,
    find: impl FnOnce(Instant) -> Result<P, RequestError> + Send + 'static,
) -> Answer {
    const COMMAND: AppCommand = AppCommand::PhotoshopExport;
    let deadline = deadline(&context, surroundings.time);
    let turn = match wait_for_turn(&context, &surroundings.turn, deadline).await {
        Ok(turn) => turn,
        Err(refusal) => return Answer::Refused(COMMAND, refusal),
    };
    on_own_thread(COMMAND, Arc::clone(&context.mark_right), move || {
        let mut not_put_back = false;
        let answer = save_picture(
            &context,
            &request,
            &surroundings,
            deadline,
            find,
            &mut not_put_back,
        );
        let answer = if not_put_back {
            let answer = answer.unwrap_or_else(|refusal| Answer::Refused(COMMAND, refusal));
            Ok(Answer::OtherDocumentInFront(Box::new(answer)))
        } else {
            answer
        };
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

/// Run `work` on a thread that the runtime does not join. Only the native Apple
/// Event writes hold back process exit, not the surrounding reads or file work.
///
/// If the thread is lost, or this future is dropped before it answers, the
/// thread can no longer commit.
async fn on_own_thread(
    command: AppCommand,
    right: Arc<MarkRight>,
    work: impl FnOnce() -> Result<Answer, Refusal> + Send + 'static,
) -> Answer {
    /// The future is dropped when the module ends or the worker panics.
    struct TakeAway(Arc<MarkRight>);
    impl Drop for TakeAway {
        fn drop(&mut self) {
            self.0.take_away();
        }
    }

    let right = TakeAway(right);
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
    match answer {
        Some(answer) => answer.unwrap_or_else(|refusal| Answer::Refused(command, refusal)),
        None if right.0.take_away() => Answer::Refused(command, Refusal::new(INTERNAL_ERROR)),
        None => Answer::Uncertain,
    }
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
            return turn.map_err(|_| Refusal::new(INTERNAL_ERROR));
        }
        () = tokio::time::sleep_until(deadline.into()) => return Err(waiting()),
    }
    Err(match context.check_live() {
        Err(EXPIRED) => waiting(),
        Err(code) => Refusal::new(code),
        Ok(()) => withdrawn(),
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
            Err(unanswered) => {
                let refusal = asking.unless_closed(id, unanswered);
                // Closed since the list was read. No later document takes its place.
                if refusal.code != DOCUMENT_NOT_OPEN {
                    return Err(refusal);
                }
            }
        }
    }
    Ok(Documents {
        documents,
        more: numbers.len() > MAX_LISTED,
    })
}

/// `not_put_back` becomes true if the person may now see another document in
/// front inside Photoshop than before.
fn save_picture<P: Photoshop>(
    context: &Context,
    request: &PhotoshopExport,
    surroundings: &Surroundings,
    deadline: Instant,
    find: impl FnOnce(Instant) -> Result<P, RequestError>,
    not_put_back: &mut bool,
) -> Result<Answer, Refusal> {
    let Surroundings {
        temporary,
        home,
        dialogs_before,
        ..
    } = surroundings;
    remove_leftovers(temporary, home, SystemTime::now());

    let mut asking = Asking::start(context, deadline, find)?;
    let (document, format) = (request.document(), request.format());
    let open = asking.ask(|app, time, before| app.document_numbers(time, before))?;
    if !open.contains(&document) {
        return Err(Refusal::new(DOCUMENT_NOT_OPEN));
    }
    let front = asking.ask(|app, time, before| app.current_document(time, before))?;
    // The person is working in the document in front. To change it in the middle
    // of a stroke or a shortcut would make that hit the wrong one.
    if front != Some(document) && asking.app.is_in_front() {
        return Err(Refusal::photoshop_in_use());
    }
    let depth = asking
        .export_depth(document)
        .map_err(|unanswered| asking.unless_closed(document, unanswered))?;
    let document_name;
    let source = match request.name() {
        Some(name) => NameSource::Requested(name),
        None => {
            document_name = asking
                .ask(|app, time, before| app.document_name(document, time, before))
                .map_err(|unanswered| asking.unless_closed(document, unanswered))?;
            NameSource::Document(&document_name)
        }
    };

    let kind = match format {
        PhotoshopFormat::Png => PictureKind::Png,
        PhotoshopFormat::Jpeg { .. } => PictureKind::Jpeg,
    };
    let folder =
        PrivateFolder::create(temporary, kind).map_err(|_| Refusal::temporary_disk(true))?;
    let ready = |before_changes| {
        folder
            .prove_writable()
            .map_err(|_| Refusal::temporary_disk(before_changes))
    };
    let space = |before_changes| {
        surroundings
            .has_enough_space(&folder)
            .then_some(())
            .ok_or_else(|| Refusal::temporary_disk(before_changes))
    };
    if let Err(refusal) = ready(true).and_then(|()| space(true)) {
        folder.remove();
        return Err(refusal);
    }
    let path = folder
        .target()
        .parent()
        .expect("the picture is in the folder");
    let mut may_be_writing = false;
    let exported = with_document_in_front(&mut asking, document, front, dialogs_before, |asking| {
        ready(false).map_err(Unanswered::not_sent)?;
        // A conversion could have happened while the front document was changing.
        let now = asking.export_depth(document)?;
        if now != depth {
            return Err(Unanswered::not_sent(Refusal::document_kind(now.detail())));
        }
        let current = asking.ask(|app, time, before| app.current_document(time, before))?;
        if current != Some(document) {
            return Err(Unanswered::not_sent(Why::NotInFront.into()));
        }
        space(false).map_err(Unanswered::not_sent)?;
        let exported =
            asking.ask(|app, time, before| app.export(document, format, path, time, before));
        may_be_writing = asking.silent.is_some();
        exported.map_err(|mut unanswered| {
            if unanswered.ended == Ended::TimedOut && unanswered.refusal.code == EXPIRED {
                unanswered.refusal.message = Some(texts::EXPORT_TIMED_OUT.to_owned());
            }
            unanswered
        })
    });
    let InFront { result, .. } = exported;
    *not_put_back = exported.not_put_back;
    if let Err(unanswered) = result {
        // Otherwise a later export removes the folder.
        if !may_be_writing {
            folder.remove();
        }
        return Err(asking.unless_closed(document, unanswered));
    }
    let staged = folder.take().map_err(Refusal::from).and_then(|picture| {
        let before_block = || {
            #[cfg(all(
                photoshop_export_reviewed,
                any(test, ability_fixtures, app_commands_test_support)
            ))]
            surroundings.reached(Moment::BeforeBlock);
            asking.check_stop()
        };
        picture.stage(home, || asking.check(), before_block)
    });
    // Only now, because removing the picture's name changes its file times, and
    // the copy compares those.
    folder.remove();
    let staged = staged?;

    #[cfg(all(
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    ))]
    surroundings.reached(Moment::Staged);

    let names = picture_file_names(source, format);
    #[cfg(all(
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    ))]
    let names = names.inspect(|name| surroundings.reached(Moment::Renaming(name.clone())));
    let published = staged.publish(names, || {
        asking.take_gate()?;
        #[cfg(all(
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        ))]
        surroundings.reached(Moment::GateTaken);
        asking.mark()?;
        #[cfg(all(
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        ))]
        surroundings.reached(Moment::Marked);
        Ok::<_, Refusal>(())
    })?;
    Ok(Answer::Exported(published))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportDepth {
    Eight,
    Sixteen,
}

impl ExportDepth {
    fn detail(self) -> &'static str {
        match self {
            Self::Eight => "This one has 8 bits per channel.",
            Self::Sixteen => "This one has 16 bits per channel.",
        }
    }
}

/// A request without a result.
pub(super) struct Unanswered {
    refusal: Refusal,
    pub(super) ended: Ended,
    /// Perhaps because the document isn't open.
    not_available: bool,
}

impl Unanswered {
    /// A reason of our own not to send the next request.
    pub(super) fn not_sent(refusal: Refusal) -> Self {
        Self {
            refusal,
            ended: Ended::NotSent,
            not_available: false,
        }
    }
}

impl From<Unanswered> for Refusal {
    fn from(unanswered: Unanswered) -> Self {
        unanswered.refusal
    }
}

/// The requests of one call to one copy of Photoshop.
pub(super) struct Asking<'a, P> {
    app: P,
    context: &'a Context,
    deadline: Instant,
    /// macOS had no decision when it was read, and nothing was sent since.
    undecided: bool,
    /// Why a request got no answer. Photoshop may still carry it out later, so
    /// this call sends nothing more.
    silent: Option<Why>,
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
            silent: None,
        })
    }

    pub(super) fn ask<T>(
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
        self.notice_silence(&result);
        result.map_err(|RequestError { why, ended }| {
            let refusal = match (why, stopped) {
                (Why::Stopped, Some(code)) => Refusal::new(code),
                (Why::Restarted, _) => why.into(),
                _ if person_may_be_asked && ended == Ended::TimedOut => self.after_silence(),
                _ => why.into(),
            };
            Unanswered {
                refusal,
                ended,
                not_available: matches!(why, Why::NotAvailable(_)),
            }
        })
    }

    fn export_depth(&mut self, document: i32) -> Result<ExportDepth, Unanswered> {
        let unreadable = |mut unanswered: Unanswered| {
            if unanswered.ended == Ended::Replied && unanswered.refusal.code == "photoshop_failed" {
                unanswered.refusal.message =
                    Some(texts::document_kind(texts::UNKNOWN_DOCUMENT_KIND));
            }
            unanswered
        };
        let mode = self
            .ask(|app, time, before| app.document_mode(document, time, before))
            .map_err(unreadable)?;
        let bits = self
            .ask(|app, time, before| app.document_bits_per_channel(document, time, before))
            .map_err(unreadable)?;
        let refuse = |detail| Unanswered::not_sent(Refusal::document_kind(detail));
        let depth = match &bits {
            b"Eigt" => Ok(ExportDepth::Eight),
            b"STen" => Ok(ExportDepth::Sixteen),
            b"One " => Err("This one has 1 bit per channel."),
            b"Tty2" => Err("This one has 32 bits per channel."),
            _ => return Err(refuse(texts::UNKNOWN_DOCUMENT_KIND)),
        };
        let detail = match &mode {
            b"e082" => return depth.map_err(refuse),
            b"e081" => "This one is grayscale.",
            b"e083" => "This one is CMYK.",
            b"e084" => "This one is Lab.",
            b"e085" => "This one is bitmap.",
            b"e086" => "This one is indexed color.",
            b"e087" => "This one is multichannel.",
            b"e088" => "This one is duotone.",
            _ => texts::UNKNOWN_DOCUMENT_KIND,
        };
        Err(refuse(detail))
    }

    fn notice_silence<T>(&mut self, result: &Result<T, RequestError>) {
        if let Err(RequestError {
            why,
            ended: Ended::TimedOut | Ended::SendFailed,
        }) = result
        {
            self.silent = Some(*why);
        }
    }

    /// Like `ask`, for putting something back that an export changed. The person
    /// gets their own state back whatever has become of the call.
    pub(super) fn put_back<T>(
        &mut self,
        deadline: Instant,
        request: impl FnOnce(&P, RequestTime) -> Result<T, RequestError>,
    ) -> Result<T, RequestError> {
        if let Some(why) = self.silent {
            return Err(RequestError {
                why,
                ended: Ended::NotSent,
            });
        }
        let time = RequestTime {
            deadline,
            person_may_be_asked: false,
        };
        let result = request(&self.app, time);
        self.notice_silence(&result);
        result
    }

    /// Why a request about `document` was refused. If Photoshop didn't have
    /// something, its list tells whether that was the document.
    fn unless_closed(&mut self, document: i32, unanswered: Unanswered) -> Refusal {
        if unanswered.not_available && self.silent.is_none() {
            let open = self.ask(|app, time, before| app.document_numbers(time, before));
            if open.is_ok_and(|open| !open.contains(&document)) {
                return Refusal::new(DOCUMENT_NOT_OPEN);
            }
        }
        unanswered.refusal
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

    /// Commit the call against a stop and a closed connection. If one of them
    /// was first, this refuses. Later ones no longer end the export.
    fn take_gate(&self) -> Result<(), Refusal> {
        self.check()?;
        let cutoff = self.deadline.into();
        let denied = |denied| {
            self.check().err().unwrap_or_else(|| match denied {
                MutationDenied::OrdinaryGrant | MutationDenied::Invocation => withdrawn(),
                MutationDenied::Desk | MutationDenied::Stopped => Refusal::new("cancelled"),
            })
        };
        let checked = Arc::clone(&self.context.terminal)
            .check_mutation(cutoff)
            .map_err(denied)?;
        // Those checks read files and can take a while.
        self.check_stop()?;
        checked.begin(cutoff).map_err(denied)
    }

    /// Mark the call as committed while the permission is held, in time and
    /// with the right to do so. After this, nothing ends the export.
    fn mark(&self) -> Result<(), Refusal> {
        let Context {
            guard,
            terminal,
            mark_right,
            ..
        } = self.context;
        loop {
            self.check_time()?;
            if !terminal.ordinary_grants_live() || guard.check_grant().is_err() {
                return Err(withdrawn());
            }
            let marked = guard.with_checked_grant(Duration::ZERO, |_| {
                self.check_time()?;
                if mark_right.mark(terminal.witness()) {
                    Ok(())
                } else {
                    Err(Refusal::new(INTERNAL_ERROR))
                }
            });
            match marked {
                Ok(marked) => return marked,
                // Another call is reading or changing permissions just now.
                Err(GuardRefusal::StoreUnavailable) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return Err(withdrawn()),
            }
        }
    }
}

fn withdrawn() -> Refusal {
    Refusal::new("withdrawn")
}

/// Remove what exports of an earlier run left behind more than an hour ago. A
/// thread of its own does it, so that a slow disk doesn't delay the caller.
#[cfg(all(
    photoshop_export_reviewed,
    any(test, ability_fixtures, app_commands_test_support, target_os = "macos")
))]
pub fn clean_up(temporary: PathBuf, home: PathBuf) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("photoshop-clean-up".to_owned())
        .spawn(move || remove_leftovers(&temporary, &home, SystemTime::now()))
}

#[cfg(all(target_os = "macos", photoshop_export_reviewed))]
pub use native::clean_up_at_start;
#[cfg(target_os = "macos")]
pub use native::{documents as native_documents, export as native_export};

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
    static DIALOGS_BEFORE: LazyLock<DialogsBefore> = LazyLock::new(DialogsBefore::default);

    pub async fn documents(context: Context) -> Answer {
        super::documents(context, DOCUMENTS_TIME, find).await
    }

    pub async fn export(context: Context, request: PhotoshopExport) -> Answer {
        let Some(home) = home() else {
            return Answer::Refused(AppCommand::PhotoshopExport, FileRefusal::NotSaved.into());
        };
        let surroundings = Surroundings {
            temporary: temporary_folder(),
            home,
            turn: Arc::clone(&TURN),
            dialogs_before: DIALOGS_BEFORE.clone(),
            time: EXPORT_TIME,
            #[cfg(all(
                photoshop_export_reviewed,
                any(test, ability_fixtures, app_commands_test_support)
            ))]
            watch: None,
            #[cfg(all(
                photoshop_export_reviewed,
                any(test, ability_fixtures, app_commands_test_support)
            ))]
            free_space: None,
        };
        super::export(context, request, surroundings, find).await
    }

    fn temporary_folder() -> PathBuf {
        #[cfg(feature = "desk-probe")]
        if let Some(temporary) = super::super::desk::temporary_folder() {
            return temporary;
        }
        std::env::temp_dir()
    }

    fn home() -> Option<PathBuf> {
        #[cfg(feature = "desk-probe")]
        if let Some(home) = super::super::desk::PICTURES_HOME.get() {
            return Some(home.clone());
        }
        std::env::var_os("HOME").map(PathBuf::from)
    }

    /// If this fails, the next export does the same.
    #[cfg(photoshop_export_reviewed)]
    pub fn clean_up_at_start() {
        if let Some(home) = std::env::var_os("HOME") {
            let _ = clean_up(std::env::temp_dir(), home.into());
        }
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
                    Reason::NotInFront => Why::NotInFront,
                    Reason::WindowClosed => Why::WindowClosed,
                    Reason::NotAvailable(number) => Why::NotAvailable(number),
                    Reason::NoFolder(number) => Why::NoFolder(number),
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
            .with_write_hold(|| {
                let hold = cerebellum_core::must_finish::PROCESS.try_hold()?;
                Some(Box::new(hold))
            })
        }
    }

    impl From<photoshop::Dialogs> for Dialogs {
        fn from(dialogs: photoshop::Dialogs) -> Self {
            match dialogs {
                photoshop::Dialogs::Always => Self::Always,
                photoshop::Dialogs::Errors => Self::Errors,
                photoshop::Dialogs::Never => Self::Never,
            }
        }
    }

    impl From<Dialogs> for photoshop::Dialogs {
        fn from(dialogs: Dialogs) -> Self {
            match dialogs {
                Dialogs::Always => Self::Always,
                Dialogs::Errors => Self::Errors,
                Dialogs::Never => Self::Never,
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

        fn document_mode(
            &self,
            document: i32,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<[u8; 4], RequestError> {
            Ok(self.document_mode(document, time.into(), before)?)
        }

        fn document_bits_per_channel(
            &self,
            document: i32,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<[u8; 4], RequestError> {
            Ok(self.document_bits_per_channel(document, time.into(), before)?)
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

        fn dialogs(
            &self,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<Dialogs, RequestError> {
            Ok(self.dialogs(time.into(), before)?.into())
        }

        fn set_dialogs(
            &self,
            dialogs: Dialogs,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<(), RequestError> {
            Ok(self.set_dialogs(dialogs.into(), time.into(), before)?)
        }

        fn set_current_document(
            &self,
            document: i32,
            time: RequestTime,
            before: impl FnOnce() -> bool,
        ) -> Result<(), RequestError> {
            Ok(self.set_current_document(document, time.into(), before)?)
        }

        fn is_in_front(&self) -> bool {
            cerebellum_macos::frontmost_process_id() == Some(self.pid())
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

#[cfg(test)]
mod tests {
    use cerebellum_ability::package::{parse_builtin, PHOTOSHOP_EXPORT};

    use super::{super::file::Picture, *};

    #[test]
    fn an_export_answers_with_a_whole_picture_or_only_as_uncertain() {
        let manifest = crate::ability::host_builtin(PHOTOSHOP_EXPORT)
            .unwrap()
            .manifest;
        let package = parse_builtin(manifest).unwrap();
        let schema = package.operation_schemas("export").unwrap().output();
        let saved = Answer::Exported(PublishedPicture {
            path: "/Users/person/Pictures/Alfonso/cover.png".into(),
            picture: Picture {
                width: 3,
                height: 2,
                bytes: 200 * 1024 * 1024,
            },
        });
        let left = Answer::OtherDocumentInFront(Box::new(Answer::Uncertain));
        for answer in [saved, Answer::Uncertain, left] {
            // Listing every kind of answer makes a new one show up here.
            let members: &[&str] = match answer {
                Answer::Exported(_) => &["bytes", "file", "height", "width"],
                Answer::Uncertain | Answer::OtherDocumentInFront(_) => &["status"],
                Answer::Documents(_) | Answer::Refused(..) => unreachable!(),
            };
            let (reply, refused) = answer.reply();
            assert!(!refused);
            schema.validate(&reply["result"], None).unwrap();
            let mut found: Vec<_> = reply["result"].as_object().unwrap().keys().collect();
            found.sort();
            assert_eq!(found, members);
        }
    }

    #[test]
    fn the_right_to_mark_is_used_or_taken_away_but_never_both() {
        for _ in 0..200 {
            let (right, witness) = (MarkRight::default(), DispatchWitness::armed());
            let (marked, taken) = std::thread::scope(|scope| {
                let mark = scope.spawn(|| right.mark(&witness));
                let taken = right.take_away();
                (mark.join().unwrap(), taken)
            });
            assert_ne!(marked, taken);
            assert_eq!(witness.committed(), marked);
            assert_eq!(right.is_taken_away(), taken);
            // Neither can be repeated, and giving up twice changes nothing.
            assert!(!right.mark(&witness));
            assert_eq!(right.take_away(), taken);
        }
    }
}
