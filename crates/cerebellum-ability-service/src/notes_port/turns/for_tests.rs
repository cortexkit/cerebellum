use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex as StdMutex,
    },
    time::{Duration, Instant as Clock},
};

use cerebellum_ability::{
    items::NoteSummary,
    notes::{DeskError, EditPlan, Field, Format, NotesDesk, Position, Run, Shown, TextRange},
};

use super::*;
use crate::notes_port::{read::Folder, worker::Worker};

#[derive(Clone, Copy)]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "the worker tests exercise the other write outcomes"
    )
)]
pub(super) enum Write {
    Exact,
    /// Notes reports the saved change time only after several reads.
    LateTime,
    NotIssued,
    MissingCharacter,
    OtherRun,
    OtherNote,
    Unanswered,
}

pub fn fixture(unanswered: bool) -> (Arc<NotesTurns>, Control) {
    let (turns, state) = arrange(if unanswered {
        Write::Unanswered
    } else {
        Write::Exact
    });
    (turns, Control(state))
}

pub struct Control(FakeState);

pub enum DuringCard {
    Tick,
    Text,
    Move,
    Lock,
    Share,
}

impl Control {
    pub fn writes(&self) -> usize {
        self.0.lock().unwrap().writes
    }

    pub fn during_card(&self, edit: DuringCard) {
        let mut desk = self.0.lock().unwrap();
        match edit {
            DuringCard::Tick => {
                desk.field.runs[0].format.list = Some(cerebellum_ability::notes::ListItem {
                    kind: cerebellum_ability::notes::ListKind::Checklist,
                    level: Some(0),
                    checked: Some(true),
                })
            }
            DuringCard::Text => desk.field = field("Tea"),
            DuringCard::Move => desk.folder = Some("outside".into()),
            DuringCard::Lock => desk.locked = true,
            DuringCard::Share => desk.shared = Some(true),
        }
    }
}

pub(super) struct Fake {
    pub(super) field: Field,
    pub(super) has_field: bool,
    pub(super) may_read_fields: bool,
    selected: String,
    folder: Option<String>,
    shared: Option<bool>,
    locked: bool,
    pub(super) now: i64,
    pub(super) late: usize,
    pub(super) writes: usize,
    script: Write,
    pub(super) unresponsive: bool,
    pub(super) using: Arc<AtomicBool>,
}

pub(super) fn field(text: &str) -> Field {
    Field {
        identifier: "Note[id=n]".into(),
        text: text.into(),
        runs: vec![Run {
            range: TextRange {
                start: 0,
                len: text.encode_utf16().count(),
            },
            format: Format::default(),
        }],
        caret: None,
    }
}

impl NotesDesk for Fake {
    type Element = ();

    fn selection(&mut self, _: Clock) -> Result<Vec<String>, DeskError> {
        Ok(vec![self.selected.clone()])
    }

    fn select(&mut self, ids: &[String], _: Clock) -> Result<(), DeskError> {
        self.selected = ids.first().cloned().unwrap_or_default();
        Ok(())
    }

    fn plaintext(&mut self, _: &str, _: Clock) -> Result<String, DeskError> {
        Ok(self.field.text.clone())
    }

    fn position(&mut self, _: Clock) -> Result<Option<Position<()>>, DeskError> {
        Ok(self.has_field.then(|| Position {
            element: (),
            identifier: self.field.identifier.clone(),
            unnamed_text: None,
            caret: self.field.caret,
        }))
    }

    fn shown(&mut self, _: Clock) -> Result<Option<Shown<()>>, DeskError> {
        Ok(Some(Shown {
            element: (),
            field: self.field.clone(),
        }))
    }

    fn front_idle(&mut self) -> Result<Option<Duration>, DeskError> {
        Ok(self.using.load(Ordering::Acquire).then_some(Duration::ZERO))
    }

    fn set_range(&mut self, _: &(), range: TextRange, _: Clock) -> Result<(), DeskError> {
        self.field.caret = Some(range);
        Ok(())
    }

