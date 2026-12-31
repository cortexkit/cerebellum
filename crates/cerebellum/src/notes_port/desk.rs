use std::time::{Duration, Instant};

use cerebellum_ability::notes::{
    Attachment, DeskError, EditPlan, Field, Format, ListItem, ListKind, NotesDesk, Position, Run,
    Shown, TextRange,
};
use cerebellum_macos::apple_notes::{FieldElement, NotesError, NotesProcess, NotesWords};
use cerebellum_macos::{
    focused_application_pid, frontmost_process_id, seconds_since_last_deliberate_input,
    EventSourceStateTable,
};

pub struct NativeDesk<'a>(&'a NotesProcess, &'a NotesWords, bool);

impl<'a> NativeDesk<'a> {
    #[cfg(feature = "desk-probe")]
    pub fn for_probe(process: &'a NotesProcess, words: &'a NotesWords) -> Self {
        Self(process, words, false)
    }

    #[cfg(notes_reviewed)]
    pub(super) fn reader(process: &'a NotesProcess, words: &'a NotesWords) -> Self {
        Self(process, words, true)
    }

    fn check_field(&self) -> Result<(), DeskError> {
        if self.2
            && (cerebellum_macos::screen_is_locked() != Some(false)
                || !cerebellum_macos::accessibility_is_permitted())
        {
            Err(DeskError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl NotesDesk for NativeDesk<'_> {
    type Element = FieldElement;

    fn selection(&mut self, deadline: Instant) -> Result<Vec<String>, DeskError> {
        self.0.selection(deadline).map_err(error)
    }

    fn select(&mut self, ids: &[String], deadline: Instant) -> Result<(), DeskError> {
        self.check_field()?;
        self.0.set_selection(ids, deadline).map_err(error)
    }

    fn plaintext(&mut self, id: &str, deadline: Instant) -> Result<String, DeskError> {
        self.0.readback_plaintext(id, deadline).map_err(error)
    }

    fn position(&mut self, deadline: Instant) -> Result<Option<Position<FieldElement>>, DeskError> {
        self.check_field()?;
        let Some(element) = self.0.field_element(deadline).map_err(error)? else {
            return Ok(None);
        };
        let identifier = element.identifier().to_owned();
        let caret = self.0.caret(&element, deadline).map_err(error)?.map(range);
        let unnamed_text = element
            .is_unnamed()
            .then(|| self.0.field_text(&element, deadline).map_err(error))
            .transpose()?;
        Ok(Some(Position {
            element,
            identifier,
            unnamed_text,
            caret,
        }))
    }

    fn shown(&mut self, deadline: Instant) -> Result<Option<Shown<FieldElement>>, DeskError> {
        self.check_field()?;
        let Some(element) = self.0.field_element(deadline).map_err(error)? else {
            return Ok(None);
        };
        let native = self.0.read_field(&element, deadline).map_err(error)?;
        let field = Field {
            identifier: element.identifier().to_owned(),
            text: native.text,
            runs: native
                .runs
                .into_iter()
                .map(|run| {
                    let has_button = run
                        .attachment
                        .as_ref()
                        .is_some_and(|attachment| attachment.role.as_deref() == Some("AXButton"));
                    let list = list(
                        self.1,
                        run.list_prefix.as_deref(),
                        run.list_level,
                        has_button,
                    );
                    // A button on a list mark controls the item. Even if its
                    // state is unknown, it is not an embedded attachment.
                    let is_box = list.is_some() && has_button;
                    let attachment = run.attachment.filter(|attachment| {
                        !is_box || attachment.role.as_deref() != Some("AXButton")
                    });
                    Run {
                        range: range(run.range),
                        format: Format {
                            style_name: run.style_name,
                            list,
                            attachment: attachment.map(|a| Attachment {
                                kind: [a.role, a.subrole, a.kind_description]
                                    .map(Option::unwrap_or_default)
                                    .join("/"),
                                cells: a.cells,
                            }),
                            appearance: run.appearance,
                        },
                    }
                })
                .collect(),
            caret: native.caret.map(range),
        };
        Ok(Some(Shown { element, field }))
    }

    fn front_idle(&mut self) -> Result<Option<Duration>, DeskError> {
        self.check_field()?;
        // Either reading that names Notes counts. With no focused application,
        // as on a desktop without a window, the one in front answers alone.
        let front = frontmost_process_id();
        let focused = match focused_application_pid() {
            Ok(pid) => Some(pid),
            Err(_) if front.is_some() => None,
            Err(_) => return Err(DeskError::Unavailable),
        };
        let notes = i32::try_from(self.0.pid()).map_err(|_| DeskError::Unavailable)?;
        if ![front, focused].contains(&Some(notes)) {
            return Ok(None);
        }
        let age = seconds_since_last_deliberate_input(EventSourceStateTable::HidSystem).min(
            seconds_since_last_deliberate_input(EventSourceStateTable::CombinedSession),
        );
        Duration::try_from_secs_f64(age)
            .map(Some)
            .map_err(|_| DeskError::Unavailable)
    }

    fn set_range(
        &mut self,
        element: &FieldElement,
        range: TextRange,
        deadline: Instant,
    ) -> Result<(), DeskError> {
        self.check_field()?;
        self.0
            .set_range(element, (range.start, range.len), deadline)
            .map_err(error)
    }

    fn write_once(
        &mut self,
        element: &FieldElement,
        plan: &EditPlan,
        deadline: Instant,
    ) -> Result<(), DeskError> {
        if self.2 {
            return Err(DeskError::NoCommit);
        }
        self.0
            .write_selected_text(element, &plan.replacement, deadline)
            .map_err(error)
    }
}

fn range((start, len): (usize, usize)) -> TextRange {
    TextRange { start, len }
}

fn list(
    words: &NotesWords,
    prefix: Option<&str>,
    level: Option<u32>,
    has_button: bool,
) -> Option<ListItem> {
    let prefix = prefix.map(str::trim);
    if prefix.is_none() && level.is_none() {
        return None;
    }
    let ticked = prefix.and_then(|prefix| words.is_ticked(prefix));
    let (kind, checked) = match prefix {
        _ if ticked.is_some() => (ListKind::Checklist, ticked),
        _ if has_button => (ListKind::Unknown, None),
        Some("•" | "◦" | "▪" | "-" | "–") => (ListKind::Bulleted, None),
        Some(prefix) if prefix.trim_end_matches(['.', ')']).parse::<u32>().is_ok() => {
            (ListKind::Numbered, None)
        }
        _ => (ListKind::Unknown, None),
    };
    Some(ListItem {
        kind,
        level,
        checked,
    })
}

fn error(error: NotesError) -> DeskError {
    match error {
        NotesError::Locked => DeskError::Locked,
        NotesError::ProcessChanged => DeskError::FieldChanged,
        _ => DeskError::Unavailable,
    }
}
