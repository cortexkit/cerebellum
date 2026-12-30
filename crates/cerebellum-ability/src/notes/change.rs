use super::{Field, Format, ListKind, Run, TextRange};

const OBJECT: char = '\u{fffc}';

pub enum Change<'a> {
    Append(&'a str),
    Replace { old: &'a str, new: &'a str },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AddedAs {
    Text,
    BulletedItem,
    NumberedItem,
    UncheckedItem,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanError {
    EmptyChange,
    TextNotFound,
    TextNotUnique,
    Attachment,
    MixedFormatting,
    UnknownFormatting,
}

pub struct EditPlan {
    pub range: TextRange,
    pub replacement: String,
    pub expected_text: String,
    /// Only the portions inherited from the old text must match exactly.
    /// Inserted text can have new run boundaries or formatting.
    pub expected_runs: Vec<Run>,
    pub added_as: AddedAs,
    new_list_items: Vec<(usize, super::ListItem)>,
}

pub fn plan_change(field: &Field, change: Change<'_>) -> Result<EditPlan, PlanError> {
    let total = units(&field.text);
    if !complete_runs(field, total) {
        return Err(PlanError::UnknownFormatting);
    }
    let (start, end, replacement, item_start) = match change {
        Change::Append(text) => {
            if text.is_empty() {
                return Err(PlanError::EmptyChange);
            }
            let newline = !field.text.is_empty() && !field.text.ends_with('\n');
            let replacement = if newline {
                format!("\n{text}")
            } else {
                text.to_owned()
            };
            (
                field.text.len(),
                field.text.len(),
                replacement,
                Some(usize::from(newline)),
            )
        }
        Change::Replace { old, new } => {
            if old.is_empty() {
                return Err(PlanError::EmptyChange);
            }
            // Count overlaps too. "aa" is not unique in "aaa".
            let start = field.text.find(old).ok_or(PlanError::TextNotFound)?;
            let next = start + old.chars().next().ok_or(PlanError::EmptyChange)?.len_utf8();
            if field.text[next..].contains(old) {
                return Err(PlanError::TextNotUnique);
            }
            (start, start + old.len(), new.to_owned(), None)
        }
    };
    let removed = &field.text[start..end];
    if removed.contains(OBJECT) || replacement.contains(OBJECT) {
        return Err(PlanError::Attachment);
    }
    let range = TextRange {
        start: units(&field.text[..start]),
        len: units(removed),
    };
    let after = range.start + range.len;
    let inserted = units(&replacement);

    let mut touched = field
        .runs
        .iter()
        .filter(|r| range.len != 0 && r.range.start < after && run_end(r) > range.start);
    if let Some(first) = touched.next() {
        let all: Vec<_> = std::iter::once(first).chain(touched).collect();
        if all.iter().any(|r| r.format.attachment.is_some()) {
            return Err(PlanError::Attachment);
        }
        if inserted != 0 && all.iter().any(|r| r.format != first.format) {
            return Err(PlanError::MixedFormatting);
        }
    }

    let mut expected_text = field.text.clone();
    expected_text.replace_range(start..end, &replacement);
    let mut expected_runs = Vec::new();
    for r in &field.runs {
        push_run(
            &mut expected_runs,
            r.range.start,
            run_end(r).min(range.start),
            &r.format,
        );
        let suffix = r.range.start.max(after);
        if suffix < run_end(r) {
            push_run(
                &mut expected_runs,
                range.start + inserted + (suffix - after),
                range.start + inserted + (run_end(r) - after),
                &r.format,
            );
        }
    }

    let mut added_as = AddedAs::Text;
    let mut new_list_items = Vec::new();
    // At a paragraph end the last character can be a separator. Use the
    // paragraph's content, not the separator's formatting, when it has any.
    let previous = field.text[..start]
        .strip_suffix('\n')
        .unwrap_or(&field.text[..start]);
    let list_at = if range.len != 0 {
        Some(start)
    } else {
        previous.char_indices().next_back().map(|(i, _)| i)
    };
    if let Some(byte) = list_at {
        let from = units(&field.text[..byte]);
        let list = field
            .runs
            .iter()
            .find(|r| r.range.start <= from && from < run_end(r))
            .and_then(|r| r.format.list.as_ref());
        if let Some(list) = list {
            let new_items_at = item_start.or_else(|| replacement.find('\n').map(|i| i + 1));
            if let Some(at) = new_items_at {
                let mut expected = list.clone();
                added_as = match list.kind {
                    ListKind::Bulleted => AddedAs::BulletedItem,
                    ListKind::Numbered => AddedAs::NumberedItem,
                    ListKind::Checklist => {
                        expected.checked = Some(false);
                        AddedAs::UncheckedItem
                    }
                    ListKind::Unknown => return Err(PlanError::UnknownFormatting),
                };
                let mut offset = range.start + units(&replacement[..at]);
                for line in replacement[at..].split_inclusive('\n') {
                    if !line.trim_end_matches('\n').is_empty() {
                        new_list_items.push((offset, expected.clone()));
                    }
                    offset += units(line);
                }
            }
        }
    }
    Ok(EditPlan {
        range,
        replacement,
        expected_text,
        expected_runs,
        added_as,
        new_list_items,
    })
}

impl EditPlan {
    pub(super) fn matches(&self, field: &Field) -> bool {
        if field.text != self.expected_text || !complete_runs(field, units(&field.text)) {
            return false;
        }
        for expected in &self.expected_runs {
            let first = field
                .runs
                .partition_point(|r| run_end(r) <= expected.range.start);
            let overlaps = field.runs[first..]
                .iter()
                .take_while(|r| r.range.start < run_end(expected));
            if !overlaps.into_iter().all(|r| r.format == expected.format) {
                return false;
            }
        }
        self.new_list_items.iter().all(|(at, item)| {
            field.runs.iter().any(|r| {
                r.range.start <= *at && *at < run_end(r) && r.format.list.as_ref() == Some(item)
            })
        })
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn run_end(run: &Run) -> usize {
    // All reads are checked by complete_runs before use.
    run.range.start + run.range.len
}

fn complete_runs(field: &Field, total: usize) -> bool {
    let mut end = 0;
    for run in &field.runs {
        if run.range.start != end || run.range.len == 0 {
            return false;
        }
        let Some(next) = run.range.end() else {
            return false;
        };
        end = next;
    }
    end == total
}

fn push_run(runs: &mut Vec<Run>, start: usize, end: usize, format: &Format) {
    if start < end {
        runs.push(Run {
            range: TextRange {
                start,
                len: end - start,
            },
            format: format.clone(),
        });
    }
}
