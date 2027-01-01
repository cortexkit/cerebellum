use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use cerebellum_ability::{
    ids::validate_id,
    items::{NoteSummary, NoteTicksReason},
    notes::{read_field_until, DeskError, Field, NotesDesk},
    Token,
};
use cerebellum_desktop::computer_capability::try_notes_field_turn;
use cerebellum_macos::apple_notes::{
    Container, NoteFacts, NotesError, NotesProcess, NotesWords, MODULE_CAN_SEND,
};
use tokio::runtime::Handle;

use crate::{
    ability::{
        serving::{ReadOperation, ReadReply, ReadRequest, ReadResult},
        Refusal,
    },
    ability_source::Source,
    mail_address::{
        automation,
        permission::{MailPermission, Question},
        State,
    },
};

use super::{
    desk::NativeDesk,
    read::{self, Flag, Folder, Session},
    worker::{Failure, Worker},
};

#[cfg(organizer_changes_reviewed)]
mod changes;
#[cfg(all(organizer_changes_reviewed, feature = "desk-probe"))]
pub(crate) use changes::change_for_probe;
#[cfg(organizer_changes_reviewed)]
pub(crate) use changes::turns as change_turns;

pub(crate) struct NotesSource {
    worker: Worker<Question>,
    question: Arc<automation::Question>,
}

pub(crate) fn source() -> Result<Arc<NotesSource>, Refusal> {
    static SOURCE: OnceLock<Result<Arc<NotesSource>, Refusal>> = OnceLock::new();
    SOURCE
        .get_or_init(|| {
            let question = Question::for_store(Arc::new(Permission), "notes-permission");
            let state = question.state();
            Worker::start(question).map(|worker| {
                Arc::new(NotesSource {
                    worker,
                    question: state,
                })
            })
        })
        .clone()
}

/// Whether macOS is asking the person right now. It never asks by itself.
pub(crate) fn question_state() -> Result<Arc<automation::Question>, Refusal> {
    source().map(|source| Arc::clone(&source.question))
}

struct Permission;

impl MailPermission for Permission {
    fn state(&self) -> State {
        let process = NotesProcess::running(Instant::now() + Duration::from_secs(2));
        match process.and_then(|process| process.automation_status(false)) {
            Ok(0) => State::Ready,
            Ok(-1743) => State::Refused,
            Ok(-1744) => State::NotAskedYet,
            Ok(-600) | Err(NotesError::NotRunning) => State::NotRunning,
            _ => State::Unknown,
        }
    }

    fn ask(&self) {
        if let Ok(process) = NotesProcess::running(Instant::now() + Duration::from_secs(2)) {
            let _ = process.automation_status(true);
        }
    }
}

impl Source for NotesSource {
    type Request = (ReadRequest, Instant);
    type Reply = Option<ReadReply>;
    type Status = ();
    type Error = Refusal;

    fn request(&self, (request, end): Self::Request) -> ReadResult {
        if !MODULE_CAN_SEND {
            return Err(Refusal::SourceFailed);
        }
        let runtime = Handle::try_current().map_err(|_| Refusal::SourceFailed)?;
        self.worker.run(move |question| {
            let ReadRequest {
                operation, gate, ..
            } = request;
            if matches!(operation, ReadOperation::Preflight) {
                return Err(Refusal::SourceFailed.into());
            }
            if gate.stopped() {
                return Ok(None);
            }
            if Instant::now() >= end {
                return Err(Refusal::NotesUnresponsive.into());
            }
            let process = NotesProcess::running_or_start_hidden(end)
                .map_err(failed)?
                .without_question();
            let may_ask = match &operation {
                ReadOperation::OfferChoices { request, .. }
                | ReadOperation::OfferReady(request) => request.allows_setup(),
                ReadOperation::Call { .. } => true,
                ReadOperation::Preflight => false,
                #[cfg(any(test, ability_fixtures))]
                ReadOperation::Setup | ReadOperation::Choices { .. } => false,
            };
            if gate.stopped() {
                return Ok(None);
            }
            // Rechecking folder choices after approval must not prompt again,
            // or send an event while the earlier question is still open.
            let mut permission = if question.is_pending() {
                -1744
            } else {
                process.automation_status(false).map_err(failed)?
            };
            if permission == -1744 && may_ask && !gate.stopped() {
                // Leave time to return the permission error if the person
                // hasn't answered before the source's turn ends.
                let answer_by = end - Duration::from_millis(100);
                if Instant::now() >= answer_by
                    || !runtime.block_on(question.ask_and_wait(answer_by))
                {
                    return Err(Refusal::NotesPermission.into());
                }
                permission = process.automation_status(false).map_err(failed)?;
            }
            if gate.stopped() {
                return Ok(None);
            }
            match permission {
                0 => (),
                -1743 | -1744 => return Err(Refusal::NotesPermission.into()),
                _ => return Err(Refusal::SourceFailed.into()),
            }
            let mut session = NativeSession {
                runtime,
                stopped: &|| gate.stopped(),
                process,
                words: NotesWords::read().map_err(failed)?,
            };
            let result = match operation {
                ReadOperation::OfferChoices { .. } => session
                    .folders(end)
                    .map(|folders| Some(ReadReply::OfferChoices(read::choices(folders)))),
                ReadOperation::OfferReady(_) => Ok(Some(ReadReply::OfferReady)),
                ReadOperation::Preflight => Err(Refusal::SourceFailed),
                ReadOperation::Call { op, args, scope } => {
                    read::read(&mut session, &op, &args, &scope, end, || gate.stopped())
                        .map(|value| value.map(ReadReply::Wire))
                }
                #[cfg(any(test, ability_fixtures))]
                ReadOperation::Setup | ReadOperation::Choices { .. } => Err(Refusal::SourceFailed),
            };
            if session.process.event_unanswered() {
                return Err(Failure::Unanswered);
            }
            if gate.stopped() {
                Ok(None)
            } else {
                result.map_err(Failure::from)
            }
        })
    }

