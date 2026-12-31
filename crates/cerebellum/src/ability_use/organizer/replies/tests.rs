use cerebellum_ability::{
    changes::reply::{reply_schema, REFUSALS},
    helper_server::pim_changes::ChangeRefusal,
};

use super::*;

const OPERATIONS: [Operation; 11] = [
    Operation::RemindersComplete,
    Operation::RemindersReopen,
    Operation::RemindersCreate,
    Operation::RemindersEdit,
    Operation::RemindersDelete,
    Operation::EventsCreate,
    Operation::EventsEdit,
    Operation::EventsDelete,
    Operation::ContactsCreate,
    Operation::ContactsEdit,
    Operation::ContactsDelete,
];

/// The reply as the model reads it, with its error code.
fn read(reply: &Value) -> (String, Value) {
    let encoded = crate::tool_result::encode(reply.clone()).unwrap();
    let encoded: Value = serde_json::from_slice(&encoded).unwrap();
    let parts = encoded["content"].as_array().unwrap();
    assert_eq!(parts.len(), 1, "{encoded}");
    let text = parts[0]["text"].as_str().unwrap().to_owned();
    (text, encoded["errorCode"].clone())
}

/// A refusal's code, what its text must say, and what it must not.
const TEXTS: [(&str, &[&str], &[&str]); 18] = [
    (
        "writes_not_allowed",
        &["Don't try again", "your settings in Alfonso"],
        &[],
    ),
    (
        "changes_unavailable",
        &["Don't try again", "your settings in Alfonso"],
        &[],
    ),
    (
        "call_key_required",
        &["aren't possible this way", "don't try again"],
        &[],
    ),
    ("read_required", &["Read it first"], &[]),
    ("read_incomplete", &["`get`", "in the app"], &[]),
    ("item_changed", &["Read the item again", "try again"], &[]),
    ("item_not_found", &["List the items again"], &[]),
    ("item_unverifiable", &["invited", "in the app"], &["again"]),
    ("place_unavailable", &["Don't try again"], &[]),
    ("item_recurring", &["repeats", "in the app"], &["again"]),
    ("not_organizer", &["organizes", "in the app"], &["again"]),
    (
        "kind_mismatch",
        &["birthday", "subscribed", "in the app"],
        &["again"],
    ),
    (
        "contact_out_of_scope",
        &["group", "linked", "in the app"],
        &["again"],
    ),
    (
        "content_would_be_lost",
        &["address", "name", "in the app"],
        &["again"],
    ),
    ("preview_too_large", &["Make a smaller change"], &[]),
    ("approval_changed", &["Call again"], &[]),
    ("helper_unavailable", &["You can try again"], &["Don't"]),
    ("not_saved", &["refused to save", "Don't try"], &[]),
];

#[test]
fn every_refusal_says_that_nothing_was_changed_and_what_to_do() {
    for (code, said, unsaid) in TEXTS {
        let reply = Refusal::new(code).reply();
        assert_eq!(reply["outcome"], code);
        let text = reply["message"].as_str().unwrap();
        assert!(text.starts_with("Nothing was changed. "), "{code}: {text}");
        assert!(text.ends_with('.'), "{code}: {text}");
        for phrase in said {
            assert!(text.contains(phrase), "{code}: {text}");
        }
        for phrase in unsaid {
            assert!(!text.contains(phrase), "{code}: {text}");
        }
        assert_eq!(read(&reply), (text.to_owned(), json!(code)));
    }
}

#[test]
fn the_refusals_shared_with_mail_look_as_they_do_there() {
    let shared: Vec<_> = REFUSALS[..23]
        .iter()
        .copied()
        .filter(|code| TEXTS.iter().all(|(worded, ..)| worded != code))
        .collect();
    assert_eq!(
        shared,
        [
            "declined",
            "expired",
            "withdrawn",
            "cancelled",
            "consent_unavailable"
        ]
    );
    for code in shared {
        let mut expected = json!({"outcome": code});
        if code == "consent_unavailable" {
            expected["retryable"] = json!(true);
        }
        assert_eq!(Refusal::new(code).reply(), expected);
    }
    // Not one of the change's own codes, so it stays as any call gets it.
    assert_eq!(
        Refusal::new("internal_error").reply(),
        json!({"outcome": "internal_error"})
    );
}

fn deletes(operation: Operation) -> bool {
    use Operation::*;
    matches!(operation, RemindersDelete | EventsDelete | ContactsDelete)
}

fn done(operation: Operation, added_alerts: bool) -> ApplyOutcome {
    ApplyOutcome::Done {
        id: "opaque".into(),
        revision: (!deletes(operation)).then(|| "next".into()),
        added_alerts,
    }
}

