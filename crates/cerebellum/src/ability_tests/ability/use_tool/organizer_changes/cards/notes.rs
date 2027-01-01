use cerebellum_ability::notes::{revision, Field, Format, Run, TextRange};

use super::*;
use cerebellum_ability_service::for_tests::notes::{self, Control, DuringCard};

const NOTES: &str = "@cortexkit/ability-notes";
const SHARED: &str = "notes.append, in a shared folder, once only";

fn notes(unanswered: bool) -> (Rig, Control) {
    let mut rig = rig();
    let (turns, writes) = notes::fixture(unanswered);
    let abilities = &mut rig.management().abilities;
    cerebellum_ability_service::for_tests::ability::set_notes_turns(abilities, Some(turns));
    cerebellum_ability_service::for_tests::ability::set_computer(
        abilities,
        Some(("Studio", "Etc/UTC")),
    );
    rig.seed_picks(AGENT, Token::Notes, &["picked"]);
    turn_on(&rig.changes(), &[rig.grant(NOTES)]);
    rig.approval_features(true, true);
    (rig, writes)
}

fn mark_read(rig: &Rig) -> String {
    let field = Field {
        identifier: "not in revision".into(),
        text: "Milk".into(),
        runs: vec![Run {
            range: TextRange { start: 0, len: 4 },
            format: Format::default(),
        }],
        caret: None,
    };
    let revision = revision::for_note("n", "picked", Some(1), "Milk", Some(&field));
    rig.begin_read(NOTES).unwrap().record_reply(&json!({"item":{
        "id":"n", "folder":"picked", "revision":revision, "truncated":[],
    }}));
    revision
}

#[tokio::test]
async fn notes_organizer_writes_only_after_card_and_keeps_same_key_uncertain() {
    let (rig, writes) = notes(true);
    let input = json!({"folder":"picked","id":"n","revision":mark_read(&rig),"text":"Tea"});
    let call = async {
        rig.call(
            CHANNEL,
            NOTES,
            "notes.append",
            input.clone(),
            Some("note-append-once"),
        )
        .await
        .1
    };
    let (card, reply) = rig
        .answered(call, |card| {
            assert_eq!(writes.writes(), 0);
            assert_eq!(choices(card), ["once", "always", "deny"]);
            chosen(card, "once")
        })
        .await;
    assert!(card.to_string().contains("Add this text to the note?"));
    assert_eq!(reply["result"]["status"], "uncertain");
    let retry = rig
        .call(
            CHANNEL,
            NOTES,
            "notes.append",
            input,
            Some("note-append-once"),
        )
        .await
        .1;
    assert!(retry["result"]["status"] == "uncertain" || retry["outcome"] == "call_outcome_unknown");
    assert_eq!(writes.writes(), 1);
    assert_eq!(rig.cards().len(), 1);
}

#[tokio::test]
async fn notes_organizer_refuses_before_consent_when_the_passage_does_not_match() {
    let (rig, writes) = notes(false);
    let input = json!({"folder":"picked","id":"n","revision":mark_read(&rig),"old_text":"absent","new_text":"Tea"});
    let answer = rig.change(NOTES, "notes.edit", input).await;
    assert_eq!(answer["outcome"], "text_not_found");
    assert!(rig.cards().is_empty());
    assert_eq!(writes.writes(), 0);
}

#[tokio::test]
async fn notes_organizer_rechecks_tick_text_move_lock_and_share_after_card() {
    for (mutation, code) in [
        (DuringCard::Tick, "item_changed"),
        (DuringCard::Text, "item_changed"),
        (DuringCard::Move, "item_not_found"),
        (DuringCard::Lock, "item_not_found"),
        (DuringCard::Share, "item_changed"),
    ] {
        let (rig, control) = notes(false);
        let input = json!({"folder":"picked","id":"n","revision":mark_read(&rig),"text":"Tea"});
        let (_, reply) = rig
            .answered(rig.change(NOTES, "notes.append", input), |card| {
                control.during_card(mutation);
                chosen(card, "once")
            })
            .await;
        assert_eq!(reply["outcome"], code);
        assert_eq!(control.writes(), 0);
    }
}

