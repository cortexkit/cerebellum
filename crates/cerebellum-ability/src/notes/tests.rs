use std::time::{Duration, Instant};

use super::*;

fn field(text: &str, split: Option<usize>) -> Field {
    let len = text.encode_utf16().count();
    let mut runs = Vec::new();
    if let Some(at) = split {
        runs.push(Run {
            range: TextRange { start: 0, len: at },
            format: Format::default(),
        });
        runs.push(Run {
            range: TextRange {
                start: at,
                len: len - at,
            },
            format: Format {
                style_name: Some("Bold".into()),
                ..Format::default()
            },
        });
    } else if len != 0 {
        runs.push(Run {
            range: TextRange { start: 0, len },
            format: Format::default(),
        });
    }
    Field {
        identifier: "Note[id=one]".into(),
        text: text.into(),
        runs,
        caret: Some(TextRange { start: 0, len: 0 }),
    }
}

#[test]
fn exact_replacement_uses_utf16_code_units() {
    let note = field("😀 e\u{301} old", None);
    let planned = plan_change(
        &note,
        Change::Replace {
            old: "old",
            new: "new",
        },
    )
    .unwrap();
    assert_eq!(planned.range, TextRange { start: 6, len: 3 });
    assert!(planned.expected_text == "😀 e\u{301} new");
    let planned = plan_change(
        &note,
        Change::Replace {
            old: "e\u{301}",
            new: "é",
        },
    )
    .unwrap();
    assert_eq!(planned.range, TextRange { start: 3, len: 2 });
    assert_eq!(
        plan_change(&note, Change::Replace { old: "é", new: "" }).err(),
        Some(PlanError::TextNotFound)
    );
}

#[test]
fn append_and_replace_table() {
    for (text, change, expected) in [
        ("", Change::Append("a"), "a"),
        ("tail", Change::Append("a"), "tail\na"),
        ("tail\n", Change::Append("a"), "tail\na\n"),
        ("tail\n\n", Change::Append("a"), "tail\na\n"),
        ("\n", Change::Append("a"), "a\n"),
        (
            "a\u{fffc}b",
            Change::Replace { old: "b", new: "c" },
            "a\u{fffc}c",
        ),
    ] {
        let planned = plan_change(&field(text, None), change).unwrap();
        assert!(planned.expected_text == expected);
    }
    for (text, old, new, error) in [
        ("a a", "a", "z", PlanError::TextNotUnique),
        ("aaa", "aa", "z", PlanError::TextNotUnique),
        ("a\u{fffc}b", "a\u{fffc}", "", PlanError::Attachment),
        ("ab", "b", "\u{fffc}", PlanError::Attachment),
    ] {
        assert_eq!(
            plan_change(&field(text, None), Change::Replace { old, new }).err(),
            Some(error)
        );
    }
}

#[test]
fn mixed_replacement_is_refused_but_deletion_keeps_the_adjacent_runs() {
    let note = field("abcdef", Some(3));
    assert_eq!(
        plan_change(
            &note,
            Change::Replace {
                old: "cd",
                new: "x"
            }
        )
        .err(),
        Some(PlanError::MixedFormatting)
    );
    let planned = plan_change(&note, Change::Replace { old: "cd", new: "" }).unwrap();
    assert!(planned.expected_text == "abef");
    assert!(planned.matches(&field("abef", Some(2))));
    assert!(!planned.matches(&field("abef", None)));
}

#[test]
fn appending_to_a_checked_list_adds_an_unchecked_item() {
    let mut note = field("milk", None);
    let list = ListItem {
        kind: ListKind::Checklist,
        level: Some(0),
        checked: Some(true),
    };
    note.runs[0].format.list = Some(list.clone());
    let planned = plan_change(&note, Change::Append("bread")).unwrap();
    assert_eq!(planned.added_as, AddedAs::UncheckedItem);
    let mut after = field("milk\nbread", Some(5));
    after.runs[0].format.list = Some(list.clone());
    after.runs[1].format.list = Some(ListItem {
        checked: Some(false),
        ..list.clone()
    });
    assert!(planned.matches(&after));
    after.runs[1].format.list = Some(list);
    assert!(!planned.matches(&after));
}

/// `texts` one after another, each a run with its tick, or without a list.
fn listed(texts: &[(&str, Option<bool>)]) -> Field {
    let mut start = 0;
    let mut note = field("", None);
    for (text, ticked) in texts {
        note.text.push_str(text);
        let len = text.encode_utf16().count();
        note.runs.push(Run {
            range: TextRange { start, len },
            format: Format {
                list: ticked.map(|ticked| ListItem {
                    kind: ListKind::Checklist,
                    level: Some(0),
                    checked: Some(ticked),
                }),
                ..Format::default()
            },
        });
        start += len;
    }
    note
}

