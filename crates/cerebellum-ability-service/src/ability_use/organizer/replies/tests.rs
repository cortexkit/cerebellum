use cerebellum_ability::{
    changes::reply::{reply_schema, REFUSALS},
    helper_server::pim_changes::ChangeRefusal,
};

use super::{
    for_tests::{done, reply, OPERATIONS, TEXTS},
    *,
};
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

#[test]
fn a_permission_that_waits_for_a_restart_is_not_asked_for_again() {
    for approval_lost in [false, true] {
        let mut refusal = Refusal::new("accessibility_permission_unavailable");
        refusal.approval_lost = approval_lost;
        let mut reply = refusal.reply();
        say_restart(&mut reply, "You have already allowed this.");
        assert_eq!(
            reply,
            json!({
                "outcome": "accessibility_permission_unavailable",
                "message": format!(
                    "Nothing was changed. You have already allowed this.{}",
                    if approval_lost { APPROVAL_NOT_SAVED } else { "" }
                ),
            })
        );
    }
}