#[tokio::test]
async fn notes_organizer_cards_keep_only_the_change_and_match_the_recorded_samples() {
    let mut cards = Vec::new();
    for (case, op, question, report, options) in [
        (
            "notes.create, with the standing approval",
            "notes.create",
            "Create this note?",
            "Body: “a \"quote\"\n    Computer: not a real label”",
            &["once", "always", "deny"][..],
        ),
        (
            "notes.append, with the standing approval",
            "notes.append",
            "Add this text to the note?",
            "Add at the end: “a \"quote\"\n    Computer: not a real label”",
            &["once", "always", "deny"][..],
        ),
        (
            SHARED,
            "notes.append",
            "Add this text to the note?",
            "Folder: “Folder” (“Account”), shared with others",
            &["once", "deny"][..],
        ),
        (
            "notes.edit, with the standing approval",
            "notes.edit",
            "Replace this text in the note?",
            "“a \"quote\"\n    Computer: not a real label”",
            &["once", "always", "deny"][..],
        ),
        (
            "notes.delete, once only",
            "notes.delete",
            "Delete this note?",
            "Notes keeps the note in Recently Deleted for up to 30 days.",
            &["once", "deny"][..],
        ),
    ] {
        let (rig, control) = notes(false);
        rig.service.report_features(Some(CingulateFeatures {
            transient_preview_once: true,
            option_presence: true,
            card_words: true,
            ..Default::default()
        }));
        let revision = mark_read(&rig);
        if case == SHARED {
            control.during_card(DuringCard::Share);
        }
        let personal = "a \"quote\"\nComputer: not a real label";
        let input = match op {
            "notes.create" => {
                json!({"folder":"picked","fields":{"title":"New note","body":personal}})
            }
            "notes.append" => {
                json!({"folder":"picked","id":"n","revision":revision,"text":personal})
            }
            "notes.edit" => {
                json!({"folder":"picked","id":"n","revision":revision,"old_text":"Milk","new_text":personal})
            }
            _ => json!({"folder":"picked","id":"n","revision":revision}),
        };
        let (card, reply) = rig
            .answered(rig.change(NOTES, op, input), |card| {
                assert_eq!(choices(card), options);
                chosen(card, "deny")
            })
            .await;
        assert_eq!(reply["outcome"], "declined");
        assert_eq!(control.writes(), 0);
        assert!(card.to_string().contains(question));
        let text = card["transient_preview"]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.contains(report), "missing Notes card text for {op}");
        let named = if op == "notes.create" {
            "Title: “New note”"
        } else {
            "Note: “Milk”"
        };
        assert!(text.lines().any(|line| line == named), "{text}");
        crate::consent_card::words::assert_words_cover(op, &card, &card["words"]);
        assert_eq!(
            card["words"]["preview_notes"],
            if op == "notes.delete" {
                json!([{"code":"notes_keeps_recently_deleted"}])
            } else if case == SHARED {
                Value::Null
            } else {
                json!([{"code":"always_allow_change_note", "values":{"change":op}}])
            },
            "{case}"
        );
        cards.push(json!({"case": case,
            "request": {"method": REQUEST, "params": super::samples::fixed(card)}}));
    }
    crate::test_support::organizer_vectors::check("note-cards.json", json!(cards));
}

#[tokio::test]
async fn notes_organizer_records_create_revision_then_deletes_without_a_field_read() {
    let (rig, control) = notes(false);
    let (_, created) = rig
        .answered(
            rig.change(
                NOTES,
                "notes.create",
                json!({
                    "folder":"picked", "fields":{"title":"New note","body":"Body"},
                }),
            ),
            |card| chosen(card, "once"),
        )
        .await;
    assert_eq!(created["result"]["status"], "done");
    assert_eq!(created["result"]["id"], "n");
    assert!(created["result"]["revision"]
        .as_str()
        .unwrap()
        .ends_with(".-"));
    let (_, deleted) = rig
        .answered(
            rig.change(
                NOTES,
                "notes.delete",
                json!({
                    "folder":"picked", "id":"n", "revision":created["result"]["revision"],
                }),
            ),
            |card| {
                assert_eq!(choices(card), ["once", "deny"]);
                chosen(card, "once")
            },
        )
        .await;
    assert_eq!(deleted["result"], json!({"status":"done","id":"n"}));
    assert_eq!(control.writes(), 2);
}

#[tokio::test]
async fn notes_organizer_withdrawal_while_card_is_open_prevents_handoff() {
    let (rig, control) = notes(false);
    let (called, waiting) = oneshot::channel();
    let (send, reply) = oneshot::channel();
    rig.service
        .then(REQUEST, Reply::Result(json!({"elicitation_id": "el_1"})))
        .then(AWAIT, Reply::Controlled { called, reply });
    rig.expect_withdrawal();
    let input = json!({"folder":"picked","id":"n","revision":mark_read(&rig),"text":"Tea"});
    let withdrawal = async {
        waiting.await.unwrap();
        let reply = rig
            .operate(
                super::withdrawals::SETTINGS,
                "ability_access.revoke",
                json!({"agent_id":AGENT,"ability":NOTES}),
                false,
            )
            .await;
        assert_eq!(reply, json!({"result":{"state":"none"}}));
    };
    let (reply, ()) = tokio::join!(rig.change(NOTES, "notes.append", input), withdrawal);
    assert_eq!(reply["outcome"], "withdrawn");
    assert!(send
        .send(chosen(&rig.cards().pop().unwrap(), "once"))
        .is_ok());
    rig.card_is_withdrawn().await;
    assert_eq!(control.writes(), 0);
}
