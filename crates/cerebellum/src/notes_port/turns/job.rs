use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

use cerebellum_ability::{
    changes::{self, target::*, Change, ChangeData, Operation},
    helper_server::pim_changes::{
        InspectedSubject, Inspection, ItemValues, NoteListItem, NoteValues, PlaceDisplay, Text,
    },
    ids::validate_id,
    items::NoteSummary,
    notes::{self, revision, DeskError, EditPlan, Field, NotesDesk, PlanError},
};

use crate::mail_address::pause::Pause;

use super::{super::read::Folder, *};

mod values;

type Result<T> = std::result::Result<T, ChangeStop>;

pub(in crate::notes_port) trait ChangeDesk: NotesDesk {
    type FieldTurn;

    fn folders(&mut self, end: Instant) -> Result<Vec<Folder>>;
    fn container(&mut self, id: &str, end: Instant) -> Result<Option<String>>;
    fn locked(&mut self, id: &str, end: Instant) -> Result<bool>;
    fn facts(&mut self, id: &str, end: Instant) -> Result<NoteSummary>;
    fn text(&mut self, id: &str, end: Instant) -> Result<String>;
    /// What keeps this computer from reading a note's lists and ticks.
    fn field_permission(&self) -> Result<()>;
    fn field_turn(&mut self, end: Instant) -> Result<Self::FieldTurn>;
    fn make(
        &mut self,
        folder: &str,
        title: &str,
        body: &str,
        end: Instant,
        issued: impl FnOnce(),
    ) -> Result<String>;
    fn delete(&mut self, id: &str, end: Instant, issued: impl FnOnce()) -> Result<()>;
    fn deleted(&mut self, id: &str, end: Instant) -> Result<bool>;
    fn unanswered(&self) -> bool;
}

pub(in crate::notes_port) struct Job {
    request: ChangeRequest,
    deadline: ChangeDeadline,
    gate: Arc<dyn AbilityCall>,
    inspected: Option<oneshot::Sender<InspectionReply>>,
    first: Option<Box<Inspection>>,
    final_turn: Option<FinalTurn>,
}

pub(super) fn decode(request: &ChangeRequest) -> Result<Change> {
    let input = serde_json::to_vec(&request.input).map_err(|_| refused("internal_error"))?;
    if request.token != cerebellum_ability::Token::Notes {
        return Err(refused("internal_error"));
    }
    changes::decode("@cortexkit/ability-notes", &request.op, &input)
        .map_err(|_| refused("internal_error"))
}

pub(in crate::notes_port) fn refused(code: &'static str) -> ChangeStop {
    ChangeStop::SourceRefused(code)
}

impl Job {
    pub(super) fn new(
        request: ChangeRequest,
        deadline: ChangeDeadline,
        gate: Arc<dyn AbilityCall>,
        inspected: oneshot::Sender<InspectionReply>,
        final_turn: Option<FinalTurn>,
    ) -> Self {
        Self {
            request,
            deadline,
            gate,
            inspected: Some(inspected),
            first: None,
            final_turn,
        }
    }

    pub(in crate::notes_port) fn stopped(&self) -> bool {
        self.gate.stopped()
            || self
                .inspected
                .as_ref()
                .is_some_and(oneshot::Sender::is_closed)
    }

    pub(in crate::notes_port) fn last_start(&self) -> Instant {
        self.deadline.last_start().into_std()
    }

    pub(in crate::notes_port) fn refuse(mut self, stop: ChangeStop) {
        if let Some(inspected) = self.inspected.take() {
            let _ = inspected.send(Err(stop));
        }
    }

