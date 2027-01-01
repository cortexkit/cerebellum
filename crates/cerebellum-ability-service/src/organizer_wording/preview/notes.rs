use cerebellum_ability::helper_server::pim_changes::{NoteListItem, NotePreview, NoteValues};
use unicode_segmentation::UnicodeSegmentation;

use super::*;

impl Preview<'_> {
    pub(super) fn notes_text(
        &self,
        mut head: Vec<String>,
        before: Option<&ItemValues>,
        after: Option<&ItemValues>,
    ) -> Shown<RenderedPreview> {
        let Some(ItemValues::Note(NoteValues { title, change })) = before.or(after) else {
            return Err(PreviewError::Unknown);
        };
        // As with an event or a reminder: only a new one has no name of its own yet.
        let named = match self.change.operation() {
            Operation::NotesCreate => "Title",
            _ => "Note",
        };
        head.push(Value::text(title).after(named));
        let mut sections = vec![head.join("\n")];
        let mut notes = Vec::new();
        match (self.change.operation(), change) {
            (Operation::NotesCreate, NotePreview::Create { body }) => {
                sections.push(Value::text(body).after("Body"))
            }
            (Operation::NotesAppend, NotePreview::Append { added, as_item }) => {
                sections.push(Value::text(added).after("Add at the end"));
                if let Some(item) = as_item {
                    push_note(
                        &mut sections,
                        &mut notes,
                        match item {
                            NoteListItem::ListItem => Phrase::AddedAsAListItem,
                            NoteListItem::UntickedItem => Phrase::AddedAsAnUntickedItem,
                        },
                    );
                }
            }
            (Operation::NotesEdit, NotePreview::Edit { before, after }) => sections.push(
                difference("Passage", &Value::text(before), &Value::text(after)),
            ),
            (Operation::NotesDelete, NotePreview::Delete { changed_ms, text }) => {
                return self.delete_text(sections, *changed_ms, text)
            }
            _ => return Err(PreviewError::Unknown),
        }
        if let (true, Some(zone)) = (self.shows_a_time.get(), self.zone) {
            sections.push(format!("Time zone: {}", zone.name().replace('_', " ")));
        }
        finish(sections, notes)
    }

    fn delete_text(
        &self,
        mut sections: Vec<String>,
        changed_ms: Option<i64>,
        text: &Text,
    ) -> Shown<RenderedPreview> {
        if let Some(ms) = changed_ms.and_then(WholeSecondMs::new) {
            sections.push(format!("Last changed: {}", self.moment(ms)?));
        }
        let retention = Phrase::NotesKeepsRecentlyDeleted;
        let mut tail = vec![retention.english()];
        if let (true, Some(zone)) = (self.shows_a_time.get(), self.zone) {
            tail.push(format!("Time zone: {}", zone.name().replace('_', " ")));
        }
        let show = |text: &str, omitted: usize| {
            let mut shown = format!(
                "{}\n\n{}",
                sections.join("\n\n"),
                Value::text(&Text::new(Some(text))).after("Text")
            );
            if omitted > 0 {
                let _ = write!(shown, "\n{omitted} more characters aren't shown here.");
            }
            shown.push_str("\n\n");
            shown.push_str(&tail.join("\n\n"));
            shown
        };
        let text = fit_delete(text.as_str(), show).ok_or(PreviewError::TooLarge)?;
        Ok(RenderedPreview {
            text,
            notes: vec![retention],
        })
    }
}

fn fit_delete(text: &str, show: impl Fn(&str, usize) -> String) -> Option<String> {
    if let Some(all) = within_limit(show(text, 0)) {
        return Some(all);
    }
    let total = text.chars().count();
    let mut count = 0;
    let mut prefixes = vec![(0, 0)];
    for (offset, cluster) in text.grapheme_indices(true) {
        count += cluster.chars().count();
        if count > 20_000 {
            break;
        }
        prefixes.push((offset + cluster.len(), count));
    }
    // The preview grows at least as fast as the omitted count's digits shrink.
    let fit = prefixes
        .partition_point(|&(end, count)| show(&text[..end], total - count).len() <= MAX_BYTES);
    let &(end, count) = prefixes.get(fit.checked_sub(1)?)?;
    within_limit(show(&text[..end], total - count))
}

#[cfg(test)]
#[test]
fn notes_delete_preview_fits_whole_or_counts_exactly_without_breaking_a_grapheme() {
    let show = |text: &str, omitted| format!("{}\n{omitted}", quoted(text));
    let shorter = "a".repeat(21_000);
    assert_eq!(fit_delete(&shorter, show), Some(show(&shorter, 0)));

    let prefix = "a".repeat(19_999);
    let long = format!("{prefix}e\u{301}{}", "\n".repeat(40_000));
    assert_eq!(fit_delete(&long, show), Some(show(&prefix, 40_002)));

    let long = "\n".repeat(20_001);
    let shown = fit_delete(&long, show).unwrap();
    let included = shown.matches("\n    ").count();
    assert!(included < 20_000);
    assert_eq!(shown, show(&long[..included], 20_001 - included));
    assert!(show(&long[..included + 1], 20_000 - included).len() > MAX_BYTES);
}
