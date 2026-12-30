use std::time::{Duration, Instant};

use super::{plan_change, AddedAs, Change, EditPlan, Field, PlanError, TextRange};

const POLL: Duration = Duration::from_millis(20);
const FIELD_TIME: Duration = Duration::from_secs(1);
const READBACK_TIME: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeskError {
    Unavailable,
    Locked,
    NotesInUse,
    FieldNotFound,
    FieldChanged,
    NoCommit,
    Change(PlanError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeResult {
    Done(AddedAs),
    Uncertain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteMethod {
    SelectedText,
    ReplaceRange,
}

pub struct Shown<E> {
    pub element: E,
    pub field: Field,
}

pub struct Position<E> {
    pub element: E,
    pub identifier: String,
    pub caret: Option<TextRange>,
}

pub trait NotesDesk {
    type Element;

    fn selection(&mut self, deadline: Instant) -> Result<Vec<String>, DeskError>;
    fn select(&mut self, ids: &[String], deadline: Instant) -> Result<(), DeskError>;
    /// Ask whether the note is locked before fetching its text.
    fn plaintext(&mut self, id: &str, deadline: Instant) -> Result<String, DeskError>;
    /// Remember the previous field without reading its contents.
    fn position(&mut self, deadline: Instant)
        -> Result<Option<Position<Self::Element>>, DeskError>;
    /// The note text field in the current window, or none if it is ambiguous.
    fn shown(&mut self, deadline: Instant) -> Result<Option<Shown<Self::Element>>, DeskError>;
    /// `None` when another app is in front; an error if that is unknown.
    fn front_idle(&mut self) -> Result<Option<Duration>, DeskError>;
    fn set_range(
        &mut self,
        element: &Self::Element,
        range: TextRange,
        deadline: Instant,
    ) -> Result<(), DeskError>;
    fn write_once(
        &mut self,
        element: &Self::Element,
        method: WriteMethod,
        plan: &EditPlan,
        deadline: Instant,
    ) -> Result<(), DeskError>;

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration)
    }
}

pub fn read_field<D: NotesDesk>(desk: &mut D, id: &str) -> Result<Field, DeskError> {
    in_field(desk, id, |_desk, shown, _already_selected| Ok(shown.field))
}

/// Once `commit` agrees, a failed or unanswered write is still a write attempt.
/// The callback must not perform any desk work.
pub fn change_field<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    change: Change<'_>,
    method: WriteMethod,
    commit: impl FnOnce() -> bool,
) -> Result<ChangeResult, DeskError> {
    in_field(desk, id, |desk, before, already_selected| {
        let plan = plan_change(&before.field, change).map_err(DeskError::Change)?;
        let deadline = desk.now() + FIELD_TIME;
        let current = unchanged(desk, id, &before.field, deadline)?;
        let element = if method == WriteMethod::SelectedText {
            allow_use(desk, already_selected)?;
            desk.set_range(&current.element, plan.range, deadline)?;
            let selected = unchanged(desk, id, &before.field, deadline)?;
            if selected.field.caret != Some(plan.range) {
                return Err(DeskError::FieldChanged);
            }
            selected.element
        } else {
            current.element
        };
        allow_use(desk, already_selected)?;
        if desk.now() >= deadline {
            return Err(DeskError::Unavailable);
        }
        if !commit() {
            return Err(DeskError::NoCommit);
        }
        if desk.write_once(&element, method, &plan, deadline).is_err() {
            return Ok(ChangeResult::Uncertain);
        }
        Ok(
            if readback(desk, id, &before.field.identifier, &plan).unwrap_or(false) {
                ChangeResult::Done(plan.added_as)
            } else {
                ChangeResult::Uncertain
            },
        )
    })
}

fn in_field<D: NotesDesk, T>(
    desk: &mut D,
    id: &str,
    work: impl FnOnce(&mut D, Shown<D::Element>, bool) -> Result<T, DeskError>,
) -> Result<T, DeskError> {
    let deadline = desk.now() + FIELD_TIME;
    let selection = desk.selection(deadline)?;
    let already_selected = only_id(&selection, id);
    allow_use(desk, already_selected)?;
    let remembered = desk
        .position(deadline)?
        .map(|shown| (shown.identifier, shown.caret));
    let text = desk.plaintext(id, desk.now() + FIELD_TIME)?;
    allow_use(desk, already_selected && remembered.is_some())?;
    if !already_selected {
        desk.select(&[id.to_owned()], desk.now() + FIELD_TIME)?;
    }
    let deadline = desk.now() + FIELD_TIME;
    let prior = remembered.as_ref().map(|(id, _)| id.as_str());
    let result = poll_field(desk, id, &text, prior, already_selected, deadline)
        .and_then(|shown| work(desk, shown, already_selected));
    restore(desk, id, &selection, remembered, already_selected);
    result
}

