use std::time::{Duration, Instant};

use super::{plan_change, AddedAs, Change, EditPlan, Field, PlanError, TextRange};

/// What Notes calls the text field of every note before macOS 27. From macOS 27
/// on the name is `Note[id=…]` and says which note the field shows.
pub const UNNAMED_FIELD: &str = "Note Body Text View";

const POLL: Duration = Duration::from_millis(20);
const FIELD_TIME: Duration = Duration::from_secs(1);
/// Until the chosen note is on display. A round of questions about it can take
/// most of a second on a slow Mac.
const FIND_TIME: Duration = Duration::from_secs(3);
const READBACK_TIME: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeskError {
    Unavailable,
    Unanswered,
    ScreenLocked,
    ControlPermission,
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

pub struct Shown<E> {
    pub element: E,
    pub field: Field,
}

pub struct Position<E> {
    pub element: E,
    pub identifier: String,
    /// The field's text, only where its identifier is [`UNNAMED_FIELD`]. It tells
    /// one note from the next there, is compared and dropped, and is never returned.
    pub unnamed_text: Option<String>,
    pub caret: Option<TextRange>,
}

impl<E> Position<E> {
    fn names_a_note(&self) -> bool {
        self.identifier
            .strip_prefix("Note[id=")
            .and_then(|value| value.strip_suffix(']'))
            .is_some_and(|value| !value.is_empty())
    }

    fn same_note(&self, other: &Self) -> bool {
        self.identifier == other.identifier && self.unnamed_text == other.unnamed_text
    }
}

pub trait NotesDesk {
    type Element;

    fn selection(&mut self, deadline: Instant) -> Result<Vec<String>, DeskError>;
    fn select(&mut self, ids: &[String], deadline: Instant) -> Result<(), DeskError>;
    /// Ask whether the note is locked before fetching its text.
    fn plaintext(&mut self, id: &str, deadline: Instant) -> Result<String, DeskError>;
    /// Remember the previous field. Its contents are read only where its
    /// identifier doesn't say which note it shows.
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
        plan: &EditPlan,
        deadline: Instant,
        issued: impl FnOnce(),
    ) -> Result<(), DeskError>;

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration)
    }
}

pub fn read_field<D: NotesDesk>(desk: &mut D, id: &str) -> Result<Field, DeskError> {
    in_field(desk, id, None, None, |_desk, shown, _already_selected| {
        Ok(shown.field)
    })
}

pub fn read_field_until<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    plaintext: &str,
    end: Instant,
) -> Result<Field, DeskError> {
    in_field(
        desk,
        id,
        Some(plaintext),
        Some(end),
        |_desk, shown, _already_selected| Ok(shown.field),
    )
}

/// Once `commit` agrees, a failed or unanswered write is still a write attempt.
/// The callback must not perform any desk work.
pub fn change_field<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    change: Change<'_>,
    commit: impl FnOnce() -> bool,
) -> Result<ChangeResult, DeskError> {
    in_field(desk, id, None, None, |desk, before, already_selected| {
        let plan = plan_change(&before.field, change).map_err(DeskError::Change)?;
        let deadline = desk.now() + FIELD_TIME;
        let current = unchanged(desk, id, &before.field, deadline)?;
        allow_use(desk, already_selected)?;
        desk.set_range(&current.element, plan.range, deadline)?;
        let selected = unchanged(desk, id, &before.field, deadline)?;
        if selected.field.caret != Some(plan.range) {
            return Err(DeskError::FieldChanged);
        }
        let element = selected.element;
        allow_use(desk, already_selected)?;
        if desk.now() >= deadline {
            return Err(DeskError::Unavailable);
        }
        if !commit() {
            return Err(DeskError::NoCommit);
        }
        if desk.write_once(&element, &plan, deadline, || {}).is_err() {
            return Ok(ChangeResult::Uncertain);
        }
        let proof_end = desk.now() + READBACK_TIME;
        Ok(
            if readback(desk, id, &before.field.identifier, &plan, proof_end)
                .is_ok_and(|value| value.is_some())
            {
                ChangeResult::Done(plan.added_as)
            } else {
                ChangeResult::Uncertain
            },
        )
    })
}

