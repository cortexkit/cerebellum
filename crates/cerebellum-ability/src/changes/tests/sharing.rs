use super::{fixtures::*, pairs::PAIRS, CONTACTS};
use crate::changes::{
    approval::{
        decide, CardSharing, Choice, Decision, Outcome, RuleLookup, RuleRow, SaveExpectation,
    },
    target::{Sharing, VerifiedSharing},
    Ability, Refuse,
};

const CONTACT_EDIT: Request = Request(
    CONTACTS,
    "contacts.edit",
    br#"{"group":"L","id":"I","revision":"R","fields":{"family_name":"A"}}"#,
);

#[test]
fn unknown_sharing_allows_a_card_for_every_operation() {
    for &request in PAIRS {
        let candidate = request.decode();
        let mut facts = facts_for(&candidate);
        for id in standing_places(&candidate) {
            resolved_mut(&mut facts, id).sharing = Sharing::Unknown;
        }
        let decision = decide(
            request.decode(),
            &facts,
            RuleLookup::Readable(&[]),
            attempt(),
        );
        assert!(
            matches!(decision, Decision::AskOnce { .. }),
            "{}: {decision:?}",
            request.1
        );
        assert_eq!(decision.card_sharing(), Some(CardSharing::MayBeShared));
        // Only Notes requires verified private sharing for a standing rule.
        let always = candidate.ability() != Ability::Notes && !request.1.ends_with(".delete");
        let pending = prompted(decision, always);
        assert_once(pending.finalize_answer(
            &candidate,
            &facts,
            RuleLookup::Readable(&[]),
            &context(),
            10,
            &answer(Choice::Once),
        ));
    }
}

#[test]
fn learning_a_contact_place_is_shared_invalidates_the_rule_and_pending_approvals() {
    let request = CONTACT_EDIT;
    let candidate = request.decode();
    let unknown_facts = || {
        let mut facts = facts_for(&candidate);
        for id in [ACCOUNT, GROUP] {
            resolved_mut(&mut facts, id).sharing = Sharing::Unknown;
        }
        facts
    };
    let original = unknown_facts();
    let empty = || RuleLookup::Readable(&[]);
    let prompt = || {
        prompted(
            decide(request.decode(), &original, empty(), attempt()),
            true,
        )
    };
    let Outcome::CommitAndSave {
        key,
        expect: SaveExpectation::Absent,
    } = prompt().finalize_answer(
        &candidate,
        &unknown_facts(),
        empty(),
        &context(),
        10,
        &answer(Choice::Always),
    )
    else {
        panic!("expected a rule for the unknown sharing state");
    };
    assert_eq!(key.sharing().len(), 2);
    for id in [ACCOUNT, GROUP] {
        assert!(matches!(key.sharing().get(id), Some(Sharing::Unknown)));
    }
    let rows = [RuleRow {
        key,
        rule_version: VERSION,
    }];
    let lookup = || RuleLookup::Readable(&rows);
    let approved = || standing(decide(request.decode(), &original, lookup(), attempt()));
    assert_standing(
        approved().finalize_standing(&candidate, &unknown_facts(), lookup(), &context(), 10),
        VERSION,
    );

    for id in [ACCOUNT, GROUP] {
        let mut shared = unknown_facts();
        resolved_mut(&mut shared, id).sharing = Sharing::VerifiedShared(VerifiedSharing {
            identity: format!("shared-{id}"),
            revision: "s0".into(),
        });
        let decision = decide(request.decode(), &shared, lookup(), attempt());
        assert_eq!(decision.card_sharing(), Some(CardSharing::KnownShared));
        prompted(decision, true);
        assert_outcome_refuse(
            prompt().finalize_answer(
                &candidate,
                &shared,
                empty(),
                &context(),
                10,
                &answer(Choice::Always),
            ),
            Refuse::Diverged,
        );
        assert_outcome_refuse(
            approved().finalize_standing(&candidate, &shared, lookup(), &context(), 10),
            Refuse::Diverged,
        );
    }
}

#[test]
fn card_disclosure_covers_all_affected_places_even_with_a_standing_rule() {
    let request = CONTACT_EDIT;
    let candidate = request.decode();
    let private = |id: &str| {
        Sharing::VerifiedPrivate(VerifiedSharing {
            identity: format!("private-{id}"),
            revision: "s0".into(),
        })
    };
    let mut facts = facts_for(&candidate);
    resolved_mut(&mut facts, ACCOUNT).sharing = private(ACCOUNT);
    resolved_mut(&mut facts, GROUP).sharing = private(GROUP);
    let rows = [row(&candidate, &facts, &[ACCOUNT, GROUP])];
    let decision = decide(
        request.decode(),
        &facts,
        RuleLookup::Readable(&rows),
        attempt(),
    );
    assert_eq!(decision.card_sharing(), Some(CardSharing::KnownPrivate));
    standing(decision);

    for id in [ACCOUNT, GROUP] {
        resolved_mut(&mut facts, id).sharing = Sharing::Unknown;
        let decision = decide(
            request.decode(),
            &facts,
            RuleLookup::Readable(&rows),
            attempt(),
        );
        assert_eq!(decision.card_sharing(), Some(CardSharing::MayBeShared));
        prompted(decision, true);
        resolved_mut(&mut facts, id).sharing = private(id);
    }

    facts.grant = None;
    let refused = decide(
        request.decode(),
        &facts,
        RuleLookup::Readable(&rows),
        attempt(),
    );
    assert_eq!(refused.card_sharing(), None);
    assert!(matches!(refused, Decision::Refuse(Refuse::Grant)));
}