    fn status(&self, _tokens: &'static [Token]) -> Result<(), Refusal> {
        Ok(())
    }
}

struct NativeSession<'a> {
    runtime: Handle,
    stopped: &'a dyn Fn() -> bool,
    process: NotesProcess,
    words: NotesWords,
}

impl NativeSession<'_> {
    fn current(&self, end: Instant) -> Result<(), Refusal> {
        if (self.stopped)() || Instant::now() >= end {
            Err(Refusal::SourceTimeout)
        } else {
            Ok(())
        }
    }
}

impl Session for NativeSession<'_> {
    fn folders(&mut self, end: Instant) -> Result<Vec<Folder>, Refusal> {
        self.current(end)?;
        let accounts = self.process.accounts(end).map_err(failed)?;
        let mut result = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for account in accounts {
            let root = Container::Account(account.id.clone());
            self.current(end)?;
            let roots = self.process.folders(Some(&root), end).map_err(failed)?;
            let mut rows = roots
                .into_iter()
                .rev()
                .map(|folder| (folder, root.clone(), account.name.clone()))
                .collect::<Vec<_>>();
            while let Some((folder, parent, detail)) = rows.pop() {
                self.current(end)?;
                // A folder reached through a different parent might be moving.
                // Do not infer the owning account from the request.
                if folder.container.as_ref() != Some(&parent)
                    || folder.account.as_deref() != Some(&account.id)
                {
                    continue;
                }
                if !seen.insert(folder.id.clone()) {
                    return Err(Refusal::SourceFailed);
                }
                if parent == root && self.words.is_recently_deleted(&folder.name) {
                    continue;
                }
                let id = format!(
                    "notes1.{}.{}",
                    URL_SAFE_NO_PAD.encode(&account.id),
                    URL_SAFE_NO_PAD.encode(&folder.id)
                );
                if validate_id("folder", &id).is_err() {
                    continue;
                }
                let container = Container::Folder(folder.id.clone());
                let path = format!("{detail} › {}", folder.name);
                result.push(Folder {
                    id,
                    raw_id: folder.id,
                    title: folder.name,
                    account: account.name.clone(),
                    #[cfg(organizer_changes_reviewed)]
                    account_id: account.id.clone(),
                    picker_detail: detail,
                    shared: folder.shared,
                });
                rows.extend(
                    self.process
                        .folders(Some(&container), end)
                        .map_err(failed)?
                        .into_iter()
                        .rev()
                        .map(|child| (child, container.clone(), path.clone())),
                );
            }
        }
        Ok(result)
    }

    fn container(&mut self, id: &str, end: Instant) -> Result<Option<String>, Refusal> {
        self.current(end)?;
        Ok(
            match self.process.note_container(id, end).map_err(failed)? {
                Some(Container::Folder(id)) => Some(id),
                _ => None,
            },
        )
    }

    fn locked(&mut self, id: &str, end: Instant) -> Result<bool, Refusal> {
        self.current(end)?;
        self.process.password_protected(id, end).map_err(failed)
    }

    fn facts(&mut self, id: &str, end: Instant) -> Result<NoteSummary, Refusal> {
        self.current(end)?;
        self.process
            .note_facts(id, end)
            .map(summary)
            .map_err(failed)
    }

    fn text(&mut self, id: &str, end: Instant) -> Result<String, Refusal> {
        self.current(end)?;
        self.process.plaintext(id, end).map_err(failed)
    }

    fn field(
        &mut self,
        id: &str,
        plaintext: &str,
        end: Instant,
    ) -> Result<Result<Field, NoteTicksReason>, Refusal> {
        self.current(end)?;
        let start = Instant::now();
        // The last container and lock checks don't share the field's budget.
        let cutoff = end.min(start + Duration::from_secs(3));
        if let Some(reason) = field_unavailable() {
            return Ok(Err(reason));
        }
        let turn = self.runtime.block_on(try_notes_field_turn(
            cutoff.min(start + Duration::from_secs(1)).into(),
        ));
        let Some(_turn) = turn else {
            return Ok(Err(NoteTicksReason::ComputerUseBusy));
        };
        self.current(end)?;
        if let Some(reason) = field_unavailable() {
            return Ok(Err(reason));
        }
        let _budget = cerebellum_macos::ax_budget::bound_messages_until(cutoff);
        let mut desk = NativeDesk::reader(&self.process, &self.words);
        let can_reopen = matches!(desk.front_idle(), Ok(None));
        if !self.process.has_window(cutoff).unwrap_or(false) && !can_reopen {
            return Ok(Err(
                field_unavailable().unwrap_or(NoteTicksReason::NotesInUse)
            ));
        }
        if self.process.ensure_window(cutoff).is_err() {
            return Ok(Err(field_unavailable().unwrap_or(NoteTicksReason::NotShown)));
        }
        let field = match read_field_until(&mut desk, id, plaintext, cutoff) {
            Ok(field) => Ok(field),
            Err(DeskError::NotesInUse) => Err(NoteTicksReason::NotesInUse),
            Err(DeskError::Locked) => return Err(Refusal::ItemNotFound),
            Err(_) => Err(field_unavailable().unwrap_or(NoteTicksReason::NotShown)),
        };
        Ok(field)
    }

    fn flags(&mut self, folder: &str, end: Instant) -> Result<Vec<Flag>, Refusal> {
        self.current(end)?;
        self.process
            .scoped_note_flags(folder, end)
            .map(|flags| {
                flags.into_iter().map(|flag| Flag {
            id: flag.id,
            direct_member: matches!(flag.container, Some(Container::Folder(id)) if id == folder),
            locked: flag.password_protected,
        }).collect()
            })
            .map_err(failed)
    }

    fn summaries(&mut self, folder: &str, end: Instant) -> Result<Vec<NoteSummary>, Refusal> {
        self.current(end)?;
        self.process
            .unlocked_facts(folder, end)
            .map(|facts| facts.into_iter().map(summary).collect())
            .map_err(failed)
    }

    fn texts(&mut self, folder: &str, end: Instant) -> Result<Vec<(String, String)>, Refusal> {
        self.current(end)?;
        self.process
            .unlocked_plaintexts(folder, end)
            .map_err(failed)
    }
}