/// A field proved to show the requested note while its original position is held.
#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
pub struct HeldField<'a, D: NotesDesk> {
    desk: &'a mut D,
    id: &'a str,
    before: Shown<D::Element>,
    already_selected: bool,
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
impl<D: NotesDesk> HeldField<'_, D> {
    pub fn field(&self) -> &Field {
        &self.before.field
    }

    /// Marks the exact text to replace, rechecks it, and asks for the commit.
    /// `sent` is called just before the only text write; an error after that
    /// point is indeterminate. The next desk work only reads back or restores
    /// the original appearance of the window.
    pub fn apply(
        self,
        plan: &EditPlan,
        last_start: Instant,
        end: Instant,
        commit: impl FnOnce(&mut D) -> bool,
        sent: impl FnOnce(),
    ) -> Result<Option<FieldReadback>, DeskError> {
        let Self {
            desk,
            id,
            before,
            already_selected,
        } = self;
        let deadline = (desk.now() + FIELD_TIME).min(last_start);
        let current = unchanged(desk, id, &before.field, deadline)?;
        allow_use(desk, already_selected)?;
        desk.set_range(&current.element, plan.range, deadline)?;
        let selected = unchanged(desk, id, &before.field, deadline)?;
        if selected.field.caret != Some(plan.range) {
            return Err(DeskError::FieldChanged);
        }
        allow_use(desk, already_selected)?;
        if desk.now() >= deadline || !commit(desk) {
            return Err(DeskError::NoCommit);
        }
        allow_use(desk, already_selected)?;
        if desk.now() >= last_start || desk.now() >= end {
            return Err(DeskError::NoCommit);
        }
        let mut was_sent = false;
        let result = desk.write_once(&selected.element, plan, end, || {
            was_sent = true;
            sent();
        });
        match (was_sent, result) {
            (false, result) => return Err(result.err().unwrap_or(DeskError::Unavailable)),
            (true, Err(_)) => return Ok(None),
            (true, Ok(())) => {}
        }
        Ok(readback(desk, id, &before.field.identifier, plan, end).unwrap_or(None))
    }
}

/// Observed field and app text after both agreed with the single planned write.
pub struct FieldReadback {
    field: Field,
    plaintext: String,
}

impl FieldReadback {
    pub fn field(&self) -> &Field {
        &self.field
    }

