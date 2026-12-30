use super::{fixtures::*, pairs::PAIRS, CALENDAR, CONTACTS};
use crate::changes::{
    approval::{
        decide, Choice, Decision, Outcome, RuleLookup, RuleRow, RuleVersion, SaveExpectation,
    },
    target::{KnownBool, Sharing, TargetDetails, TargetFacts, TargetStore, VerifiedSharing},
    Refuse,
};

#[test]
fn eligible_operations_commit_once_or_save_only_if_the_exact_key_is_absent() {
    for &request in PAIRS
        .iter()
        .filter(|request| !request.1.ends_with(".delete"))
    {
        let candidate = request.decode();
        let facts = facts_for(&candidate);
        let expected = row(&candidate, &facts, &standing_places(&candidate));
        let finalize = |choice| {
            prompted(
                decide(
                    request.decode(),
                    &facts,
                    RuleLookup::Readable(&[]),
                    attempt(),
                ),
                true,
            )
            .finalize_answer(
                &candidate,
                &facts,
                RuleLookup::Readable(&[]),
                &context(),
                10,
                &answer(choice),
            )
        };
        assert_once(finalize(Choice::Once));
        let outcome = finalize(Choice::Always);
        let Outcome::CommitAndSave {
            key,
            expect: SaveExpectation::Absent,
        } = outcome
        else {
            panic!("{}: expected conditional save, got {outcome:?}", request.1);
        };
        assert_eq!(key, expected.key, "{}", request.1);
        assert_outcome_refuse(finalize(Choice::Decline), Refuse::Declined);
    }
}

#[test]
fn eligible_pending_requires_the_same_exact_lookup_state() {
    use Refuse::{AlwaysNotOfferable, Ambiguous, LookupChanged};
    use RuleLookup::{Readable, Unavailable};

    for &request in PAIRS
        .iter()
        .filter(|request| !request.1.ends_with(".delete"))
    {
        let candidate = request.decode();
        let facts = facts_for(&candidate);
        let places = standing_places(&candidate);
        let exact = row(&candidate, &facts, &places);
        let replacement = RuleRow {
            key: exact.key.clone(),
            rule_version: RuleVersion(VERSION.0 + 1),
        };
        let mut other_facts = facts_for(&candidate);
        other_facts.caller.fonso = "unrelated-fonso".into();
        let unrelated = [row(&candidate, &other_facts, &places)];
        let after = [
            RuleRow {
                key: unrelated[0].key.clone(),
                rule_version: RuleVersion(VERSION.0 + 1),
            },
            exact,
            replacement,
        ];
        let absent = || Readable(&[]);
        let present = || Readable(&after[1..2]);
        let duplicate = || Readable(&after[1..]);

        let finalize_prompt = |initial, offerable, fresh, choice| {
            prompted(
                decide(request.decode(), &facts, initial, attempt()),
                offerable,
            )
            .finalize_answer(
                &candidate,
                &facts,
                fresh,
                &context(),
                10,
                &answer(choice),
            )
        };
        assert_once(finalize_prompt(
            Unavailable,
            false,
            Unavailable,
            Choice::Once,
        ));
        assert_outcome_refuse(
            finalize_prompt(Unavailable, false, Unavailable, Choice::Always),
            AlwaysNotOfferable,
        );
        assert_once(finalize_prompt(
            Readable(&unrelated),
            true,
            Readable(&after[..1]),
            Choice::Once,
        ));
        for (start, offerable, finish, code) in [
            (absent(), true, present(), LookupChanged),
            (absent(), true, Unavailable, LookupChanged),
            (absent(), true, duplicate(), Ambiguous),
            (Unavailable, false, absent(), LookupChanged),
            (Unavailable, false, present(), LookupChanged),
            (Unavailable, false, duplicate(), Ambiguous),
        ] {
            assert_outcome_refuse(
                finalize_prompt(start, offerable, finish, Choice::Once),
                code,
            );
        }

        let before = [
            RuleRow {
                key: after[1].key.clone(),
                rule_version: VERSION,
            },
            RuleRow {
                key: unrelated[0].key.clone(),
                rule_version: unrelated[0].rule_version,
            },
        ];
        let finalize_standing = |fresh| {
            standing(decide(
                request.decode(),
                &facts,
                Readable(&before),
                attempt(),
            ))
            .finalize_standing(&candidate, &facts, fresh, &context(), 10)
        };
        assert_standing(finalize_standing(Readable(&after[..2])), VERSION);
        for (finish, code) in [
            (absent(), LookupChanged),
            (Readable(&after[..1]), LookupChanged),
            (Unavailable, LookupChanged),
            (Readable(&after[2..]), LookupChanged),
            (duplicate(), Ambiguous),
        ] {
            assert_outcome_refuse(finalize_standing(finish), code);
        }
        assert!(
            matches!(
                decide(request.decode(), &facts, duplicate(), attempt()),
                Decision::Refuse(Ambiguous)
            ),
            "{}: duplicate exact rows must refuse",
            request.1
        );
    }
}