fn poll_field<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    plaintext: &str,
    prior: Option<&str>,
    already_selected: bool,
    deadline: Instant,
) -> Result<Shown<D::Element>, DeskError> {
    while desk.now() < deadline {
        if only_id(&desk.selection(deadline)?, id) {
            let Some(position) = desk.position(deadline)? else {
                desk.pause(POLL.min(deadline.saturating_duration_since(desk.now())));
                continue;
            };
            let candidate = &position.identifier;
            let note_field = candidate
                .strip_prefix("Note[id=")
                .and_then(|value| value.strip_suffix(']'))
                .is_some_and(|value| !value.is_empty());
            let corresponds = prior.is_none_or(|prior| (candidate == prior) == already_selected);
            if note_field && corresponds {
                allow_use(desk, already_selected)?;
                if let Some(shown) = desk.shown(deadline)? {
                    if shown.field.identifier == *candidate
                        && same_text(&shown.field.text, plaintext)
                        && only_id(&desk.selection(deadline)?, id)
                    {
                        return Ok(shown);
                    }
                }
            }
        }
        desk.pause(POLL.min(deadline.saturating_duration_since(desk.now())));
    }
    Err(DeskError::FieldNotFound)
}

fn unchanged<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    before: &Field,
    deadline: Instant,
) -> Result<Shown<D::Element>, DeskError> {
    if !only_id(&desk.selection(deadline)?, id) {
        return Err(DeskError::FieldChanged);
    }
    let current = desk.shown(deadline)?.ok_or(DeskError::FieldChanged)?;
    if current.field.identifier != before.identifier
        || current.field.text != before.text
        || current.field.runs != before.runs
    {
        return Err(DeskError::FieldChanged);
    }
    Ok(current)
}

fn readback<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    identifier: &str,
    plan: &EditPlan,
) -> Result<bool, DeskError> {
    let deadline = desk.now() + READBACK_TIME;
    while desk.now() < deadline {
        if !only_id(&desk.selection(deadline)?, id) {
            return Ok(false);
        }
        if let Some(shown) = desk.shown(deadline)? {
            if shown.field.identifier != identifier {
                return Ok(false);
            }
            if plan.matches(&shown.field)
                && same_text(&desk.plaintext(id, deadline)?, &plan.expected_text)
            {
                let observed = desk.shown(deadline)?.is_some_and(|again| {
                    again.field.identifier == identifier && plan.matches(&again.field)
                });
                return Ok(observed
                    && only_id(&desk.selection(deadline)?, id)
                    && desk.now() <= deadline);
            }
        }
        desk.pause(POLL.min(deadline.saturating_duration_since(desk.now())));
    }
    Ok(false)
}

fn restore<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    selection: &[String],
    remembered: Option<(String, Option<TextRange>)>,
    already_selected: bool,
) {
    let deadline = desk.now() + FIELD_TIME;
    // Never steal the person's new selection or move the caret while they type.
    if allow_use(desk, already_selected).is_err()
        || !desk.selection(deadline).is_ok_and(|ids| only_id(&ids, id))
    {
        return;
    }
    if !already_selected && desk.select(selection, deadline).is_err() {
        return;
    }
    if let Some((identifier, Some(caret))) = remembered {
        while desk.now() < deadline {
            if let Ok(Some(shown)) = desk.position(deadline) {
                if shown.identifier == identifier {
                    if shown.caret != Some(caret) && allow_use(desk, already_selected).is_ok() {
                        let _ = desk.set_range(&shown.element, caret, deadline);
                    }
                    break;
                }
            }
            desk.pause(POLL.min(deadline.saturating_duration_since(desk.now())));
        }
    }
}

fn allow_use<D: NotesDesk>(desk: &mut D, already_selected: bool) -> Result<(), DeskError> {
    match desk.front_idle()? {
        None => Ok(()),
        Some(idle) if already_selected && idle >= IDLE => Ok(()),
        Some(_) => Err(DeskError::NotesInUse),
    }
}

/// Notes can end the same note's text with a line break in one of its two
/// answers and not in the other.
fn same_text(field: &str, plaintext: &str) -> bool {
    let without_end = |text| str::strip_suffix(text, '\n').unwrap_or(text);
    without_end(field) == without_end(plaintext)
}

fn only_id(ids: &[String], id: &str) -> bool {
    ids.len() == 1 && ids[0] == id
}
