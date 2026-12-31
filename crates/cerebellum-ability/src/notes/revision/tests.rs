use super::*;
use crate::notes::{Attachment, Format, ListItem, Run, TextRange};

fn field(checked: bool) -> Field {
    Field {
        identifier: "field".into(),
        text: "Milk".into(),
        runs: vec![Run {
            range: TextRange { start: 0, len: 4 },
            format: Format {
                list: Some(ListItem {
                    kind: ListKind::Checklist,
                    level: Some(0),
                    checked: Some(checked),
                }),
                ..Format::default()
            },
        }],
        caret: None,
    }
}

#[test]
fn revision_comparison_requires_exactly_the_parts_each_operation_can_verify() {
    let unchecked = for_note("note", "folder", Some(10), "Milk", Some(&field(false)));
    let checked = for_note("note", "folder", Some(10), "Milk", Some(&field(true)));
    let plain = for_note("note", "folder", Some(10), "Milk", None);
    let changed = for_note("note", "folder", Some(11), "Milk", None);
    assert!(plain.ends_with(".-"));
    for (want, fresh, delete, field) in [
        (&unchecked, &unchecked, Comparison::Same, Comparison::Same),
        (&unchecked, &checked, Comparison::Same, Comparison::Stale),
        (&unchecked, &plain, Comparison::Same, Comparison::Stale),
        (
            &plain,
            &unchecked,
            Comparison::Same,
            Comparison::TicksNotRead,
        ),
        (&plain, &plain, Comparison::Same, Comparison::TicksNotRead),
        (&unchecked, &changed, Comparison::Stale, Comparison::Stale),
        (
            &plain,
            &changed,
            Comparison::Stale,
            Comparison::TicksNotRead,
        ),
    ] {
        assert_eq!(compare(Operation::NotesDelete, want, fresh), delete);
        for operation in [Operation::NotesAppend, Operation::NotesEdit] {
            assert_eq!(compare(operation, want, fresh), field);
        }
    }
    for malformed in ["", "n1.bad.-", "n1.bad.bad.extra", &format!("{unchecked}.")] {
        for operation in [
            Operation::NotesDelete,
            Operation::NotesAppend,
            Operation::NotesEdit,
        ] {
            assert_eq!(compare(operation, malformed, &unchecked), Comparison::Stale);
            assert_eq!(compare(operation, &plain, malformed), Comparison::Stale);
        }
    }
}

#[test]
fn different_places_text_dates_and_run_structures_change_their_revision_part() {
    let first = for_note("note", "folder", Some(10), "Milk", None);
    for other in [
        for_note("another", "folder", Some(10), "Milk", None),
        for_note("note", "another", Some(10), "Milk", None),
        for_note("note", "folder", None, "Milk", None),
        for_note("note", "folder", Some(10), "Milk\n", None),
    ] {
        assert_eq!(
            compare(Operation::NotesDelete, &first, &other),
            Comparison::Stale
        );
    }
    let base = field(false);
    let revision = |field: &Field| for_note("note", "folder", Some(10), "Milk", Some(field));
    let first = revision(&base);
    for edit in [
        |r: &mut Run| r.range.len += 1,
        |r: &mut Run| r.format.list.as_mut().unwrap().kind = ListKind::Numbered,
        |r: &mut Run| r.format.list.as_mut().unwrap().level = Some(1),
        |r: &mut Run| {
            r.format.attachment = Some(Attachment {
                kind: "table".into(),
                cells: None,
            })
        },
    ] {
        let mut other = base.clone();
        edit(&mut other.runs[0]);
        assert_eq!(
            compare(Operation::NotesEdit, &first, &revision(&other)),
            Comparison::Stale
        );
        assert_eq!(
            compare(Operation::NotesDelete, &first, &revision(&other)),
            Comparison::Same
        );
    }
}
