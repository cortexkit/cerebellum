use std::{cell::Cell, time::Duration};

use cerebellum_ability::{validate_args, validate_scope};

use super::*;

struct Fake<'a> {
    events: Vec<&'static str>,
    container: Option<&'static str>,
    moved_to: Option<&'static str>,
    moves_in_field: bool,
    locked: bool,
    locks_after_text: bool,
    stop_after_text: Option<&'a Cell<bool>>,
    field: NoteTicksReason,
    shown: Option<Field>,
    rows: usize,
    text: String,
}

impl Default for Fake<'_> {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            container: Some("picked"),
            moved_to: None,
            moves_in_field: false,
            locked: false,
            locks_after_text: false,
            stop_after_text: None,
            field: NoteTicksReason::NotesInUse,
            shown: None,
            rows: 0,
            text: "Title\nCrème brûlée".into(),
        }
    }
}

impl Session for Fake<'_> {
    fn folders(&mut self, _: Instant) -> Result<Vec<Folder>, Refusal> {
        self.events.push("folders");
        Ok(["picked", "other", "child"]
            .map(|id| Folder {
                id: id.into(),
                raw_id: id.into(),
                title: id.into(),
                account: "Account".into(),
                #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
                account_id: "account".into(),
                picker_detail: if id == "child" {
                    "Account › picked"
                } else {
                    "Account"
                }
                .into(),
                shared: None,
            })
            .into())
    }

    fn container(&mut self, _: &str, _: Instant) -> Result<Option<String>, Refusal> {
        self.events.push("container");
        Ok(self.container.map(str::to_owned))
    }

    fn locked(&mut self, _: &str, _: Instant) -> Result<bool, Refusal> {
        self.events.push("lock");
        Ok(self.locked)
    }

    fn facts(&mut self, id: &str, _: Instant) -> Result<NoteSummary, Refusal> {
        self.events.push("facts");
        Ok(NoteSummary {
            id: id.into(),
            title: Some("Title".into()),
            ..Default::default()
        })
    }

    fn text(&mut self, _: &str, _: Instant) -> Result<String, Refusal> {
        self.events.push("text");
        if self.moved_to.is_some() && !self.moves_in_field {
            self.container = self.moved_to;
        }
        if self.locks_after_text {
            self.locked = true;
        }
        if let Some(stop) = self.stop_after_text {
            stop.set(true);
        }
        Ok(self.text.clone())
    }

    fn field(
        &mut self,
        _: &str,
        _: &str,
        _: Instant,
    ) -> Result<Result<Field, NoteTicksReason>, Refusal> {
        self.events.push("field");
        if self.moves_in_field {
            self.container = self.moved_to;
        }
        Ok(self.shown.clone().ok_or(self.field))
    }

    fn flags(&mut self, _: &str, _: Instant) -> Result<Vec<Flag>, Refusal> {
        Ok((0..self.rows)
            .map(|i| Flag {
                id: i.to_string(),
                direct_member: i != 2,
                locked: i == 1,
            })
            .collect())
    }

    fn summaries(&mut self, _: &str, _: Instant) -> Result<Vec<NoteSummary>, Refusal> {
        Ok((3..self.rows)
            .chain([0])
            .map(|i| NoteSummary {
                id: i.to_string(),
                title: Some("Title".into()),
                changed_ms: Some(i as i64),
                ..Default::default()
            })
            .collect())
    }

    fn texts(&mut self, _: &str, _: Instant) -> Result<Vec<(String, String)>, Refusal> {
        Ok((3..self.rows)
            .chain([0])
            .map(|i| (i.to_string(), self.text.clone()))
            .collect())
    }
}

fn call(
    source: &mut Fake<'_>,
    op: &str,
    args: Value,
    picks: &[&str],
    stopped: impl Fn() -> bool,
) -> Result<Option<Value>, Refusal> {
    read(
        source,
        op,
        &validate_args(Token::Notes, op, &args).unwrap(),
        &validate_scope(Token::Notes, &json!({"folder": picks})).unwrap(),
        Instant::now() + Duration::from_secs(5),
        stopped,
    )
}

#[test]
fn notes_get_hides_locked_deleted_and_unpicked_notes_before_reading_any_facts() {
    for (container, locked, events) in [
        (Some("other"), false, &(["folders", "container"])[..]),
        (Some("child"), false, &(["folders", "container"])[..]),
        (
            Some("recently-deleted"),
            false,
            &(["folders", "container"])[..],
        ),
        (None, false, &(["folders", "container"])[..]),
        (
            Some("picked"),
            true,
            &(["folders", "container", "lock"])[..],
        ),
    ] {
        let mut f = Fake {
            container,
            locked,
            ..Default::default()
        };
        assert!(matches!(
            call(&mut f, "notes.get", json!({"id":"n"}), &["picked"], || {
                false
            }),
            Err(Refusal::ItemNotFound)
        ));
        assert_eq!(f.events, events);
    }
}

#[test]
fn notes_get_discards_text_after_move_lock_or_stop() {
    let stop = Cell::new(false);
    for mut f in [
        Fake {
            moved_to: Some("other"),
            ..Default::default()
        },
        Fake {
            moved_to: Some("recently-deleted"),
            ..Default::default()
        },
        Fake {
            moved_to: Some("other"),
            moves_in_field: true,
            ..Default::default()
        },
        Fake {
            locks_after_text: true,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            call(
                &mut f,
                "notes.get",
                json!({"id":"n"}),
                &["picked", "other"],
                || false
            ),
            Err(Refusal::ItemNotFound)
        ));
        assert!(f.events.contains(&"text"));
    }
    let mut f = Fake {
        stop_after_text: Some(&stop),
        ..Default::default()
    };
    assert!(
        call(&mut f, "notes.get", json!({"id":"n"}), &["picked"], || stop
            .get())
        .unwrap()
        .is_none()
    );
    assert_eq!(f.events.last(), Some(&"text"));
}

