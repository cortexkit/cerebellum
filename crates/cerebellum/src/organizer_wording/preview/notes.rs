use cerebellum_ability::helper_server::pim_changes::{NoteListItem, NotePreview, NoteValues};

use super::*;

impl Preview<'_> {
    pub(super) fn notes_text(
        &self,
        mut head: Vec<String>,
        before: Option<&ItemValues>,
        after: Option<&ItemValues>,
    ) -> Shown<String> {
        let Some(ItemValues::Note(NoteValues { title, change })) = before.or(after) else {
            return Err(PreviewError::Unknown);
        };
        head.push(Value::text(title).after("Title"));
        let mut sections = vec![head.join("\n")];
        match (self.change.operation(), change) {
            (Operation::NotesCreate, NotePreview::Create { body }) => {
                sections.push(Value::text(body).after("Body"))
            }
            (Operation::NotesAppend, NotePreview::Append { added, as_item }) => {
                sections.push(Value::text(added).after("Add at the end"));
                if let Some(item) = as_item {
                    sections.push(
                        match item {
                            NoteListItem::ListItem => "Added as a list item.",
                            NoteListItem::UntickedItem => "Added as an unticked item.",
                        }
                        .into(),
                    );
                }
            }
            (Operation::NotesEdit, NotePreview::Edit { before, after }) => sections.push(
                difference("Passage", &Value::text(before), &Value::text(after)),
            ),
            (
                Operation::NotesDelete,
                NotePreview::Delete {
                    changed_ms,
                    text,
                    omitted,
                },
            ) => {
                let mut lines = Vec::new();
                if let Some(ms) = changed_ms.and_then(WholeSecondMs::new) {
                    lines.push(format!("Last changed: {}", self.moment(ms)?));
                }
                lines.push(Value::text(text).after("Text"));
                if *omitted > 0 {
                    lines.push(format!("{omitted} more characters aren't shown here."));
                }
                sections.push(lines.join("\n"));
                sections.push("Notes keeps it in Recently Deleted for up to 30 days.".into());
            }
            _ => return Err(PreviewError::Unknown),
        }
        if let (true, Some(zone)) = (self.shows_a_time.get(), self.zone) {
            sections.push(format!("Time zone: {}", zone.name().replace('_', " ")));
        }
        within_limit(sections.join("\n\n")).ok_or(PreviewError::TooLarge)
    }
}