    pub(in crate::notes_port) fn run(mut self, desk: &mut impl ChangeDesk, pause: &mut Pause) {
        if pause.holds(Instant::now()) {
            self.refuse(unavailable());
            return;
        }
        let mut outcome = self.work(desk);
        if desk.unanswered() {
            pause.begin(Instant::now());
            if outcome.is_err() {
                outcome = Err(unavailable());
            }
        } else {
            pause.answered();
        }
        if let Some(inspected) = self.inspected.take() {
            let result = if desk.unanswered() {
                Err(unavailable())
            } else {
                outcome
                    .as_ref()
                    .map_err(|error| *error)
                    .and_then(|_| self.check(self.last_start()))
                    .and_then(|_| self.first.take().ok_or_else(unavailable))
            };
            let _ = inspected.send(result);
        }
        if let Some(final_turn) = self.final_turn.take() {
            let _ = final_turn
                .outcome
                .send(outcome.and_then(|outcome| outcome.ok_or_else(unavailable)));
        }
    }

    fn check(&self, end: Instant) -> Result<()> {
        if self.stopped() {
            Err(ChangeStop::Cancelled)
        } else if Instant::now() >= end {
            Err(ChangeStop::Expired)
        } else {
            Ok(())
        }
    }

    fn report(&mut self, inspection: Inspection) -> Result<()> {
        self.check(self.last_start())?;
        if self.final_turn.is_none() {
            self.first = Some(Box::new(inspection));
            return Ok(());
        }
        self.inspected
            .take()
            .ok_or_else(unavailable)?
            .send(Ok(Box::new(inspection)))
            .map_err(|_| ChangeStop::Cancelled)
    }

