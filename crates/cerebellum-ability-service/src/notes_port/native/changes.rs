use std::time::Duration;

use cerebellum_ability::notes::{DeskError, EditPlan, NotesDesk, Position, Shown, TextRange};
use cerebellum_macos::{apple_notes::FieldElement, ax_budget::AxCallBudget};

use super::*;
use crate::{
    ability_helper::change_turn::ChangeStop,
    notes_port::turns::{refused, ChangeDesk, Job, NotesTurns},
};

pub(crate) fn turns() -> Result<Arc<NotesTurns>, Refusal> {
    if !MODULE_CAN_SEND {
        return Err(Refusal::SourceFailed);
    }
    native_turns()
}

fn native_turns() -> Result<Arc<NotesTurns>, Refusal> {
    static TURNS: OnceLock<Arc<NotesTurns>> = OnceLock::new();
    let source = source()?;
    Ok(TURNS
        .get_or_init(|| {
            Arc::new(NotesTurns::new(move |job| {
                let runtime = Handle::try_current().map_err(|_| refused("internal_error"))?;
                source
                    .worker
                    .submit(move |question, pause| {
                        if pause.holds(Instant::now()) {
                            job.refuse(refused("notes_unresponsive"));
                            return;
                        }
                        if job.stopped() {
                            job.refuse(ChangeStop::Cancelled);
                            return;
                        }
                        let end = job.last_start();
                        if Instant::now() >= end {
                            job.refuse(ChangeStop::Expired);
                            return;
                        }
                        let process = match NotesProcess::running_or_start_hidden(end) {
                            Ok(process) => process.without_question(),
                            Err(error) => {
                                job.refuse(map_error(error));
                                return;
                            }
                        };
                        let session = authorized(&job, process, question, runtime);
                        match session {
                            Ok(session) => job.run(&mut NativeChange(session, false), pause),
                            Err(stop) => {
                                if stop == refused("notes_unresponsive") {
                                    pause.begin(Instant::now());
                                }
                                job.refuse(stop);
                            }
                        }
                    })
                    .map_err(map_refusal)
            }))
        })
        .clone())
}

#[cfg(feature = "desk-probe")]
mod probe;
#[cfg(feature = "desk-probe")]
pub(crate) use probe::change_for_probe;

fn authorized(
    job: &Job,
    process: NotesProcess,
    question: &mut Question,
    runtime: Handle,
) -> Result<NativeSession<'static>, ChangeStop> {
    if job.stopped() {
        return Err(ChangeStop::Cancelled);
    }
    let mut permission = if question.is_pending() {
        -1744
    } else {
        process.automation_status(false).map_err(map_error)?
    };
    if permission == -1744 && !job.stopped() {
        let answer_by = job.last_start() - Duration::from_millis(100);
        if Instant::now() >= answer_by || !runtime.block_on(question.ask_and_wait(answer_by)) {
            return Err(refused("permission_missing"));
        }
        permission = process.automation_status(false).map_err(map_error)?;
    }
    if job.stopped() {
        return Err(ChangeStop::Cancelled);
    }
    match permission {
        0 => (),
        -1743 | -1744 => return Err(refused("permission_missing")),
        _ => return Err(refused("item_unverifiable")),
    }
    Ok(NativeSession {
        runtime,
        // After sending a write, read back its effect even if the call stopped.
        stopped: &|| false,
        process,
        words: NotesWords::read().map_err(map_error)?,
    })
}

struct NativeChange(NativeSession<'static>, bool);

impl NativeChange {
    fn desk(&self) -> NativeDesk<'_> {
        NativeDesk::writer(&self.0.process, &self.0.words)
    }
}

impl NotesDesk for NativeChange {
    type Element = FieldElement;

    fn selection(&mut self, end: Instant) -> Result<Vec<String>, DeskError> {
        if self.1 {
            Err(DeskError::Unanswered)
        } else {
            self.desk().selection(end)
        }
    }
    fn select(&mut self, ids: &[String], end: Instant) -> Result<(), DeskError> {
        self.desk().select(ids, end)
    }
    fn plaintext(&mut self, id: &str, end: Instant) -> Result<String, DeskError> {
        self.desk().plaintext(id, end)
    }
    fn position(&mut self, end: Instant) -> Result<Option<Position<FieldElement>>, DeskError> {
        self.desk().position(end)
    }
    fn shown(&mut self, end: Instant) -> Result<Option<Shown<FieldElement>>, DeskError> {
        self.desk().shown(end)
    }
    fn front_idle(&mut self) -> Result<Option<Duration>, DeskError> {
        self.desk().front_idle()
    }
    fn set_range(
        &mut self,
        element: &FieldElement,
        range: TextRange,
        end: Instant,
    ) -> Result<(), DeskError> {
        self.desk().set_range(element, range, end)
    }
    fn write_once(
        &mut self,
        element: &FieldElement,
        plan: &EditPlan,
        end: Instant,
        issued: impl FnOnce(),
    ) -> Result<(), DeskError> {
        let result = self.desk().write_once(element, plan, end, issued);
        self.1 = result == Err(DeskError::Unanswered);
        result
    }
}