    pub fn plaintext(&self) -> &str {
        &self.plaintext
    }
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
pub fn with_change_field<D: NotesDesk, T>(
    desk: &mut D,
    id: &str,
    plaintext: &str,
    end: Instant,
    work: impl FnOnce(HeldField<'_, D>) -> T,
) -> Result<T, DeskError> {
    in_field(
        desk,
        id,
        Some(plaintext),
        Some(end),
        |desk, before, already_selected| {
            Ok(work(HeldField {
                desk,
                id,
                before,
                already_selected,
            }))
        },
    )
}

fn in_field<D: NotesDesk, T>(
    desk: &mut D,
    id: &str,
    plaintext: Option<&str>,
    end: Option<Instant>,
    work: impl FnOnce(&mut D, Shown<D::Element>, bool) -> Result<T, DeskError>,
) -> Result<T, DeskError> {
    let remaining = |now: Instant| (now + FIELD_TIME).min(end.unwrap_or(now + FIELD_TIME));
    // Keep part of a bounded read for the original selection and caret.
    let read_deadline = |now: Instant| {
        remaining(now).min(end.map_or(now + FIELD_TIME, |end| end - Duration::from_millis(500)))
    };
    let selection = desk.selection(read_deadline(desk.now()))?;
    let already_selected = only_id(&selection, id);
    allow_use(desk, already_selected)?;
    let remembered = settled_position(desk, read_deadline(desk.now()))?;
    let fetched;
    let text = match plaintext {
        Some(text) => text,
        None => {
            fetched = desk.plaintext(id, read_deadline(desk.now()))?;
            &fetched
        }
    };
    allow_use(desk, already_selected && remembered.is_some())?;
    if !already_selected {
        desk.select(&[id.to_owned()], read_deadline(desk.now()))?;
    }
    let found_by = desk.now() + FIND_TIME;
    let deadline = end.map_or(found_by, |end| {
        found_by.min(end - Duration::from_millis(500))
    });
    let prior = remembered.as_ref();
    let result = poll_field(desk, id, text, prior, already_selected, deadline)
        // An answer that was still open when the time ended says nothing else.
        .map_err(|error| match error {
            DeskError::Unavailable | DeskError::Unanswered if desk.now() >= deadline => {
                DeskError::FieldNotFound
            }
            error => error,
        })
        .and_then(|shown| work(desk, shown, already_selected));
    restore(
        desk,
        id,
        &selection,
        remembered,
        already_selected,
        remaining(desk.now()),
    );
    result
}

/// Where the person was before the change. A window that Notes is just redrawing gets
/// a moment to finish: without this answer, nothing could be put back afterwards.
fn settled_position<D: NotesDesk>(
    desk: &mut D,
    deadline: Instant,
) -> Result<Option<Position<D::Element>>, DeskError> {
    let until = deadline.min(desk.now() + FIND_TIME);
    loop {
        match desk.position(until) {
            Err(DeskError::Unavailable) if desk.now() + POLL < until => desk.pause(POLL),
            answer => return answer,
        }
    }
}

/// While Notes puts another note into its window, a part that was just found can be
/// gone at the next question. That is no field yet, and the search goes on.
fn redrawing<T>(answer: Result<Option<T>, DeskError>) -> Result<Option<T>, DeskError> {
    match answer {
        Err(DeskError::Unavailable) => Ok(None),
        answer => answer,
    }
}

fn poll_field<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    plaintext: &str,
    prior: Option<&Position<D::Element>>,
    already_selected: bool,
    deadline: Instant,
) -> Result<Shown<D::Element>, DeskError> {
    while desk.now() < deadline {
        allow_use(desk, already_selected)?;
        if only_id(&desk.selection(deadline)?, id) {
            let Some(position) = redrawing(desk.position(deadline))? else {
                desk.pause(POLL.min(deadline.saturating_duration_since(desk.now())));
                continue;
            };
            let candidate = &position.identifier;
            let corresponds = if position.names_a_note() {
                prior.is_none_or(|prior| (*candidate == prior.identifier) == already_selected)
            } else if candidate == UNNAMED_FIELD {
                // Only a text that changed with the selection shows that the field has
                // followed it. If the note shown before has the same text, nothing does.
                already_selected
                    || prior.is_none_or(|prior| {
                        prior
                            .unnamed_text
                            .as_ref()
                            .is_some_and(|before| !same_text(before, plaintext))
                    })
            } else {
                false
            };
            if corresponds {
                allow_use(desk, already_selected)?;
                if let Some(shown) = redrawing(desk.shown(deadline))? {
                    if shown.field.identifier == *candidate
                        && same_text(&shown.field.text, plaintext)
                        && only_id(&desk.selection(deadline)?, id)
                        && desk.now() < deadline
                    {
                        allow_use(desk, already_selected)?;
                        if desk.now() < deadline {
                            return Ok(shown);
                        }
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
    end: Instant,
) -> Result<Option<FieldReadback>, DeskError> {
    let deadline = (desk.now() + READBACK_TIME).min(end);
    while desk.now() < deadline {
        if !only_id(&desk.selection(deadline)?, id) {
            return Ok(None);
        }
        if let Some(shown) = redrawing(desk.shown(deadline))? {
            if shown.field.identifier != identifier {
                return Ok(None);
            }
            if plan.matches(&shown.field) {
                let plaintext = desk.plaintext(id, deadline)?;
                if same_text(&plaintext, &plan.expected_text) {
                    let observed = redrawing(desk.shown(deadline))?.filter(|again| {
                        again.field.identifier == identifier && plan.matches(&again.field)
                    });
                    if let Some(again) = observed {
                        if only_id(&desk.selection(deadline)?, id) && desk.now() <= deadline {
                            return Ok(Some(FieldReadback {
                                field: again.field,
                                plaintext,
                            }));
                        }
                    }
                    // One look in between can fall into a redraw. Only two looks that
                    // agree are a proof, so look again while there is time.
                }
            }
        }
        desk.pause(POLL.min(deadline.saturating_duration_since(desk.now())));
    }
    Ok(None)
}

fn restore<D: NotesDesk>(
    desk: &mut D,
    id: &str,
    selection: &[String],
    remembered: Option<Position<D::Element>>,
    already_selected: bool,
    deadline: Instant,
) {
    // Never steal the person's new selection or move the caret while they type.
    if allow_use(desk, already_selected).is_err()
        || !desk.selection(deadline).is_ok_and(|ids| only_id(&ids, id))
    {
        return;
    }
    if !already_selected
        && (allow_use(desk, false).is_err() || desk.select(selection, deadline).is_err())
    {
        return;
    }
    if let Some((before, caret)) =
        remembered.and_then(|before| before.caret.map(|caret| (before, caret)))
    {
        while desk.now() < deadline {
            if let Ok(Some(shown)) = desk.position(deadline) {
                // The changed note itself has another text now.
                if already_selected && shown.identifier == before.identifier
                    || shown.same_note(&before)
                {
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