fn reply(operation: Operation, outcome: ApplyOutcome) -> Value {
    reply_with(operation, outcome, StandingApproval::AsAnswered)
}

fn reply_with(operation: Operation, outcome: ApplyOutcome, approval: StandingApproval) -> Value {
    match applied(operation, outcome, approval) {
        Outcome::ChangeDone(done) => done.reply(),
        Outcome::ChangeUncertain(uncertain) => uncertain.reply(),
        Outcome::ChangeRefused(refusal) => refusal.reply(),
        _ => panic!("not the result of a change"),
    }
}

#[test]
fn every_reply_matches_the_schema_that_the_manifests_declare() {
    for operation in OPERATIONS {
        let schema = reply_schema(operation);
        let mut replies = vec![
            reply(operation, done(operation, false)),
            reply(operation, ApplyOutcome::Uncertain),
        ];
        replies.extend(
            REFUSALS[..23]
                .iter()
                .map(|&code| Refusal::new(code).reply()),
        );
        for mut reply in replies {
            assert_eq!(schema.validate(&reply, None), Ok(()), "{reply}");
            reply["recorded"] = json!(false);
            assert!(schema.validate(&reply, None).is_err(), "{reply}");
        }
    }
}

#[test]
fn notes_refusals_do_not_enter_calendar_contacts_or_reminders_replies() {
    for &code in &REFUSALS[23..] {
        let reply = Refusal::new(code).reply();
        for operation in [
            Operation::NotesCreate,
            Operation::NotesAppend,
            Operation::NotesEdit,
            Operation::NotesDelete,
        ] {
            assert!(
                reply_schema(operation).validate(&reply, None).is_ok(),
                "{code}"
            );
        }
        for operation in OPERATIONS {
            assert!(
                reply_schema(operation).validate(&reply, None).is_err(),
                "{code}"
            );
        }
    }
}

#[test]
fn a_saved_change_names_the_item_and_does_not_promise_that_it_synced() {
    let saved = reply(Operation::EventsEdit, done(Operation::EventsEdit, false));
    assert_eq!(
        saved["result"],
        json!({"status": "done", "id": "opaque", "revision": "next"})
    );
    let deleted = reply(
        Operation::EventsDelete,
        done(Operation::EventsDelete, false),
    );
    assert_eq!(deleted["result"], json!({"status": "done", "id": "opaque"}));
    let created = reply(Operation::EventsCreate, done(Operation::EventsCreate, true));
    for reply in [&saved, &deleted, &created] {
        let (text, error) = read(reply);
        assert_eq!(reply["message"], text);
        assert!(text.contains("saved on this computer"), "{text}");
        assert!(text.contains("isn't confirmed"), "{text}");
        assert_eq!(text.contains("added an alert"), reply == &created);
        assert!(error.is_null());
        assert!(reply.get("effect_status").is_none());
    }
}

#[test]
fn an_uncertain_change_says_how_to_find_out_before_another_try() {
    for operation in OPERATIONS {
        let reply = reply(operation, ApplyOutcome::Uncertain);
        assert_eq!(reply["result"], json!({"status": "uncertain"}));
        assert_eq!(reply["effect_status"], "effect_indeterminate");
        let (text, error) = read(&reply);
        assert_eq!(reply["message"], text);
        assert!(error.is_null());
        assert!(text.ends_with("before you try again."), "{text}");
        let check = if operation.is_create() {
            "Look for it in the list"
        } else if deletes(operation) {
            "Check whether it's still there"
        } else {
            "Read the item again"
        };
        assert!(text.contains(check), "{operation:?}: {text}");
    }
}

#[test]
fn a_refusal_by_the_helper_is_answered_as_a_refusal() {
    for (code, outcome) in [
        (ChangeRefusal::NotSaved, "not_saved"),
        (ChangeRefusal::ItemChanged, "item_changed"),
        (ChangeRefusal::InvalidRequest, "internal_error"),
    ] {
        let reply = reply(Operation::EventsEdit, ApplyOutcome::Refused(code));
        assert_eq!(reply, Refusal::new(outcome).reply());
    }
}

