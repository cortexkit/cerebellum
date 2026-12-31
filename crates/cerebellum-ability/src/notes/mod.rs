//! Host-neutral rules for reading and changing the shown Notes text field.

mod change;
mod desk;
mod render;
#[cfg(any(test, all(notes_reviewed, organizer_changes_reviewed)))]
pub mod revision;

pub use change::{plan_change, AddedAs, Change, EditPlan, PlanError};
pub use desk::{
    change_field, read_field, read_field_until, ChangeResult, DeskError, FieldReadback, NotesDesk,
    Position, Shown, UNNAMED_FIELD,
};
#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
pub use desk::{with_change_field, HeldField};
pub use render::{fold_search_text, render_field};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextRange {
    pub start: usize,
    pub len: usize,
}

impl TextRange {
    fn end(self) -> Option<usize> {
        self.start.checked_add(self.len)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListKind {
    Bulleted,
    Numbered,
    Checklist,
    Unknown,
}

#[derive(Clone, Eq, PartialEq)]
pub struct ListItem {
    pub kind: ListKind,
    pub level: Option<u32>,
    pub checked: Option<bool>,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Attachment {
    pub kind: String,
    pub cells: Option<Vec<Vec<String>>>,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct Format {
    pub style_name: Option<String>,
    pub list: Option<ListItem>,
    pub attachment: Option<Attachment>,
    /// Opaque attributes such as font, emphasis, links and colour. Two runs
    /// with the same named style can differ in these attributes.
    pub appearance: Vec<(String, String)>,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Run {
    pub range: TextRange,
    pub format: Format,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Field {
    pub identifier: String,
    pub text: String,
    /// The observed formatting partitions the UTF-16 text without gaps.
    pub runs: Vec<Run>,
    pub caret: Option<TextRange>,
}

#[cfg(test)]
mod tests;