    fn permit(&mut self, end: Instant) -> Result<Registered<Delivery>> {
        self.check(end)?;
        let turn = self.final_turn.as_mut().ok_or_else(unavailable)?;
        turn.ready
            .take()
            .ok_or_else(unavailable)?
            .send(())
            .map_err(|_| ChangeStop::Cancelled)?;
        turn.permit
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => ChangeStop::Expired,
                mpsc::RecvTimeoutError::Disconnected => ChangeStop::Cancelled,
            })
    }

    fn work(&mut self, desk: &mut impl ChangeDesk) -> Result<Option<ApplyOutcome>> {
        let change = decode(&self.request)?;
        let end = self.last_start();
        self.check(end)?;
        let (folder, unique) = self.folder(desk, &change, end)?;
        match change.data() {
            ChangeData::Notes(fields) => {
                let title = fields
                    .title
                    .as_deref()
                    .ok_or_else(|| refused("internal_error"))?;
                self.report(inspection(
                    &folder,
                    unique,
                    folder_sharing(&folder),
                    InspectedSubject::Create {
                        destination: Destination::Notes,
                    },
                ))?;
                if self.final_turn.is_none() {
                    return Ok(None);
                }
                if self.folder(desk, &change, end)? != (folder.clone(), unique) {
                    return Err(refused("item_changed"));
                }
                let mut permit = self.permit(end)?;
                if Instant::now() >= end {
                    return Err(ChangeStop::Expired);
                }
                let call_end = self.deadline.call_end().into_std();
                let body = fields.body.as_deref().unwrap_or_default();
                let made = desk.make(&folder.raw_id, title, body, call_end, || permit.mark_sent());
                if !permit.was_sent() {
                    return Err(made.err().unwrap_or_else(unavailable));
                }
                let outcome = made
                    .and_then(|id| prove_create(desk, &folder, id, title, body, call_end))
                    .unwrap_or(ApplyOutcome::Uncertain);
                Ok(Some(settled(permit, outcome)))
            }
            _ => self.existing(desk, &change, &folder, unique),
        }
    }

    fn folder(
        &self,
        desk: &mut impl ChangeDesk,
        change: &Change,
        end: Instant,
    ) -> Result<(Folder, bool)> {
        self.check(end)?;
        if !self.request.scope.contains(change.place()) {
            return Err(refused("place_unavailable"));
        }
        let folders = desk.folders(end)?;
        let mut matches = folders.iter().filter(|folder| folder.id == change.place());
        let folder = matches.next().ok_or_else(|| refused("place_unavailable"))?;
        if matches.next().is_some() {
            return Err(refused("place_unavailable"));
        }
        let unique = folders
            .iter()
            .filter(|other| other.title == folder.title && other.account == folder.account)
            .count()
            == 1;
        Ok((folder.clone(), unique))
    }

    fn existing(
        &mut self,
        desk: &mut impl ChangeDesk,
        change: &Change,
        folder: &Folder,
        unique: bool,
    ) -> Result<Option<ApplyOutcome>> {
        let item = change.existing().ok_or_else(|| refused("internal_error"))?;
        let id = item.id.as_str();
        let end = self.last_start();
        let facts = current(desk, id, folder, end)?;
        self.check(end)?;
        let plain = desk.text(id, end)?;
        self.check(end)?;
        if current(desk, id, folder, end)? != facts {
            return Err(refused("item_changed"));
        }
        let deleting = change.operation() == Operation::NotesDelete;
        let fresh_plain = revision::for_note(id, &folder.id, facts.changed_ms, &plain, None);
        if deleting {
            check_revision(change, &fresh_plain)?;
            self.report(existing_inspection(
                folder,
                unique,
                &facts,
                change,
                values::delete(&facts, &plain),
                KnownBool::Unknown,
            ))?;
            if self.final_turn.is_none() {
                return Ok(None);
            }
            if self.folder(desk, change, end)? != (folder.clone(), unique)
                || current(desk, id, folder, end)? != facts
                || desk.text(id, end)? != plain
            {
                return Err(refused("item_changed"));
            }
            let mut permit = self.permit(end)?;
            if Instant::now() >= end {
                return Err(ChangeStop::Expired);
            }
            let call_end = self.deadline.call_end().into_std();
            let deleted = desk.delete(id, call_end, || permit.mark_sent());
            if !permit.was_sent() {
                return Err(deleted.err().unwrap_or_else(unavailable));
            }
            let outcome = match deleted.and_then(|()| desk.deleted(id, call_end)) {
                Ok(true) => done(id.to_owned(), None),
                _ => ApplyOutcome::Uncertain,
            };
            return Ok(Some(settled(permit, outcome)));
        }
        if revision::compare(change.operation(), &item.revision, &fresh_plain)
            == revision::Comparison::TicksNotRead
        {
            // Without the permission no read has the ticks, so reading again
            // would never help: say what's missing.
            desk.field_permission()?;
            return Err(refused("ticks_not_read"));
        }
        let start = Instant::now();
        let field_end = self
            .deadline
            .call_end()
            .into_std()
            .min(start + Duration::from_secs(5));
        let _turn = desk.field_turn(end.min(field_end))?;
        let written = notes::with_change_field(desk, id, &plain, field_end, |held| {
            let field = held.field();
            let fresh = revision::for_note(id, &folder.id, facts.changed_ms, &plain, Some(field));
            check_revision(change, &fresh)?;
            let plan = plan(field, change)?;
            let preview = values::edit(&facts, field, change, &plan)?;
            self.report(existing_inspection(
                folder,
                unique,
                &facts,
                change,
                preview,
                KnownBool::Yes,
            ))?;
            if self.final_turn.is_none() {
                return Ok(None);
            }
            let start_by = end.min(field_end);
            let handoff = RefCell::new(None);
            let mut stopped = None;
            let proof = held.apply(
                &plan,
                start_by,
                field_end,
                |desk| {
                    let checked = (|| {
                        if self.folder(desk, change, start_by)? != (folder.clone(), unique)
                            || current(desk, id, folder, start_by)? != facts
                        {
                            return Err(refused("item_changed"));
                        }
                        self.permit(start_by)
                    })();
                    match checked {
                        Ok(permit) => {
                            handoff.replace(Some(permit));
                            true
                        }
                        Err(error) => {
                            stopped = Some(error);
                            false
                        }
                    }
                },
                || {
                    if let Some(permit) = handoff.borrow_mut().as_mut() {
                        permit.mark_sent();
                    }
                },
            );
            let proof = proof.map_err(|error| stopped.unwrap_or_else(|| desk_refusal(error)))?;
            let permit = handoff.into_inner().ok_or_else(unavailable)?;
            // Return the proof to the outer scope after the caret and selection
            // have been restored, then check the saved facts without using AX.
            Ok(Some((permit, proof, plan.added_as)))
        })
        .map_err(desk_refusal)??;
        Ok(written.map(|(permit, proof, added_as)| {
            let outcome = proof
                .and_then(|proof| {
                    let facts = saved(desk, id, folder, &facts, field_end)?;
                    let revision = revision::for_note(
                        id,
                        &folder.id,
                        facts.changed_ms,
                        proof.plaintext(),
                        Some(proof.field()),
                    );
                    Some(match (change.operation(), added_as) {
                        (
                            Operation::NotesAppend,
                            notes::AddedAs::BulletedItem | notes::AddedAs::NumberedItem,
                        ) => ApplyOutcome::NotesAppended {
                            id: id.into(),
                            revision,
                            added_as: NoteListItem::ListItem,
                        },
                        (Operation::NotesAppend, notes::AddedAs::UncheckedItem) => {
                            ApplyOutcome::NotesAppended {
                                id: id.into(),
                                revision,
                                added_as: NoteListItem::UntickedItem,
                            }
                        }
                        _ => done(id.to_owned(), Some(revision)),
                    })
                })
                .unwrap_or(ApplyOutcome::Uncertain);
            settled(permit, outcome)
        }))
    }
}