#[test]
fn every_reply_says_what_became_of_a_standing_approval() {
    use StandingApproval::{NotSaved, Unconfirmed};
    let operation = Operation::EventsCreate;
    let schema = reply_schema(operation);
    let of = |outcome: ApplyOutcome, approval| reply_with(operation, outcome, approval);
    let plain = |outcome: ApplyOutcome| reply(operation, outcome);
    let mut replies = Vec::new();
    for outcome in [
        done(operation, false),
        done(operation, true),
        ApplyOutcome::Uncertain,
        ApplyOutcome::Refused(ChangeRefusal::NotSaved),
    ] {
        replies.push((
            plain(outcome.clone()),
            of(outcome, NotSaved),
            "It wasn't saved.",
        ));
    }
    let made = done(operation, false);
    replies.push((
        plain(made.clone()),
        of(made, Unconfirmed),
        "It isn't confirmed that it was saved.",
    ));
    for (without, with, says) in replies {
        let (text, code) = read(&with);
        // The same text, with the standing approval after it.
        let (before, code_before) = read(&without);
        let added = text.strip_prefix(&before).unwrap();
        assert!(added.contains("standing approval"), "{text}");
        assert!(added.contains(says), "{text}");
        assert_eq!(code, code_before);
        assert_eq!(schema.validate(&with, None), Ok(()), "{with}");
    }
    // An answer that included one can be followed by any refusal.
    for code in REFUSALS.into_iter().chain(["internal_error"]) {
        let refused = Refusal::new(code).with_lost_approval().reply();
        assert_eq!(refused["outcome"], code);
        let (text, error) = read(&refused);
        assert!(text.starts_with("Nothing was changed. "), "{code}: {text}");
        assert!(text.ends_with("It wasn't saved."), "{code}: {text}");
        assert_eq!(error, code);
        assert_eq!(
            refused["retryable"],
            Refusal::new(code).reply()["retryable"],
            "{code}"
        );
    }
}

#[test]
fn only_a_text_from_here_replaces_the_words_of_other_replies() {
    for other in [
        json!({"outcome": "item_changed", "message": "Another text."}),
        json!({"outcome": "ability_source_failed", "message": SAVED}),
        json!({"result": {"status": "sent"}, "message": "Another text."}),
        json!({"outcome": "expired"}),
    ] {
        assert_eq!(own_text(other.as_object().unwrap()), None, "{other}");
    }
}

#[test]
fn every_reason_of_the_approval_policy_has_its_code() {
    const EARLY: Moment = Moment {
        attempt_started: false,
        card_shown: false,
        read_cut: false,
    };
    const STARTED: Moment = Moment {
        attempt_started: true,
        ..EARLY
    };
    const ASKED: Moment = Moment {
        card_shown: true,
        ..STARTED
    };
    const CUT: Moment = Moment {
        read_cut: true,
        ..STARTED
    };
    // The code before the change started, after it started, after the person
    // was asked, and after a read that was cut.
    let by_moment = [
        (
            Refuse::Grant,
            ["writes_not_allowed", "withdrawn", "withdrawn", "withdrawn"],
        ),
        (
            Refuse::IncompleteTarget,
            [
                "item_unverifiable",
                "item_unverifiable",
                "item_unverifiable",
                "read_incomplete",
            ],
        ),
        (
            Refuse::LookupChanged,
            ["withdrawn", "withdrawn", "approval_changed", "withdrawn"],
        ),
    ];
    let always = [
        (Refuse::Place, "place_unavailable"),
        (Refuse::Projection, "place_unavailable"),
        (Refuse::StaleRead, "item_changed"),
        (Refuse::Diverged, "item_changed"),
        (Refuse::Sharing, "item_unverifiable"),
        (Refuse::Recurring, "item_recurring"),
        (Refuse::Role, "not_organizer"),
        (Refuse::SpanKind, "kind_mismatch"),
        (Refuse::DueKind, "kind_mismatch"),
        (Refuse::Membership, "contact_out_of_scope"),
        (Refuse::LinkedContact, "contact_out_of_scope"),
        (Refuse::Preservation, "content_would_be_lost"),
        (Refuse::PostalFacts, "content_would_be_lost"),
        (Refuse::Ambiguous, "changes_unavailable"),
        (Refuse::Expired, "expired"),
        (Refuse::NotLive, "cancelled"),
        (Refuse::Declined, "declined"),
        (Refuse::AlwaysNotOfferable, "consent_unavailable"),
        (Refuse::ModeMismatch, "internal_error"),
        (Refuse::ContextMismatch, "internal_error"),
        (Refuse::Locked, "internal_error"),
    ]
    .map(|(reason, code)| (reason, [code; 4]));
    for (reason, codes) in by_moment.into_iter().chain(always) {
        for (moment, code) in [EARLY, STARTED, ASKED, CUT].iter().zip(codes) {
            let refusal = refused_by_policy(reason, moment);
            assert_eq!(refusal.code(), code, "{reason:?}");
            assert!(
                REFUSALS.contains(&code) || code == "internal_error",
                "{code}"
            );
        }
    }
}