/// The whole reading path against the real Notes, for the check on a test Mac.
/// `picks` are the ids that the picker gives.
#[cfg(feature = "desk-probe")]
pub fn read_for_probe(
    op: &str,
    args: serde_json::Value,
    picks: &[&str],
) -> Result<serde_json::Value, String> {
    let args = cerebellum_ability::validate_args(Token::Notes, op, &args)
        .map_err(|_| "the check's own arguments")?;
    let scope = serde_json::json!({ Token::Notes.info().scope_key: picks });
    let scope = cerebellum_ability::validate_scope(Token::Notes, &scope)
        .map_err(|_| "the check's own picks")?;
    probe(|session, end| read::read(session, op, &args, &scope, end, || false))?
        .ok_or_else(|| "stopped".into())
}

/// The id, the name and the account's line of every folder that the picker offers.
#[cfg(feature = "desk-probe")]
pub fn choices_for_probe() -> Result<Vec<(String, String, String)>, String> {
    let choices = probe(|session, end| session.folders(end).map(read::choices))?;
    Ok(choices
        .into_iter()
        .map(|choice| (choice.id, choice.label, choice.detail.unwrap_or_default()))
        .collect())
}

#[cfg(feature = "desk-probe")]
fn probe<T>(
    work: impl FnOnce(&mut NativeSession<'_>, Instant) -> Result<T, Refusal>,
) -> Result<T, String> {
    let runtime = tokio::runtime::Runtime::new().map_err(|_| "no runtime")?;
    let end = Instant::now() + Duration::from_secs(10);
    let process = NotesProcess::running_or_start_hidden(end).map_err(|e| format!("{e:?}"))?;
    let mut session = NativeSession {
        runtime: runtime.handle().clone(),
        stopped: &|| false,
        process: process.without_question(),
        words: NotesWords::read().map_err(|e| format!("{e:?}"))?,
    };
    work(&mut session, end).map_err(|refusal| format!("{refusal:?}"))
}

pub(super) fn field_unavailable() -> Option<NoteTicksReason> {
    if cerebellum_macos::screen_is_locked() != Some(false) {
        Some(NoteTicksReason::ScreenLocked)
    } else if !cerebellum_macos::accessibility_is_permitted() {
        Some(NoteTicksReason::NoControlPermission)
    } else {
        None
    }
}

fn summary(facts: NoteFacts) -> NoteSummary {
    NoteSummary {
        id: facts.id,
        title: Some(facts.name),
        created_ms: facts.created_unix_seconds.checked_mul(1000),
        changed_ms: facts.modified_unix_seconds.checked_mul(1000),
        shared: facts.shared,
        ..Default::default()
    }
}

fn failed(error: NotesError) -> Refusal {
    match error {
        NotesError::Locked | NotesError::Reply(-1728) => Refusal::ItemNotFound,
        NotesError::Send(-1743 | -1744) | NotesError::Reply(-1743 | -1744) => {
            Refusal::NotesPermission
        }
        NotesError::Unanswered => Refusal::NotesUnresponsive,
        _ => Refusal::SourceFailed,
    }
}