#[test]
fn notes_search_pages_two_thousand_summaries_and_never_returns_the_text() {
    let mut f = Fake {
        rows: 2000,
        ..Default::default()
    };
    let mut args =
        json!({"folder":"picked", "query":"CREME BRULEE", "changed_since_ms":10,"limit":200});
    let first = call(&mut f, "notes.list", args.clone(), &["picked"], || false)
        .unwrap()
        .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 200);
    assert_eq!(first["items"][0]["id"], "1999");
    assert_eq!(first["items"][199]["id"], "1800");
    assert_eq!(first["left_out"], 1);
    assert!(!first.to_string().contains("brûlée"));
    args["cursor"] = first["next_cursor"].clone();
    let second = call(&mut f, "notes.list", args, &["picked"], || false)
        .unwrap()
        .unwrap();
    assert_eq!(second["items"][0]["id"], "1799");
    assert!(matches!(
        call(&mut f, "folders.list", json!({}), &["missing"], || false),
        Err(Refusal::ScopeStale)
    ));
}

#[test]
fn notes_text_uses_mail_sized_truncation_and_picker_keeps_folder_order() {
    let mut f = Fake {
        text: "é".repeat(100_000),
        ..Default::default()
    };
    let args = json!({"id":"n"});
    let page = call(&mut f, "notes.get", args.clone(), &["picked"], || false)
        .unwrap()
        .unwrap();
    assert_eq!(page["item"]["text"].as_str().unwrap().len(), 200_000);
    assert_eq!(page["item"]["truncated"], json!([]));
    f.text = "\n".repeat(200_000);
    let page = call(&mut f, "notes.get", args, &["picked"], || false)
        .unwrap()
        .unwrap();
    assert_eq!(page["item"]["text"].as_str().unwrap().len(), 131_072);
    assert_eq!(page["item"]["truncated"], json!(["text"]));
    let choices = choices(f.folders(Instant::now()).unwrap());
    assert_eq!(
        choices.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
        ["picked", "other", "child"]
    );
    assert_eq!(choices[2].detail.as_deref(), Some("Account › picked"));
}

#[test]
fn notes_get_gives_plaintext_for_each_field_refusal() {
    for (field, reason) in [
        (NoteTicksReason::ComputerUseBusy, "computer_use_busy"),
        (
            NoteTicksReason::NoControlPermission,
            "no_control_permission",
        ),
        (NoteTicksReason::NotesInUse, "notes_in_use"),
        (NoteTicksReason::NotShown, "not_shown"),
        (NoteTicksReason::ScreenLocked, "screen_locked"),
    ] {
        let mut f = Fake {
            field,
            ..Default::default()
        };
        let value = call(&mut f, "notes.get", json!({"id":"n"}), &["picked"], || {
            false
        })
        .unwrap()
        .unwrap();
        assert_eq!(value["item"]["text"], "Title\nCrème brûlée");
        assert_eq!(value["item"]["ticks"], "not_read");
        assert_eq!(value["item"]["ticks_reason"], reason);
        let revision = value["item"]["revision"].as_str();
        if cfg!(all(notes_reviewed, organizer_changes_reviewed)) {
            assert!(revision.is_some_and(|revision| revision.ends_with(".-")));
        } else {
            assert!(!value["item"].as_object().unwrap().contains_key("revision"));
        }
        assert_eq!(
            f.events,
            [
                "folders",
                "container",
                "lock",
                "facts",
                "text",
                "container",
                "lock",
                "field",
                "folders",
                "container",
                "lock"
            ]
        );
    }
}

#[test]
fn notes_get_with_ticks_changes_revision_when_only_a_tick_changes() {
    use cerebellum_ability::notes::{Format, ListItem, ListKind, Run, TextRange};

    let mut f = Fake {
        text: "Milk".into(),
        shown: Some(Field {
            identifier: "field".into(),
            text: "Milk".into(),
            runs: vec![Run {
                range: TextRange { start: 0, len: 4 },
                format: Format {
                    list: Some(ListItem {
                        kind: ListKind::Checklist,
                        level: Some(0),
                        checked: Some(false),
                    }),
                    ..Format::default()
                },
            }],
            caret: None,
        }),
        ..Default::default()
    };
    let get = |f: &mut Fake<'_>| {
        call(f, "notes.get", json!({"id":"n"}), &["picked"], || false)
            .unwrap()
            .unwrap()
    };
    let unchecked = get(&mut f);
    f.shown.as_mut().unwrap().runs[0]
        .format
        .list
        .as_mut()
        .unwrap()
        .checked = Some(true);
    let checked = get(&mut f);
    assert_eq!(unchecked["item"]["ticks"], "read");
    assert_eq!(checked["item"]["ticks"], "read");
    let revision = |value: &Value| value["item"]["revision"].as_str().map(str::to_owned);
    if cfg!(all(notes_reviewed, organizer_changes_reviewed)) {
        let first = revision(&unchecked).unwrap();
        let second = revision(&checked).unwrap();
        assert_eq!(
            first.rsplit_once('.').unwrap().0,
            second.rsplit_once('.').unwrap().0
        );
        assert_ne!(first, second);
    } else {
        for value in [unchecked, checked] {
            assert!(!value["item"].as_object().unwrap().contains_key("revision"));
        }
    }
}
