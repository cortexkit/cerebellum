use cerebellum_ability::helper_server::pim_changes::{NoteListItem, NotePreview};

use super::*;

fn title(facts: &NoteSummary, text: &str) -> Text {
    Text::new(text.lines().next().or(facts.title.as_deref()))
}

pub(super) fn delete(facts: &NoteSummary, plain: &str) -> NoteValues {
    NoteValues {
        title: title(facts, plain),
        change: NotePreview::Delete {
            changed_ms: facts.changed_ms,
            text: Text::new(Some(plain)),
        },
    }
}

pub(super) fn edit(
    facts: &NoteSummary,
    field: &Field,
    change: &Change,
    plan: &EditPlan,
) -> Result<NoteValues> {
    let preview = match change.data() {
        ChangeData::AppendText(added) => NotePreview::Append {
            added: Text::new(Some(added)),
            as_item: match plan.added_as {
                notes::AddedAs::Text => None,
                notes::AddedAs::BulletedItem | notes::AddedAs::NumberedItem => {
                    Some(NoteListItem::ListItem)
                }
                notes::AddedAs::UncheckedItem => Some(NoteListItem::UntickedItem),
            },
        },
        ChangeData::ReplaceText { old, new } => {
            // The plan uses UTF-16 for AX. Locate the exact start in Rust's
            // string so the preview never splits a non-ASCII character.
            let mut offsets = field.text.char_indices().scan(0, |units, (offset, ch)| {
                let at = *units;
                *units += ch.len_utf16();
                Some((at, offset))
            });
            let start = offsets
                .find(|(at, _)| *at == plan.range.start)
                .map(|(_, offset)| offset)
                .ok_or_else(|| refused("item_unverifiable"))?;
            let before = field
                .text
                .get(..start)
                .ok_or_else(|| refused("item_unverifiable"))?;
            let after = field
                .text
                .get(start + old.len()..)
                .ok_or_else(|| refused("item_unverifiable"))?;
            let left = before.rsplit('\n').next().unwrap_or_default();
            let right = after.split('\n').next().unwrap_or_default();
            let context = left.chars().count() + right.chars().count();
            let crop = context + old.chars().count().max(new.chars().count()) > 4_000;
            let left_cut = crop && left.chars().count() > 600;
            let right_cut = crop && right.chars().count() > 600;
            let left = if left_cut {
                &left[left.char_indices().rev().nth(599).map_or(0, |(at, _)| at)..]
            } else {
                left
            };
            let right = if right_cut {
                &right[..right
                    .char_indices()
                    .nth(600)
                    .map_or(right.len(), |(at, _)| at)]
            } else {
                right
            };
            let around = |passage: &str| {
                let prefix = if left_cut { "…" } else { "" };
                let suffix = if right_cut { "…" } else { "" };
                Text::new(Some(&format!("{prefix}{left}{passage}{right}{suffix}")))
            };
            NotePreview::Edit {
                before: around(old),
                after: around(new),
            }
        }
        _ => return Err(refused("internal_error")),
    };
    Ok(NoteValues {
        title: title(facts, &field.text),
        change: preview,
    })
}
