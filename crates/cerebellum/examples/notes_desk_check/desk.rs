use std::time::{Duration, Instant};

use cerebellum_ability::notes::{
    Attachment, DeskError, EditPlan, Field, Format, ListItem, ListKind, NotesDesk, Position, Run,
    Shown, TextRange, WriteMethod,
};
use cerebellum_macos::apple_notes::{FieldElement, NotesError, NotesProcess};
use cerebellum_macos::{
    focused_application_pid, frontmost_process_id, seconds_since_last_deliberate_input,
    EventSourceStateTable,
};

pub(super) struct NativeDesk<'a>(pub &'a NotesProcess);

impl NotesDesk for NativeDesk<'_> {
    type Element = FieldElement;

    fn selection(&mut self, deadline: Instant) -> Result<Vec<String>, DeskError> {
        self.0.selection(deadline).map_err(error)
    }

    fn select(&mut self, ids: &[String], deadline: Instant) -> Result<(), DeskError> {
        self.0.set_selection(ids, deadline).map_err(error)
    }

    fn plaintext(&mut self, id: &str, deadline: Instant) -> Result<String, DeskError> {
        self.0.readback_plaintext(id, deadline).map_err(error)
    }

    fn position(&mut self, deadline: Instant) -> Result<Option<Position<FieldElement>>, DeskError> {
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
                    let list = list(run.list_prefix.as_deref(), run.list_level);
                    // The checklist's button is a control for the item, not
                    // an attachment embedded in the edited text.
                    let attachment = run.attachment.filter(|attachment| {
                        !list
                            .as_ref()
                            .is_some_and(|item| item.kind == ListKind::Checklist)
                            || attachment.role.as_deref() != Some("AXButton")
                    });
                    Run {
                        range: range(run.range),
                        format: Format {
                            style_name: run.style_name,
                            list,
                            attachment: attachment.map(|a| Attachment {
                                kind: a
                                    .subrole
                                    .or(a.role)
                                    .or(a.kind_description)
                                    .unwrap_or_else(|| "unknown".into()),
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
        // Either reading that names Notes counts. With no focused application,
        // as on a desktop without a window, the one in front answers alone.
        let front = frontmost_process_id();
        let focused = match focused_application_pid() {
            Ok(pid) => Some(pid),
            Err(error) if front.is_some() => {
                eprintln!("no focused application: {error:?}");
                None
            }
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
        self.0
            .set_range(element, (range.start, range.len), deadline)
            .map_err(error)
    }

    fn write_once(
        &mut self,
        element: &FieldElement,
        method: WriteMethod,
        plan: &EditPlan,
        deadline: Instant,
    ) -> Result<(), DeskError> {
        match method {
            WriteMethod::SelectedText => self
                .0
                .write_selected_text(element, &plan.replacement, deadline)
                .map_err(error),
            WriteMethod::ReplaceRange => {
                let result = self
                    .0
                    .replace_range(
                        element,
                        (plan.range.start, plan.range.len),
                        &plan.replacement,
                        deadline,
                    )
                    .map_err(error)?;
                if result == Some(false) {
                    Err(DeskError::Unavailable)
                } else {
                    Ok(())
                }
            }
        }
    }
}

fn range((start, len): (usize, usize)) -> TextRange {
    TextRange { start, len }
}

fn list(prefix: Option<&str>, level: Option<u32>) -> Option<ListItem> {
    let (kind, checked) = match prefix.map(str::trim) {
        Some("checklist item, incomplete") => (ListKind::Checklist, Some(false)),
        Some("checklist item, completed") => (ListKind::Checklist, Some(true)),
        Some("•" | "◦" | "▪" | "-" | "–") => (ListKind::Bulleted, None),
        Some(prefix) if prefix.trim_end_matches(['.', ')']).parse::<u32>().is_ok() => {
            (ListKind::Numbered, None)
        }
        None if level.is_none() => return None,
        _ => (ListKind::Unknown, None),
    };
    Some(ListItem {
        kind,
        level,
        checked,
    })
}

fn error(error: NotesError) -> DeskError {
    eprintln!("Notes: {error:?}");
    match error {
        NotesError::Locked => DeskError::Locked,
        NotesError::ProcessChanged => DeskError::FieldChanged,
        _ => DeskError::Unavailable,
    }
}
