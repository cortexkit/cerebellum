use super::{fixtures::*, CONTACTS, NOTES, REMINDERS};
use crate::{
    changes::{
        approval::{
            decide, Attempt, Choice, Decision, FinalContext, Outcome, RuleKey, RuleLookup, RuleRow,
            RuleVersion, SaveExpectation,
        },
        decode,
        target::{GrantGeneration, KnownBool, Sharing, TargetFacts},
        Ability, Operation, Refuse,
    },
    items::Container,
};

const CONTACT_EDIT: Request = Request(
    CONTACTS,
    "contacts.edit",
    br#"{"group":"L","id":"I","revision":"R","fields":{"family_name":"A"}}"#,
);
const COMPLETE: Request = Request(
    REMINDERS,
    "reminders.complete",
    br#"{"list":"L","id":"I","revision":"R"}"#,
);

#[test]
fn standing_lookup_compares_every_key_dimension_independently() {
    #[derive(Debug)]
    enum Dimension {
        Computer,
        Fonso,
        BuiltIn,
        Action,
        Place,
        Generation,
        SharingIdentity(&'static str),
        SharingRevision(&'static str),
        MissingSharing(&'static str),
    }
    use Dimension::*;

    let candidate = CONTACT_EDIT.decode();
    let facts = facts_for(&candidate);
    let exact = [row(&candidate, &facts, &[GROUP, ACCOUNT])];
    let exact_lookup = RuleLookup::Readable(&exact);
    assert_standing(
        standing(decide(
            CONTACT_EDIT.decode(),
            &facts,
            exact_lookup,
            attempt(),
        ))
        .finalize_standing(
            &candidate,
            &facts,
            RuleLookup::Readable(&exact),
            &context(),
            10,
        ),
        VERSION,
    );

    let key = &exact[0].key;
    for dimension in [
        Computer,
        Fonso,
        BuiltIn,
        Action,
        Place,
        Generation,
        SharingIdentity(GROUP),
        SharingRevision(GROUP),
        MissingSharing(GROUP),
        SharingIdentity(ACCOUNT),
        SharingRevision(ACCOUNT),
        MissingSharing(ACCOUNT),
    ] {
        let mut caller = key.caller().clone();
        let mut ability = key.ability();
        let mut action = key.operation();
        let mut place = key.place().to_owned();
        let mut generation = key.generation();
        let mut sharing = key.sharing().clone();
        // Change just the named component, even if a real row would change several together.
        match dimension {
            Computer => caller.computer = "other-computer".into(),
            Fonso => caller.fonso = "other-fonso".into(),
            BuiltIn => ability = Ability::Notes,
            Action => action = Operation::ContactsCreate,
            Place => place = SECOND_GROUP.into(),
            Generation => generation = GrantGeneration(generation.0 + 1),
            SharingIdentity(id) | SharingRevision(id) => {
                let Sharing::VerifiedShared(fact) = sharing.get_mut(id).unwrap() else {
                    panic!("expected a verified shared place");
                };
                match dimension {
                    SharingIdentity(_) => fact.identity = "another-share".into(),
                    _ => fact.revision = "another-share-rev".into(),
                }
            }
            MissingSharing(id) => assert!(sharing.remove(id).is_some()),
        }
        let rows = [RuleRow {
            key: RuleKey::new(caller, ability, action, place, generation, sharing),
            rule_version: VERSION,
        }];
        let decision = decide(
            CONTACT_EDIT.decode(),
            &facts,
            RuleLookup::Readable(&rows),
            attempt(),
        );
        assert!(
            matches!(
                decision,
                Decision::AskOnce {
                    always_offerable: true,
                    ..
                }
            ),
            "{dimension:?} mismatch: {decision:?}"
        );
    }
}

#[test]
fn standing_rule_can_cover_another_item_data_revision_or_invocation_in_the_same_place() {
    let original = CONTACT_EDIT.decode();
    let rows = [row(&original, &facts_for(&original), &[GROUP, ACCOUNT])];
    for (input, invocation) in [
        (CONTACT_EDIT.2, "invocation"),
        (
            br#"{"group":"L","id":"I2","revision":"R","fields":{"family_name":"A"}}"#.as_slice(),
            "invocation",
        ),
        (
            br#"{"group":"L","id":"I","revision":"R","fields":{"family_name":"B"}}"#.as_slice(),
            "invocation",
        ),
        (
            br#"{"group":"L","id":"I","revision":"R2","fields":{"family_name":"A"}}"#.as_slice(),
            "invocation",
        ),
        (CONTACT_EDIT.2, "next-invocation"),
    ] {
        let make = || decode(CONTACT_EDIT.0, CONTACT_EDIT.1, input).unwrap();
        let candidate = make();
        let facts = facts_for(&candidate);
        let pending = standing(decide(
            make(),
            &facts,
            RuleLookup::Readable(&rows),
            Attempt {
                invocation_id: invocation.into(),
                ..attempt()
            },
        ));
        assert_standing(
            pending.finalize_standing(
                &candidate,
                &facts,
                RuleLookup::Readable(&rows),
                &FinalContext {
                    invocation_id: invocation.into(),
                    ..context()
                },
                10,
            ),
            VERSION,
        );
    }
}

#[test]
fn complete_and_reopen_and_note_append_and_edit_do_not_imply_each_other() {
    let reopen = Request(REMINDERS, "reminders.reopen", COMPLETE.2);
    let append = Request(
        NOTES,
        "notes.append",
        br#"{"folder":"L","id":"I","revision":"R","text":"A"}"#,
    );
    let edit = Request(
        NOTES,
        "notes.edit",
        br#"{"folder":"L","id":"I","revision":"R","old_text":"A","new_text":"B"}"#,
    );
    for (saved, requested) in [
        (COMPLETE, reopen),
        (reopen, COMPLETE),
        (append, edit),
        (edit, append),
    ] {
        let facts = facts_for(&requested.decode());
        let rows = [row(&saved.decode(), &facts, &["L"])];
        let lookup = || RuleLookup::Readable(&rows);
        assert_standing(
            standing(decide(saved.decode(), &facts, lookup(), attempt())).finalize_standing(
                &saved.decode(),
                &facts,
                lookup(),
                &context(),
                10,
            ),
            VERSION,
        );
        let _card = prompted(
            decide(requested.decode(), &facts, lookup(), attempt()),
            true,
        );
    }
}

#[test]
fn notes_standing_approval_is_only_for_its_kind_and_private_folder() {
    use crate::changes::target::{PlaceResolution, TargetStore, VerifiedSharing};
    let append = Request(
        NOTES,
        "notes.append",
        br#"{"folder":"L","id":"I","revision":"R","text":"A"}"#,
    );
    let approved = append.decode();
    let rows = [row(&approved, &facts_for(&approved), &["L"])];
    let lookup = RuleLookup::Readable(&rows);
    let elsewhere = Request(
        NOTES,
        "notes.append",
        br#"{"folder":"B","id":"I","revision":"R","text":"A"}"#,
    )
    .decode();
    let facts = facts_for(&elsewhere);
    let _card = prompted(decide(elsewhere, &facts, lookup, attempt()), true);

    for sharing in [
        Sharing::Unknown,
        Sharing::VerifiedShared(VerifiedSharing {
            identity: "sharing-L".into(),
            revision: "share-rev-1".into(),
        }),
    ] {
        let mut facts = facts_for(&approved);
        let TargetStore::Readable(places) = &mut facts.store else {
            unreachable!()
        };
        let PlaceResolution::Unique(place) = &mut places[0].resolution else {
            unreachable!()
        };
        place.sharing = sharing;
        let old_rule_for_same_sharing = [row(&approved, &facts, &["L"])];
        let _card = prompted(
            decide(
                append.decode(),
                &facts,
                RuleLookup::Readable(&old_rule_for_same_sharing),
                attempt(),
            ),
            false,
        );
    }
}

#[test]
fn same_display_label_in_two_accounts_does_not_share_approval() {
    let lists = ["list-account-1", "list-account-2"].map(|id| Container {
        id: id.into(),
        title: Some("Groceries".into()),
        truncated: vec![],
    });
    let make = |index: usize| {
        let input = serde_json::json!({"list": lists[index].id, "id": "I", "revision": "R"});
        decode(
            REMINDERS,
            "reminders.complete",
            input.to_string().as_bytes(),
        )
        .unwrap()
    };
    let mut first = facts_for(&make(0));
    resolved_mut(&mut first, &lists[0].id).source = "account-1".into();
    let mut second = facts_for(&make(1));
    resolved_mut(&mut second, &lists[1].id).source = "account-2".into();
    let rows = [row(&make(0), &first, &[&lists[0].id])];
    assert_standing(
        standing(decide(
            make(0),
            &first,
            RuleLookup::Readable(&rows),
            attempt(),
        ))
        .finalize_standing(
            &make(0),
            &first,
            RuleLookup::Readable(&rows),
            &context(),
            10,
        ),
        VERSION,
    );
    let _card = prompted(
        decide(make(1), &second, RuleLookup::Readable(&rows), attempt()),
        true,
    );
}

#[test]
fn a_private_place_becoming_shared_between_invocations_requires_a_new_card() {
    let candidate = COMPLETE.decode();
    let mut facts = facts_for(&candidate);
    let Sharing::VerifiedShared(sharing) = resolved_mut(&mut facts, "L").sharing.clone() else {
        panic!("expected a verified shared place");
    };
    resolved_mut(&mut facts, "L").sharing = Sharing::VerifiedPrivate(sharing.clone());
    let rows = [row(&candidate, &facts, &["L"])];
    assert_standing(
        standing(decide(
            COMPLETE.decode(),
            &facts,
            RuleLookup::Readable(&rows),
            attempt(),
        ))
        .finalize_standing(
            &candidate,
            &facts,
            RuleLookup::Readable(&rows),
            &context(),
            10,
        ),
        VERSION,
    );

    resolved_mut(&mut facts, "L").sharing = Sharing::VerifiedShared(sharing);
    let pending = prompted(
        decide(
            COMPLETE.decode(),
            &facts,
            RuleLookup::Readable(&rows),
            Attempt {
                invocation_id: "next-invocation".into(),
                attempt_id: "next-attempt".into(),
                ..attempt()
            },
        ),
        true,
    );
    let outcome = pending.finalize_answer(
        &candidate,
        &facts,
        RuleLookup::Readable(&rows),
        &FinalContext {
            invocation_id: "next-invocation".into(),
            attempt_id: "next-attempt".into(),
            ..context()
        },
        10,
        &crate::changes::approval::CardAnswer {
            attempt_id: "next-attempt".into(),
            ..answer(Choice::Always)
        },
    );
    let Outcome::CommitAndSave {
        key,
        expect: SaveExpectation::Absent,
    } = outcome
    else {
        panic!("expected a new exact rule, got {outcome:?}");
    };
    assert_eq!(key, row(&candidate, &facts, &["L"]).key);
    assert_ne!(key, rows[0].key);
}

#[test]
fn a_reenabled_grant_requires_a_new_generation_rule() {
    let candidate = COMPLETE.decode();
    let mut facts = facts_for(&candidate);
    let rows = [row(&candidate, &facts, &["L"])];
    let evaluate = |facts: &TargetFacts| {
        decide(
            COMPLETE.decode(),
            facts,
            RuleLookup::Readable(&rows),
            attempt(),
        )
    };
    let _original = standing(evaluate(&facts));

    facts.grant.as_mut().unwrap().enabled = KnownBool::No;
    assert!(matches!(evaluate(&facts), Decision::Refuse(Refuse::Grant)));
    let next = GrantGeneration(rows[0].key.generation().0 + 1);
    facts.current_generation = Some(next);
    facts.grant.as_mut().unwrap().enabled = KnownBool::Yes;
    assert!(matches!(evaluate(&facts), Decision::Refuse(Refuse::Grant)));
    facts.grant.as_mut().unwrap().generation = next;
    assert!(matches!(
        evaluate(&facts),
        Decision::Refuse(Refuse::StaleRead)
    ));
    read_mut(&mut facts).generation = next;
    let _card = prompted(evaluate(&facts), true);

    let fresh_rows = [row(&candidate, &facts, &["L"])];
    assert_standing(
        standing(decide(
            COMPLETE.decode(),
            &facts,
            RuleLookup::Readable(&fresh_rows),
            attempt(),
        ))
        .finalize_standing(
            &candidate,
            &facts,
            RuleLookup::Readable(&fresh_rows),
            &context(),
            10,
        ),
        VERSION,
    );
}

#[test]
fn a_recreated_rule_cannot_finish_an_attempt_bound_to_the_old_version() {
    let candidate = COMPLETE.decode();
    let facts = facts_for(&candidate);
    let original = [row(&candidate, &facts, &["L"])];
    let old = standing(decide(
        COMPLETE.decode(),
        &facts,
        RuleLookup::Readable(&original),
        attempt(),
    ));
    let _card = prompted(
        decide(
            COMPLETE.decode(),
            &facts,
            RuleLookup::Readable(&[]),
            attempt(),
        ),
        true,
    );
    let version = RuleVersion(VERSION.0 + 1);
    let recreated = [RuleRow {
        key: original[0].key.clone(),
        rule_version: version,
    }];
    assert_outcome_refuse(
        old.finalize_standing(
            &candidate,
            &facts,
            RuleLookup::Readable(&recreated),
            &context(),
            10,
        ),
        Refuse::LookupChanged,
    );
    let fresh = standing(decide(
        COMPLETE.decode(),
        &facts,
        RuleLookup::Readable(&recreated),
        attempt(),
    ));
    assert_standing(
        fresh.finalize_standing(
            &candidate,
            &facts,
            RuleLookup::Readable(&recreated),
            &context(),
            10,
        ),
        version,
    );
}