#[test]
fn an_item_added_behind_a_ticked_one_takes_the_rest_of_its_paragraph() {
    let ticked = listed(&[("milk\n", Some(true))]);
    let planned = plan_change(&ticked, Change::Append("bread")).unwrap();
    assert_eq!(planned.added_as, AddedAs::UncheckedItem);
    assert!(planned.matches(&listed(&[("milk\n", Some(true)), ("bread\n", Some(false))])));
    assert!(!planned.matches(&listed(&[("milk\nbread\n", Some(true))])));
    assert!(!planned.matches(&listed(&[
        ("milk\n", Some(false)),
        ("bread\n", Some(false))
    ])));
    assert!(!planned.matches(&listed(&[("milk\n", Some(true)), ("bread\n", None)])));

    let split = Change::Replace {
        old: "milk",
        new: "milk\nrye",
    };
    let planned = plan_change(&listed(&[("milk bread\napples\n", Some(true))]), split).unwrap();
    assert!(planned.matches(&listed(&[
        ("milk\n", Some(true)),
        ("rye bread\n", Some(false)),
        ("apples\n", Some(true)),
    ])));
    // The next item stays as it was.
    assert!(!planned.matches(&listed(&[
        ("milk\n", Some(true)),
        ("rye bread\napples\n", Some(false)),
    ])));
}

#[test]
fn text_added_in_an_empty_line_is_an_item_only_if_that_line_is_one() {
    for (line, added_as) in [(None, AddedAs::Text), (Some(false), AddedAs::UncheckedItem)] {
        let note = listed(&[("milk\n", Some(true)), ("\n", line)]);
        let planned = plan_change(&note, Change::Append("bread")).unwrap();
        assert_eq!(planned.added_as, added_as);
        assert!(planned.expected_text == "milk\nbread\n");
        assert!(planned.matches(&listed(&[("milk\n", Some(true)), ("bread\n", line)])));
    }
}

struct Fake {
    time: Instant,
    note: Field,
    selection: Vec<String>,
    keep_old_field: bool,
    /// The note that is not shown, on a Notes whose field has no name of its own.
    unnamed: Option<Field>,
    front_after_range: bool,
    change_after_range: bool,
    change_on_write: bool,
    corrupt_runs: bool,
    positioned: bool,
    writes: usize,
    /// How the next looks at the field fail while Notes redraws it after a write.
    redraws: Vec<Result<(), DeskError>>,
    /// How often the first look at the field fails, because Notes is still redrawing it.
    settling: usize,
}

impl Fake {
    fn new() -> Self {
        Self {
            time: Instant::now(),
            note: field("heading tail", Some(7)),
            selection: vec!["one".into()],
            keep_old_field: false,
            unnamed: None,
            front_after_range: false,
            change_after_range: false,
            change_on_write: false,
            corrupt_runs: false,
            positioned: false,
            writes: 0,
            redraws: Vec::new(),
            settling: 0,
        }
    }

    fn replace(&mut self, id: &str) -> Result<ChangeResult, DeskError> {
        change_field(
            self,
            id,
            Change::Replace {
                old: "tail",
                new: "end",
            },
            || true,
        )
    }
}

impl NotesDesk for Fake {
    type Element = ();

    fn now(&self) -> Instant {
        self.time
    }
    fn pause(&mut self, duration: Duration) {
        self.time += duration;
    }
    fn selection(&mut self, _: Instant) -> Result<Vec<String>, DeskError> {
        Ok(self.selection.clone())
    }
    fn select(&mut self, ids: &[String], _: Instant) -> Result<(), DeskError> {
        self.selection = ids.to_owned();
        if let Some(others) = &mut self.unnamed {
            // The field gets the other note's text and keeps its name.
            if !self.keep_old_field {
                std::mem::swap(&mut self.note, others);
            }
        } else if !self.keep_old_field {
            self.note.identifier = format!("Note[id={}]", ids[0]);
        }
        Ok(())
    }
    fn plaintext(&mut self, id: &str, _: Instant) -> Result<String, DeskError> {
        if let Some(other) = &self.unnamed {
            if !self.selection.iter().any(|shown| shown == id) {
                return Ok(other.text.clone());
            }
        }
        Ok(self.note.text.clone())
    }
    fn position(&mut self, _: Instant) -> Result<Option<Position<()>>, DeskError> {
        if self.settling > 0 {
            self.settling -= 1;
            return Err(DeskError::Unavailable);
        }
        Ok(Some(Position {
            element: (),
            identifier: self.note.identifier.clone(),
            unnamed_text: (self.note.identifier == UNNAMED_FIELD).then(|| self.note.text.clone()),
            caret: self.note.caret,
        }))
    }
    fn shown(&mut self, _: Instant) -> Result<Option<Shown<()>>, DeskError> {
        if self.writes > 0 {
            if let Some(look) = self.redraws.pop() {
                return look.map(|()| None);
            }
        }
        Ok(Some(Shown {
            element: (),
            field: self.note.clone(),
        }))
    }
    fn front_idle(&mut self) -> Result<Option<Duration>, DeskError> {
        Ok((self.front_after_range && self.positioned).then_some(Duration::ZERO))
    }
    fn set_range(&mut self, _: &(), range: TextRange, _: Instant) -> Result<(), DeskError> {
        self.note.caret = Some(range);
        if !self.positioned && self.change_after_range {
            self.note.identifier = "Note[id=other]".into();
        }
        self.positioned = true;
        Ok(())
    }
    fn write_once(
        &mut self,
        _: &(),
        plan: &EditPlan,
        _: Instant,
        issued: impl FnOnce(),
    ) -> Result<(), DeskError> {
        issued();
        self.writes += 1;
        let mut after = field(&plan.expected_text, Some(7));
        after.identifier.clone_from(&self.note.identifier);
        after.caret = Some(TextRange { start: 10, len: 0 });
        if self.corrupt_runs {
            after.runs[0].format.style_name = Some("Lost heading".into());
        }
        if self.change_on_write {
            after.identifier = "Note[id=other]".into();
        }
        self.note = after;
        Ok(())
    }
}