impl ChangeDesk for NativeChange {
    type FieldTurn = (AxCallBudget, tokio::sync::MutexGuard<'static, ()>);

    fn folders(&mut self, end: Instant) -> Result<Vec<Folder>, ChangeStop> {
        self.0.folders(end).map_err(map_refusal)
    }

    fn container(&mut self, id: &str, end: Instant) -> Result<Option<String>, ChangeStop> {
        self.0.container(id, end).map_err(map_refusal)
    }

    fn locked(&mut self, id: &str, end: Instant) -> Result<bool, ChangeStop> {
        self.0.locked(id, end).map_err(map_refusal)
    }

    fn facts(&mut self, id: &str, end: Instant) -> Result<NoteSummary, ChangeStop> {
        self.0.facts(id, end).map_err(map_refusal)
    }

    fn text(&mut self, id: &str, end: Instant) -> Result<String, ChangeStop> {
        self.0.text(id, end).map_err(map_refusal)
    }

    fn field_permission(&self) -> Result<(), ChangeStop> {
        field_permission()
    }

    fn field_turn(&mut self, end: Instant) -> Result<Self::FieldTurn, ChangeStop> {
        field_permission()?;
        let queue_by = end.min(Instant::now() + Duration::from_secs(1));
        let turn = self
            .0
            .runtime
            .block_on(try_notes_field_turn(queue_by.into()))
            .ok_or_else(|| refused("notes_in_use"))?;
        field_permission()?;
        let budget = cerebellum_macos::ax_budget::bound_messages_until(end);
        if !self.0.process.has_window(end).map_err(map_error)? {
            if !matches!(self.desk().front_idle(), Ok(None)) {
                return Err(refused("notes_in_use"));
            }
            self.0
                .process
                .ensure_window(end)
                .map_err(|error| match error {
                    NotesError::Unanswered => refused("notes_unresponsive"),
                    _ => refused("note_not_shown"),
                })?;
        }
        Ok((budget, turn))
    }

    fn make(
        &mut self,
        folder: &str,
        title: &str,
        body: &str,
        end: Instant,
        issued: impl FnOnce(),
    ) -> Result<String, ChangeStop> {
        let text = if body.is_empty() {
            title.to_owned()
        } else {
            format!("{title}\n{body}")
        };
        let _hold = cerebellum_core::must_finish::PROCESS
            .try_hold()
            .ok_or(ChangeStop::Cancelled)?;
        self.0
            .process
            .make_note_on_issue(folder, &text, end, issued)
            .map_err(map_error)
    }

    fn delete(&mut self, id: &str, end: Instant, issued: impl FnOnce()) -> Result<(), ChangeStop> {
        let _hold = cerebellum_core::must_finish::PROCESS
            .try_hold()
            .ok_or(ChangeStop::Cancelled)?;
        self.0
            .process
            .delete_note_on_issue(id, end, issued)
            .map_err(map_error)
    }

    fn deleted(&mut self, id: &str, end: Instant) -> Result<bool, ChangeStop> {
        let end = end.min(Instant::now() + Duration::from_secs(3));
        let folder = match self.0.process.note_container(id, end) {
            Ok(None) | Err(NotesError::Reply(-1728)) => return Ok(true),
            Ok(Some(Container::Folder(folder))) => folder,
            Ok(_) => return Ok(false),
            Err(error) => return Err(map_error(error)),
        };
        for account in self.0.process.accounts(end).map_err(map_error)? {
            let root = Container::Account(account.id);
            if self
                .0
                .process
                .folders(Some(&root), end)
                .map_err(map_error)?
                .iter()
                .any(|entry| {
                    entry.id == folder
                        && entry.container.as_ref() == Some(&root)
                        && self.0.words.is_recently_deleted(&entry.name)
                })
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn unanswered(&self) -> bool {
        self.1 || self.0.process.event_unanswered()
    }
}

fn field_permission() -> Result<(), ChangeStop> {
    match field_unavailable() {
        Some(NoteTicksReason::ScreenLocked) => Err(refused("screen_locked")),
        Some(NoteTicksReason::NoControlPermission) => {
            Err(refused("accessibility_permission_unavailable"))
        }
        Some(_) => Err(refused("note_not_shown")),
        None => Ok(()),
    }
}

fn map_error(error: NotesError) -> ChangeStop {
    map_refusal(failed(error))
}

fn map_refusal(error: Refusal) -> ChangeStop {
    match error {
        Refusal::NotesUnresponsive => refused("notes_unresponsive"),
        Refusal::NotesPermission => refused("permission_missing"),
        Refusal::ItemNotFound => refused("item_not_found"),
        Refusal::ScopeStale => refused("place_unavailable"),
        Refusal::SourceTimeout => ChangeStop::Expired,
        _ => refused("item_unverifiable"),
    }
}