    fn write_once(
        &mut self,
        _: &(),
        plan: &EditPlan,
        _: Clock,
        issued: impl FnOnce(),
    ) -> Result<(), DeskError> {
        if matches!(self.script, Write::NotIssued) {
            return Err(DeskError::Unavailable);
        }
        issued();
        self.writes += 1;
        if matches!(self.script, Write::LateTime) {
            self.late = 3;
        } else {
            self.now += 1;
        }
        if matches!(self.script, Write::Unanswered) {
            self.unresponsive = true;
            return Err(DeskError::Unavailable);
        }
        self.field = field(&plan.expected_text);
        match self.script {
            Write::MissingCharacter => {
                self.field.text.pop();
            }
            Write::OtherRun => self.field.runs[0].format.style_name = Some("changed".into()),
            Write::OtherNote => self.selected = "another".into(),
            Write::Exact | Write::LateTime | Write::Unanswered | Write::NotIssued => {}
        }
        Ok(())
    }
}

impl ChangeDesk for Fake {
    type FieldTurn = ();

    fn folders(&mut self, _: Clock) -> Result<Vec<Folder>, ChangeStop> {
        Ok(vec![Folder {
            id: "picked".into(),
            raw_id: "raw".into(),
            title: "Folder".into(),
            account: "Account".into(),
            account_id: "account".into(),
            picker_detail: "Account".into(),
            shared: Some(false),
        }])
    }

    fn container(&mut self, _: &str, _: Clock) -> Result<Option<String>, ChangeStop> {
        Ok(self.folder.clone())
    }

    fn locked(&mut self, _: &str, _: Clock) -> Result<bool, ChangeStop> {
        Ok(self.locked)
    }

    fn facts(&mut self, id: &str, _: Clock) -> Result<NoteSummary, ChangeStop> {
        if self.late > 0 {
            self.late -= 1;
            self.now += i64::from(self.late == 0);
        }
        Ok(NoteSummary {
            id: id.into(),
            changed_ms: Some(self.now),
            shared: self.shared,
            title: self.field.text.lines().next().map(str::to_owned),
            ..NoteSummary::default()
        })
    }

    fn text(&mut self, _: &str, _: Clock) -> Result<String, ChangeStop> {
        Ok(self.field.text.clone())
    }
    fn field_permission(&self) -> Result<(), ChangeStop> {
        if self.may_read_fields {
            Ok(())
        } else {
            Err(refused("accessibility_permission_unavailable"))
        }
    }

    fn field_turn(&mut self, _: Clock) -> Result<(), ChangeStop> {
        Ok(())
    }

    fn make(
        &mut self,
        folder: &str,
        title: &str,
        body: &str,
        _: Clock,
        issued: impl FnOnce(),
    ) -> Result<String, ChangeStop> {
        if matches!(self.script, Write::NotIssued) {
            return Err(ChangeStop::Expired);
        }
        issued();
        self.writes += 1;
        if matches!(self.script, Write::Unanswered) {
            self.unresponsive = true;
            return Err(unavailable());
        }
        self.folder = Some(folder.into());
        self.field = field(&format!("{title}\n{body}"));
        Ok("n".into())
    }

    fn delete(&mut self, _: &str, _: Clock, issued: impl FnOnce()) -> Result<(), ChangeStop> {
        if matches!(self.script, Write::NotIssued) {
            return Err(ChangeStop::Expired);
        }
        issued();
        self.writes += 1;
        if matches!(self.script, Write::Unanswered) {
            self.unresponsive = true;
            return Err(unavailable());
        }
        self.folder = None;
        Ok(())
    }

    fn deleted(&mut self, _: &str, _: Clock) -> Result<bool, ChangeStop> {
        Ok(self.folder.is_none())
    }
    fn unanswered(&self) -> bool {
        self.unresponsive
    }
}

pub(super) type FakeState = Arc<StdMutex<Fake>>;

pub(super) fn arrange(script: Write) -> (Arc<NotesTurns>, FakeState) {
    let (source, fake, _) = arrange_with_reads(script);
    (source, fake)
}

pub(super) fn arrange_with_reads(
    script: Write,
) -> (Arc<NotesTurns>, FakeState, Arc<Worker<FakeState>>) {
    let fake = Arc::new(StdMutex::new(Fake {
        field: field("Milk"),
        has_field: true,
        may_read_fields: true,
        selected: "n".into(),
        folder: Some("raw".into()),
        shared: Some(false),
        locked: false,
        now: 1,
        late: 0,
        writes: 0,
        script,
        unresponsive: false,
        using: Arc::default(),
    }));
    let worker = Arc::new(Worker::start(fake.clone()).unwrap());
    let reads = worker.clone();
    let source = NotesTurns::new(move |job| {
        worker
            .submit(move |fake, pause| {
                job.run(&mut *fake.lock().unwrap(), pause);
            })
            .map_err(|_| unavailable())
    });
    (Arc::new(source), fake, reads)
}