#[test]
fn switched_selection_with_equal_text_needs_a_different_field_identifier() {
    let mut fake = Fake {
        keep_old_field: true,
        ..Fake::new()
    };
    assert_eq!(fake.replace("two"), Err(DeskError::FieldNotFound));
    assert_eq!(fake.writes, 0);
    assert_eq!(fake.selection, ["one"]);
}

/// Before macOS 27 the field of every note has the same name.
fn before_27(other: &str) -> Fake {
    let mut fake = Fake::new();
    let mut note = field(other, Some(7));
    note.identifier = UNNAMED_FIELD.into();
    fake.note.identifier = UNNAMED_FIELD.into();
    fake.unnamed = Some(note);
    fake
}

#[test]
fn an_unnamed_field_that_changed_its_text_with_the_selection_is_written() {
    let mut fake = before_27("another tail");
    let caret = fake.note.caret;
    assert_eq!(fake.replace("two"), Ok(ChangeResult::Done(AddedAs::Text)));
    assert_eq!(fake.selection, ["one"]);
    assert_eq!(fake.note.text, "heading tail");
    assert_eq!(fake.note.caret, caret);
    assert_eq!(fake.unnamed.unwrap().text, "another end");
}

#[test]
fn an_unnamed_field_is_not_written_when_both_notes_have_the_same_text() {
    let mut fake = before_27("heading tail");
    assert_eq!(fake.replace("two"), Err(DeskError::FieldNotFound));
    assert_eq!(fake.writes, 0);
    assert_eq!(fake.selection, ["one"]);
}

#[test]
fn an_unnamed_field_that_still_shows_the_previous_note_is_not_written() {
    let mut fake = Fake {
        keep_old_field: true,
        ..before_27("another tail")
    };
    assert_eq!(fake.replace("two"), Err(DeskError::FieldNotFound));
    assert_eq!(fake.writes, 0);
}

#[test]
fn a_field_changed_after_positioning_is_not_written() {
    let mut fake = Fake {
        change_after_range: true,
        ..Fake::new()
    };
    assert_eq!(fake.replace("one"), Err(DeskError::FieldChanged));
    assert_eq!(fake.writes, 0);
}

#[test]
fn a_field_changed_during_the_write_is_uncertain_even_with_matching_text() {
    let mut fake = Fake {
        change_on_write: true,
        ..Fake::new()
    };
    assert_eq!(fake.replace("one"), Ok(ChangeResult::Uncertain));
    assert_eq!(fake.writes, 1);
}

#[test]
fn a_redraw_before_the_first_look_is_waited_for_but_not_forever() {
    let mut fake = Fake {
        settling: 3,
        ..Fake::new()
    };
    assert_eq!(fake.replace("one"), Ok(ChangeResult::Done(AddedAs::Text)));

    let mut fake = Fake {
        settling: usize::MAX,
        ..Fake::new()
    };
    assert_eq!(fake.replace("one"), Err(DeskError::Unavailable));
    assert_eq!(fake.writes, 0);
}

#[test]
fn a_redraw_during_the_readback_does_not_leave_the_result_open() {
    for look in [Ok(()), Err(DeskError::Unavailable)] {
        let mut fake = Fake {
            redraws: vec![look; 3],
            ..Fake::new()
        };
        assert_eq!(
            fake.replace("one"),
            Ok(ChangeResult::Done(AddedAs::Text)),
            "{look:?}"
        );
        assert_eq!(fake.writes, 1);
    }
}

#[test]
fn readback_compares_unchanged_runs_even_when_both_texts_match() {
    let mut fake = Fake {
        corrupt_runs: true,
        ..Fake::new()
    };
    assert_eq!(fake.replace("one"), Ok(ChangeResult::Uncertain));
    assert_eq!(fake.writes, 1);
}

#[test]
fn new_front_input_after_positioning_prevents_the_write() {
    let mut fake = Fake {
        front_after_range: true,
        ..Fake::new()
    };
    assert_eq!(fake.replace("one"), Err(DeskError::NotesInUse));
    assert_eq!(fake.writes, 0);
}

#[test]
fn matching_readback_is_done_and_restores_selection_and_caret() {
    let mut fake = Fake::new();
    let caret = fake.note.caret;
    assert_eq!(fake.replace("two"), Ok(ChangeResult::Done(AddedAs::Text)));
    assert_eq!(fake.writes, 1);
    assert_eq!(fake.selection, ["one"]);
    assert_eq!(fake.note.caret, caret);
}