fn current(
    desk: &mut impl ChangeDesk,
    id: &str,
    folder: &Folder,
    end: Instant,
) -> Result<NoteSummary> {
    if desk.container(id, end)?.as_deref() != Some(&folder.raw_id) || desk.locked(id, end)? {
        return Err(refused("item_not_found"));
    }
    let facts = desk.facts(id, end)?;
    if facts.id != id || facts.changed_ms.is_none() {
        return Err(refused("item_unverifiable"));
    }
    Ok(facts)
}

/// The facts after a proved change to the text. Notes moves the time of the last
/// change a moment after the text, and the revision holds that time: taken too
/// early, it would refuse the next change to this note. Within the same second
/// the time doesn't move at all, so the wait is short.
fn saved(
    desk: &mut impl ChangeDesk,
    id: &str,
    folder: &Folder,
    before: &NoteSummary,
    end: Instant,
) -> Option<NoteSummary> {
    let until = end.min(desk.now() + Duration::from_millis(1_500));
    loop {
        let facts = current(desk, id, folder, end).ok()?;
        if facts.changed_ms != before.changed_ms || desk.now() >= until {
            return Some(facts);
        }
        desk.pause(Duration::from_millis(100));
    }
}

fn check_revision(change: &Change, fresh: &str) -> Result<()> {
    let item = change.existing().ok_or_else(|| refused("internal_error"))?;
    match revision::compare(change.operation(), &item.revision, fresh) {
        revision::Comparison::Same => Ok(()),
        revision::Comparison::Stale => Err(refused("item_changed")),
        revision::Comparison::TicksNotRead => Err(refused("ticks_not_read")),
    }
}

fn plan(field: &Field, change: &Change) -> Result<EditPlan> {
    let action = match change.data() {
        ChangeData::AppendText(text) => notes::Change::Append(text),
        ChangeData::ReplaceText { old, new } => notes::Change::Replace { old, new },
        _ => return Err(refused("internal_error")),
    };
    notes::plan_change(field, action).map_err(|error| refused(match error {
        PlanError::TextNotFound => {
            if matches!(change.data(), ChangeData::ReplaceText { old, .. } if notes::render_field(field).0.contains(old)) {
                "text_has_marks"
            } else {
                "text_not_found"
            }
        }
        PlanError::TextNotUnique => "text_not_unique",
        PlanError::Attachment => "over_attachment",
        PlanError::MixedFormatting => "mixed_formatting",
        PlanError::EmptyChange | PlanError::UnknownFormatting => "item_unverifiable",
    }))
}

fn desk_refusal(error: DeskError) -> ChangeStop {
    match error {
        DeskError::Locked => refused("item_not_found"),
        DeskError::Unanswered => refused("notes_unresponsive"),
        DeskError::ScreenLocked => refused("screen_locked"),
        DeskError::ControlPermission => refused("accessibility_permission_unavailable"),
        DeskError::NotesInUse => refused("notes_in_use"),
        DeskError::FieldChanged => refused("item_changed"),
        DeskError::NoCommit => ChangeStop::Expired,
        DeskError::Unavailable | DeskError::FieldNotFound => refused("note_not_shown"),
        DeskError::Change(_) => refused("item_unverifiable"),
    }
}

