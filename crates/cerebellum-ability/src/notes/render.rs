use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

use super::{Field, ListKind};
use crate::{caps::BODY_BYTES, items::NoteObject};

pub fn fold_search_text(text: &str) -> String {
    text.nfd()
        .filter(|&ch| !is_combining_mark(ch))
        .flat_map(char::to_lowercase)
        .flat_map(|ch| match ch {
            'ß' => [Some('s'), Some('s')],
            'ς' => [Some('σ'), None],
            _ => [Some(ch), None],
        })
        .flatten()
        .collect()
}

/// Render only structure that Notes reported for the field. A run's offsets are
/// UTF-16, not bytes or Rust character indices.
pub fn render_field(field: &Field) -> (String, Vec<NoteObject>) {
    let mut text = String::new();
    let mut contains = Vec::new();
    let mut runs = field.runs.iter().peekable();
    let mut offset = 0;
    let mut line_start = true;
    for ch in field.text.chars() {
        while runs
            .peek()
            .is_some_and(|run| run.range.end().is_some_and(|end| end <= offset))
        {
            runs.next();
        }
        let format = runs
            .peek()
            .filter(|run| run.range.start <= offset)
            .map(|run| &run.format);
        offset += ch.len_utf16();

        if line_start {
            if let Some(item) = format.and_then(|format| format.list.as_ref()) {
                let marker = match (item.kind, item.checked) {
                    (ListKind::Bulleted, _) => Some("- "),
                    (ListKind::Numbered, _) => Some("1. "),
                    (ListKind::Checklist, Some(false)) => Some("[ ] "),
                    (ListKind::Checklist, Some(true)) => Some("[x] "),
                    _ => None,
                };
                if let Some(marker) = marker {
                    // Bound expansion by indentation even if a run reports an
                    // impossible nesting depth. Leave room to mark a truncation.
                    let spaces = (item.level.unwrap_or(0) as usize)
                        .saturating_mul(2)
                        .min((BODY_BYTES + 1).saturating_sub(text.len()));
                    text.extend(std::iter::repeat_n(' ', spaces));
                    push(&mut text, marker);
                }
            }
        }
        line_start = ch == '\n';

        if let Some(attachment) = format
            .and_then(|format| format.attachment.as_ref())
            .filter(|_| ch == '\u{fffc}')
        {
            let kind = if let Some(cells) = &attachment.cells {
                push(&mut text, "[table]");
                for row in cells {
                    push(&mut text, "\n");
                    for (i, cell) in row.iter().enumerate() {
                        if i != 0 {
                            push(&mut text, " | ");
                        }
                        push(&mut text, cell);
                    }
                }
                NoteObject::Table
            } else {
                push(&mut text, "[attachment]");
                NoteObject::Attachment
            };
            if !contains.contains(&kind) {
                contains.push(kind);
            }
        } else if text.len() <= BODY_BYTES {
            text.push(ch);
        }
    }
    (text, contains)
}

fn push(text: &mut String, more: &str) {
    let remaining = (BODY_BYTES + 4).saturating_sub(text.len());
    if text.len() <= BODY_BYTES {
        text.push_str(&more[..more.floor_char_boundary(remaining.min(more.len()))]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::{Attachment, Format, ListItem, Run, TextRange};

    #[test]
    fn notes_render_uses_utf16_runs_and_only_reported_structure() {
        let list = |kind, level, checked| Format {
            list: Some(ListItem {
                kind,
                level: Some(level),
                checked,
            }),
            ..Default::default()
        };
        let attachment = |cells| Format {
            attachment: Some(Attachment {
                kind: String::new(),
                cells,
            }),
            ..Default::default()
        };
        let mut start = 0;
        let parts = [
            ("Title 📝\n", Format::default()),
            ("Pick up\n", list(ListKind::Bulleted, 0, None)),
            ("One\n", list(ListKind::Numbered, 1, None)),
            ("Done\n", list(ListKind::Checklist, 0, Some(true))),
            ("Next\n", list(ListKind::Checklist, 0, Some(false))),
            ("Unknown\n", list(ListKind::Unknown, 0, None)),
            (
                "\u{fffc}",
                attachment(Some(vec![vec!["a".into(), "b".into()]])),
            ),
            ("\n", Format::default()),
            ("\u{fffc}", attachment(None)),
        ];
        let text = parts.iter().map(|(text, _)| *text).collect::<String>();
        let runs = parts
            .into_iter()
            .map(|(text, format)| {
                let len = text.encode_utf16().count();
                let run = Run {
                    range: TextRange { start, len },
                    format,
                };
                start += len;
                run
            })
            .collect();
        let (text, contains) = render_field(&Field {
            text,
            runs,
            identifier: String::new(),
            caret: None,
        });
        assert_eq!(text, "Title 📝\n- Pick up\n  1. One\n[x] Done\n[ ] Next\nUnknown\n[table]\na | b\n[attachment]");
        assert_eq!(contains, [NoteObject::Table, NoteObject::Attachment]);
        assert_eq!(
            fold_search_text("École Straße ΟΣ"),
            fold_search_text("ecole STRASSE ος")
        );
    }
}