fn assert_always_confirm(request: Request, facts: &TargetFacts, places: &[&str]) {
    use RuleLookup::{Readable, Unavailable};

    let candidate = request.decode();
    let matching = row(&candidate, facts, places);
    let rows = [
        RuleRow {
            key: matching.key.clone(),
            rule_version: RuleVersion(VERSION.0 + 1),
        },
        matching,
    ];
    for (initial, fresh) in [
        (Some(&rows[..1]), None),
        (None, Some(rows.as_slice())),
        (Some(rows.as_slice()), Some(&[])),
    ] {
        let finalize =
            |choice| {
                let initial = initial.map_or(Unavailable, Readable);
                let fresh = fresh.map_or(Unavailable, Readable);
                prompted(decide(request.decode(), facts, initial, attempt()), false)
                    .finalize_answer(&candidate, facts, fresh, &context(), 10, &answer(choice))
            };
        assert_once(finalize(Choice::Once));
        assert_outcome_refuse(finalize(Choice::Always), Refuse::AlwaysNotOfferable);
    }
}

#[test]
fn every_delete_ignores_matching_rules_and_store_availability() {
    for &request in PAIRS
        .iter()
        .filter(|request| request.1.ends_with(".delete"))
    {
        let change = request.decode();
        assert_always_confirm_for_each_sharing_state(
            request,
            &mut facts_for(&change),
            &standing_places(&change),
        );
    }
}

#[test]
fn organizer_events_with_invitees_ignore_matching_rules_and_store_availability() {
    for &request in PAIRS
        .iter()
        .filter(|request| request.0 == CALENDAR && !request.1.ends_with(".create"))
    {
        let change = request.decode();
        let mut facts = facts_for(&change);
        let TargetDetails::Events(event) = &mut fresh_mut(&mut facts).details else {
            panic!("expected event facts");
        };
        event.invitees = KnownBool::Yes;
        assert_always_confirm_for_each_sharing_state(request, &mut facts, &[change.place()]);
    }
}

fn assert_always_confirm_for_each_sharing_state(
    request: Request,
    facts: &mut TargetFacts,
    places: &[&str],
) {
    let fact = VerifiedSharing {
        identity: "s0".into(),
        revision: "r0".into(),
    };
    for sharing in [
        Sharing::VerifiedShared(fact.clone()),
        Sharing::VerifiedPrivate(fact),
        Sharing::Unknown,
    ] {
        for id in places {
            resolved_mut(facts, id).sharing = sharing.clone();
        }
        assert_always_confirm(request, facts, places);
    }
}

#[test]
fn multi_group_contact_edits_ignore_matching_rules_and_store_availability() {
    for request in [
        Request(
            CONTACTS,
            "contacts.edit",
            br#"{"group":"L","id":"I","revision":"R","fields":{"family_name":"A"}}"#,
        ),
        Request(
            CONTACTS,
            "contacts.edit",
            br#"{"group":"A","id":"I","revision":"R","fields":{"family_name":"A"}}"#,
        ),
    ] {
        let mut facts = facts_for(&request.decode());
        contact_mut(&mut facts).location = Some(location(&[GROUP, SECOND_GROUP]));
        facts
            .grant
            .as_mut()
            .unwrap()
            .picked_places
            .as_mut()
            .unwrap()
            .extend([GROUP.into(), SECOND_GROUP.into()]);
        assert_always_confirm(request, &facts, &[GROUP, SECOND_GROUP, ACCOUNT]);
    }
}

#[test]
fn unavailable_target_store_is_not_an_unavailable_rule_store() {
    for &request in PAIRS {
        let mut facts = facts_for(&request.decode());
        facts.store = TargetStore::Unavailable;
        let decision = decide(request.decode(), &facts, RuleLookup::Unavailable, attempt());
        assert!(
            matches!(decision, Decision::Refuse(Refuse::Place)),
            "{}: {decision:?}",
            request.1
        );
    }
}