fn folder_sharing(folder: &Folder) -> Sharing {
    sharing(&folder.id, &folder.account_id, folder.shared)
}

fn sharing(identity: &str, revision: &str, shared: Option<bool>) -> Sharing {
    let binding = || VerifiedSharing {
        identity: identity.into(),
        revision: revision.into(),
    };
    match shared {
        Some(true) => Sharing::VerifiedShared(binding()),
        Some(false) => Sharing::VerifiedPrivate(binding()),
        None => Sharing::Unknown,
    }
}

fn inspection(
    folder: &Folder,
    unique: bool,
    sharing: Sharing,
    subject: InspectedSubject,
) -> Inspection {
    Inspection {
        store: TargetStore::Readable(vec![PlaceFact {
            id: folder.id.clone(),
            resolution: PlaceResolution::Unique(ResolvedPlace {
                source: folder.account_id.clone(),
                kind: ResolvedPlaceKind::Folder,
                access: Access::Write,
                sharing,
            }),
        }]),
        subject,
        place: PlaceDisplay {
            name: Text::new(Some(&folder.title)),
            account: Text::new(Some(&folder.account)),
            name_unique: if unique {
                KnownBool::Yes
            } else {
                KnownBool::No
            },
        },
        other_groups: Vec::new(),
    }
}

fn existing_inspection(
    folder: &Folder,
    unique: bool,
    facts: &NoteSummary,
    change: &Change,
    values: NoteValues,
    change_fits: KnownBool,
) -> Inspection {
    let item = change.existing().expect("decoded existing note change");
    let shared = match (folder.shared, facts.shared) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    };
    let sharing = if shared == Some(false) {
        // A private standing approval is for the folder, not this particular
        // note revision. It applies only after both are verified private again.
        folder_sharing(folder)
    } else {
        let identity = serde_json::json!([folder.id, item.id]).to_string();
        sharing(&identity, &item.revision, shared)
    };
    inspection(
        folder,
        unique,
        sharing,
        InspectedSubject::Existing {
            fresh: Box::new(FreshTarget {
                place: folder.id.clone(),
                item: item.id.clone(),
                revision: item.revision.clone(),
                complete: KnownBool::Yes,
                details: TargetDetails::Notes(NoteFacts {
                    locked: KnownBool::No,
                    change_fits,
                }),
            }),
            before: Box::new(ItemValues::Note(values)),
        },
    )
}

fn prove_create(
    desk: &mut impl ChangeDesk,
    folder: &Folder,
    id: String,
    title: &str,
    body: &str,
    end: Instant,
) -> Result<ApplyOutcome> {
    let deadline = end.min(Instant::now() + Duration::from_secs(3));
    if validate_id("id", &id).is_err() {
        return Ok(ApplyOutcome::Uncertain);
    }
    let facts = current(desk, &id, folder, deadline)?;
    let text = desk.text(&id, deadline)?;
    let expected = if body.is_empty() {
        title.to_owned()
    } else {
        format!("{title}\n{body}")
    };
    if facts.title.as_deref() != Some(title)
        || (text != expected && text.strip_suffix('\n') != Some(&expected))
        || current(desk, &id, folder, deadline)? != facts
    {
        return Ok(ApplyOutcome::Uncertain);
    }
    let revision = revision::for_note(&id, &folder.id, facts.changed_ms, &text, None);
    Ok(done(id, Some(revision)))
}

fn done(id: String, revision: Option<String>) -> ApplyOutcome {
    ApplyOutcome::Done {
        id,
        revision,
        added_alerts: false,
    }
}

fn settled(permit: Registered<Delivery>, outcome: ApplyOutcome) -> ApplyOutcome {
    permit.end(if outcome.saved() {
        HandoffEnd::Done
    } else {
        HandoffEnd::Uncertain
    });
    outcome
}
