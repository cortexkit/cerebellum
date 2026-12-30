use std::fmt::Debug;

use serde_json::json;

use super::{fixtures::*, CALENDAR, CONTACTS, NOTES, REMINDERS};
use crate::changes::{
    approval::{
        decide, CardAnswer, Choice, Decision, Outcome, Provenance, RuleLookup, SaveExpectation,
    },
    decode,
    target::{KnownBool, Sharing, VerifiedSharing},
    Ability, DecodeError, Refuse,
};

const MARKER: &str = "PRIVATE_SYNTHETIC_";
const PLACE: &str = "PRIVATE_SYNTHETIC_PLACE";
const ITEM: &str = "PRIVATE_SYNTHETIC_ITEM";
const REVISION: &str = "PRIVATE_SYNTHETIC_REVISION";
const ATTEMPT: &str = "PRIVATE_SYNTHETIC_ATTEMPT";
const INVOCATION: &str = "PRIVATE_SYNTHETIC_INVOCATION";

fn redacted(value: &impl Debug) {
    for rendered in [format!("{value:?}"), format!("{value:#?}")] {
        assert!(
            !rendered.contains(MARKER),
            "a Debug representation exposed a private marker"
        );
    }
}

#[test]
fn decoder_diagnostics_do_not_echo_malformed_values_or_member_names() {
    use DecodeError::{DuplicateMember, FieldInvalid, Malformed, Shape, UnknownPair};
    for (input, expected) in [
        (
            r#"{"list":"PRIVATE_SYNTHETIC_PLACE","PRIVATE_SYNTHETIC_KEY":true,"fields":{"title":"A"}}"#,
            Shape,
        ),
        (
            r#"{"list":"L","fields":{"title":"A","PRIVATE_SYNTHETIC_KEY":"PRIVATE_SYNTHETIC_VALUE"}}"#,
            Shape,
        ),
        (
            r#"{"PRIVATE_SYNTHETIC_KEY":1,"PRIVATE_SYNTHETIC_KEY":2}"#,
            DuplicateMember,
        ),
        (
            r#"{"PRIVATE_SYNTHETIC_KEY":1,"PRIVATE_SYNTHE\u0054IC_KEY":2}"#,
            DuplicateMember,
        ),
        (
            r#"{"fields":{"PRIVATE_SYNTHETIC_KEY":1,"PRIVATE_SYNTHETIC_KEY":2}}"#,
            DuplicateMember,
        ),
        (
            r#"{"fields":{"PRIVATE_SYNTHETIC_KEY":1,"PRIVATE_SYNTHE\u0054IC_KEY":2}}"#,
            DuplicateMember,
        ),
        (
            r#"{"list":"PRIVATE_SYNTHETIC_PLACE\u007f","fields":{"title":"A"}}"#,
            FieldInvalid,
        ),
        (
            r#"{"list":"L","fields":{"title":"PRIVATE_SYNTHETIC_VALUE\r"}}"#,
            FieldInvalid,
        ),
        (
            r#"{"PRIVATE_SYNTHETIC_KEY":"PRIVATE_SYNTHETIC_VALUE" trailing}"#,
            Malformed,
        ),
    ] {
        let err = decode(REMINDERS, "reminders.create", input.as_bytes()).unwrap_err();
        assert_eq!(err, expected);
        redacted(&err);
    }
    for (ability, action) in [
        ("PRIVATE_SYNTHETIC_ABILITY", "reminders.edit"),
        (REMINDERS, "PRIVATE_SYNTHETIC_ACTION"),
    ] {
        let err = decode(ability, action, br#"{}"#).unwrap_err();
        assert_eq!(err, UnknownPair);
        redacted(&err);
    }
}

#[test]
fn decoded_text_is_redacted_across_all_applications() {
    for (ability, action, request) in [
        (
            REMINDERS,
            "reminders.edit",
            json!({"list":PLACE,"id":ITEM,"revision":REVISION,"fields":{
                "title":"PRIVATE_SYNTHETIC_TITLE","notes":"PRIVATE_SYNTHETIC_REMINDER_NOTES"
            }}),
        ),
        (
            CALENDAR,
            "events.edit",
            json!({"calendar":PLACE,"id":ITEM,"revision":REVISION,"fields":{
                "title":"PRIVATE_SYNTHETIC_TITLE","location":"PRIVATE_SYNTHETIC_LOCATION","notes":"PRIVATE_SYNTHETIC_EVENT_NOTES"
            }}),
        ),
        (
            NOTES,
            "notes.edit",
            json!({"folder":PLACE,"id":ITEM,"revision":REVISION,"fields":{
                "title":"PRIVATE_SYNTHETIC_TITLE","body":"PRIVATE_SYNTHETIC_BODY"
            }}),
        ),
        (
            NOTES,
            "notes.append",
            json!({"folder":PLACE,"id":ITEM,"revision":REVISION,"text":"PRIVATE_SYNTHETIC_APPEND"}),
        ),
    ] {
        let change = decode(ability, action, request.to_string().as_bytes()).unwrap();
        redacted(&change);
    }
}

#[test]
fn private_contact_entries_and_trusted_identities_do_not_escape_policy_debug() {
    // The address and both labeled collections contain markers in every slot.
    let input = json!({"group":PLACE,"id":ITEM,"revision":REVISION,"fields":{
        "given_name":"PRIVATE_SYNTHETIC_GIVEN","family_name":"PRIVATE_SYNTHETIC_FAMILY",
        "organization":"PRIVATE_SYNTHETIC_ORGANIZATION",
        "phones":[{"label":"PRIVATE_SYNTHETIC_PHONE_LABEL","value":"PRIVATE_SYNTHETIC_PHONE"}],
        "emails":[{"label":"PRIVATE_SYNTHETIC_EMAIL_LABEL","value":"PRIVATE_SYNTHETIC_EMAIL"}],
        "addresses":[{"label":"PRIVATE_SYNTHETIC_ADDRESS_LABEL","street":"PRIVATE_SYNTHETIC_STREET",
            "city":"PRIVATE_SYNTHETIC_CITY","region":"PRIVATE_SYNTHETIC_REGION",
            "postal_code":"PRIVATE_SYNTHETIC_POSTAL","country":"PRIVATE_SYNTHETIC_COUNTRY"}]
    }})
    .to_string();
    let request = || decode(CONTACTS, "contacts.edit", input.as_bytes()).unwrap();
    redacted(&request());

    let mut facts = existing_at(Ability::Contacts, PLACE, ITEM, REVISION);
    place_fact_mut(&mut facts, GROUP).id = PLACE.into();
    let owner = "PRIVATE_SYNTHETIC_ACCOUNT";
    place_fact_mut(&mut facts, ACCOUNT).id = owner.into();
    let contact = contact_mut(&mut facts);
    let location = contact.location.as_mut().unwrap();
    location.owning_account = owner.into();
    location.memberships[0].id = PLACE.into();
    contact.names.as_mut().unwrap().given_name = Some("PRIVATE_SYNTHETIC_CURRENT_NAME".into());
    facts.caller.computer = "PRIVATE_SYNTHETIC_COMPUTER".into();
    facts.caller.fonso = "PRIVATE_SYNTHETIC_FONSO".into();
    facts.grant.as_mut().unwrap().caller = facts.caller.clone();
    read_mut(&mut facts).caller = facts.caller.clone();
    for id in [PLACE, owner] {
        let place = resolved_mut(&mut facts, id);
        place.source = "PRIVATE_SYNTHETIC_SOURCE".into();
        place.sharing = Sharing::VerifiedShared(VerifiedSharing {
            identity: "PRIVATE_SYNTHETIC_SHARE_IDENTITY".into(),
            revision: "PRIVATE_SYNTHETIC_SHARE_REVISION".into(),
        });
    }
    let row = row(&request(), &facts, &[PLACE, owner]);
    redacted(&row.key);
    let rows = [row];

    let decide_private = |lookup| {
        let mut attempt = attempt();
        attempt.attempt_id = ATTEMPT.into();
        attempt.invocation_id = INVOCATION.into();
        decide(request(), &facts, lookup, attempt)
    };
    let mut context = context();
    context.attempt_id = ATTEMPT.into();
    context.invocation_id = INVOCATION.into();
    let answer = |choice| CardAnswer {
        attempt_id: ATTEMPT.into(),
        choice,
    };
    for choice in [Choice::Always, Choice::Once, Choice::Decline] {
        let decision = decide_private(RuleLookup::Readable(&[]));
        redacted(&decision);
        let pending = prompted(decision, true);
        redacted(&pending);
        let outcome = pending.finalize_answer(
            &request(),
            &facts,
            RuleLookup::Readable(&[]),
            &context,
            10,
            &answer(choice),
        );
        redacted(&outcome);
        match choice {
            Choice::Always => {
                let Outcome::CommitAndSave {
                    key,
                    expect: SaveExpectation::Absent,
                } = outcome
                else {
                    panic!("expected a conditional save, got {outcome:?}")
                };
                redacted(&key);
                assert_eq!(key, rows[0].key);
            }
            Choice::Once => assert_once(outcome),
            Choice::Decline => assert_outcome_refuse(outcome, Refuse::Declined),
        }
    }
    let decision = decide_private(RuleLookup::Readable(&rows));
    redacted(&decision);
    let pending = standing(decision);
    redacted(&pending);
    let outcome = pending.finalize_standing(
        &request(),
        &facts,
        RuleLookup::Readable(&rows),
        &context,
        10,
    );
    redacted(&outcome);
    assert!(
        matches!(outcome, Outcome::Commit { provenance: Provenance::StandingRule { rule_version } } if rule_version == VERSION),
        "{outcome:?}"
    );

    contact_mut(&mut facts).postal.revision_covers_addresses = KnownBool::No;
    let decision = decide(request(), &facts, RuleLookup::Readable(&rows), attempt());
    redacted(&decision);
    assert!(
        matches!(decision, Decision::Refuse(Refuse::PostalFacts)),
        "{decision:?}"
    );
    redacted(&Refuse::PostalFacts);
}
