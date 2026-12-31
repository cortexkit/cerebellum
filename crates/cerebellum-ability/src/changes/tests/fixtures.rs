use crate::changes::{
    approval::{
        decide, Attempt, CardAnswer, Choice, Decision, FinalContext, InvocationState, Outcome,
        Pending, Provenance, RuleKey, RuleLookup, RuleRow, RuleVersion,
    },
    decode,
    target::{
        Access, AuthorizedRead, Caller, ContactFacts, ContactLocation, ContactMembership,
        ContactNames, Destination, DueKind, EventFacts, EventProjection, EventRole, FreshTarget,
        GrantGeneration,
        KnownBool::{No, Yes},
        LinkedContacts, NoteFacts, PlaceFact, PlaceResolution, PostalFacts, ReminderFacts,
        ResolvedPlace, ResolvedPlaceKind, Sharing, SpanKind, Subject, TargetDetails, TargetFacts,
        TargetStore, VerifiedSharing, WriteGrant,
    },
    Ability, Change, Refuse,
};

pub(super) const GROUP: &str = "L";
pub(super) const ACCOUNT: &str = "A";
pub(super) const SECOND_GROUP: &str = "G2";
pub(super) const VERSION: RuleVersion = RuleVersion(42);
const GENERATION: GrantGeneration = GrantGeneration(7);

#[derive(Clone, Copy)]
pub(super) struct Request(pub &'static str, pub &'static str, pub &'static [u8]);

impl Request {
    pub(super) fn decode(self) -> Change {
        decode(self.0, self.1, self.2).unwrap()
    }
}

pub(super) fn place(id: &str, kind: ResolvedPlaceKind) -> PlaceFact {
    let sharing = VerifiedSharing {
        identity: format!("sharing-{id}"),
        revision: "share-rev-1".into(),
    };
    PlaceFact {
        id: id.into(),
        resolution: PlaceResolution::Unique(ResolvedPlace {
            source: "synthetic-source".into(),
            kind,
            access: Access::Write,
            sharing: if kind == ResolvedPlaceKind::Folder {
                Sharing::VerifiedPrivate(sharing)
            } else {
                Sharing::VerifiedShared(sharing)
            },
        }),
    }
}

pub(super) fn membership(id: &str) -> ContactMembership {
    ContactMembership {
        id: id.into(),
        kind: ResolvedPlaceKind::ContactGroup,
    }
}

pub(super) fn location(groups: &[&str]) -> ContactLocation {
    ContactLocation {
        owning_account: ACCOUNT.into(),
        memberships: groups.iter().map(|id| membership(id)).collect(),
    }
}

fn base(ability: Ability, request_place: &str, subject: Subject) -> TargetFacts {
    let caller = Caller {
        computer: "synthetic-computer".into(),
        fonso: "synthetic-fonso".into(),
    };
    let places = match ability {
        Ability::Reminders => vec![place(request_place, ResolvedPlaceKind::List)],
        Ability::Calendar => vec![place(request_place, ResolvedPlaceKind::Calendar)],
        Ability::Notes => vec![place(request_place, ResolvedPlaceKind::Folder)],
        Ability::Contacts => vec![
            place(GROUP, ResolvedPlaceKind::ContactGroup),
            place(ACCOUNT, ResolvedPlaceKind::ContactAccount),
            place(SECOND_GROUP, ResolvedPlaceKind::ContactGroup),
        ],
    };
    TargetFacts {
        caller: caller.clone(),
        current_generation: Some(GENERATION),
        grant: Some(WriteGrant {
            caller,
            ability,
            generation: GENERATION,
            enabled: Yes,
            write_opt_in: Yes,
            access: Access::Write,
            picked_places: Some([request_place.into()].into()),
        }),
        store: TargetStore::Readable(places),
        subject,
    }
}

pub(super) fn existing(ability: Ability) -> TargetFacts {
    existing_at(ability, "L", "I", "R")
}

pub(super) fn existing_at(ability: Ability, id: &str, item: &str, revision: &str) -> TargetFacts {
    let details = match ability {
        Ability::Reminders => TargetDetails::Reminders(ReminderFacts {
            recurring: No,
            due: DueKind::Instant,
        }),
        Ability::Calendar => TargetDetails::Events(EventFacts {
            recurring: No,
            role: EventRole::Organizer,
            invitees: No,
            span_kind: SpanKind::Timed,
        }),
        Ability::Contacts => TargetDetails::Contacts(ContactFacts {
            location: Some(location(if id == ACCOUNT { &[] } else { &[GROUP] })),
            names: Some(ContactNames {
                given_name: Some("Current".into()),
                family_name: None,
                organization: None,
            }),
            linked: LinkedContacts::AllInScope,
            postal: PostalFacts {
                revision_covers_addresses: Yes,
                current_addresses_displayable: Yes,
                replacement_preserves_other_content: Yes,
            },
        }),
        Ability::Notes => TargetDetails::Notes(NoteFacts {
            locked: No,
            change_fits: Yes,
        }),
    };
    let mut facts = base(
        ability,
        id,
        Subject::Existing {
            read: None,
            fresh: None,
        },
    );
    facts.subject = Subject::Existing {
        read: Some(AuthorizedRead {
            caller: facts.caller.clone(),
            ability,
            generation: GENERATION,
            place: id.into(),
            item: item.into(),
            revision: revision.into(),
            untruncated: Yes,
        }),
        fresh: Some(Box::new(FreshTarget {
            place: id.into(),
            item: item.into(),
            revision: revision.into(),
            complete: Yes,
            details,
        })),
    };
    facts
}

pub(super) fn creating(ability: Ability, id: &str) -> TargetFacts {
    let destination = match ability {
        Ability::Reminders => Destination::Reminders,
        Ability::Calendar => Destination::Events(Some(EventProjection {
            recurring: No,
            role: EventRole::Organizer,
            invitees: No,
        })),
        Ability::Contacts => Destination::Contacts {
            owning_account: Some(ACCOUNT.into()),
            projected: Some(location(if id == ACCOUNT { &[] } else { &[GROUP] })),
        },
        Ability::Notes => Destination::Notes,
    };
    base(ability, id, Subject::Create(destination))
}

pub(super) fn facts_for(change: &Change) -> TargetFacts {
    match change.existing() {
        Some(item) => existing_at(change.ability(), change.place(), &item.id, &item.revision),
        None => creating(change.ability(), change.place()),
    }
}

pub(super) fn standing_places(change: &Change) -> Vec<&str> {
    if change.ability() == Ability::Contacts && change.place() != ACCOUNT {
        vec![change.place(), ACCOUNT]
    } else {
        vec![change.place()]
    }
}

pub(super) fn read_mut(facts: &mut TargetFacts) -> &mut AuthorizedRead {
    match &mut facts.subject {
        Subject::Existing {
            read: Some(read), ..
        } => read,
        _ => panic!("expected a scoped read"),
    }
}

pub(super) fn fresh_mut(facts: &mut TargetFacts) -> &mut FreshTarget {
    match &mut facts.subject {
        Subject::Existing {
            fresh: Some(fresh), ..
        } => fresh,
        _ => panic!("expected fresh item facts"),
    }
}

pub(super) fn contact_mut(facts: &mut TargetFacts) -> &mut ContactFacts {
    match &mut fresh_mut(facts).details {
        TargetDetails::Contacts(contact) => contact,
        _ => panic!("expected contact facts"),
    }
}

pub(super) fn place_fact_mut<'a>(facts: &'a mut TargetFacts, id: &str) -> &'a mut PlaceFact {
    match &mut facts.store {
        TargetStore::Readable(places) => places.iter_mut().find(|place| place.id == id).unwrap(),
        _ => panic!("expected a readable target store"),
    }
}

pub(super) fn resolved_mut<'a>(facts: &'a mut TargetFacts, id: &str) -> &'a mut ResolvedPlace {
    match &mut place_fact_mut(facts, id).resolution {
        PlaceResolution::Unique(place) => place,
        _ => panic!("expected a unique place"),
    }
}

pub(super) fn row(change: &Change, facts: &TargetFacts, ids: &[&str]) -> RuleRow {
    let TargetStore::Readable(places) = &facts.store else {
        panic!("expected a readable store")
    };
    let sharing = ids
        .iter()
        .map(|&id| {
            let place = places.iter().find(|place| place.id == id).unwrap();
            let PlaceResolution::Unique(resolved) = &place.resolution else {
                panic!("expected a unique place")
            };
            (id.into(), resolved.sharing.clone())
        })
        .collect();
    RuleRow {
        key: RuleKey::new(
            facts.caller.clone(),
            change.ability(),
            change.operation(),
            change.place().into(),
            facts.current_generation.unwrap(),
            sharing,
        ),
        rule_version: VERSION,
    }
}

pub(super) fn attempt() -> Attempt {
    Attempt {
        invocation_id: "invocation".into(),
        attempt_id: "attempt".into(),
        deadline: 100,
    }
}

pub(super) fn context() -> FinalContext {
    FinalContext {
        invocation_id: "invocation".into(),
        attempt_id: "attempt".into(),
        deadline: 100,
        state: InvocationState::Live,
    }
}

pub(super) fn answer(choice: Choice) -> CardAnswer {
    CardAnswer {
        attempt_id: "attempt".into(),
        choice,
    }
}

pub(super) fn prompted(decision: Decision, expected_offerable: bool) -> Pending {
    match decision {
        Decision::AskOnce {
            pending,
            always_offerable,
        } => {
            assert_eq!(always_offerable, expected_offerable);
            pending
        }
        other => panic!("expected one-time prompt, got {other:?}"),
    }
}

pub(super) fn standing(decision: Decision) -> Pending {
    match decision {
        Decision::AllowedByStandingRule { pending } => pending,
        other => panic!("expected standing decision, got {other:?}"),
    }
}

pub(super) fn once(
    change: Change,
    candidate: &Change,
    facts: &TargetFacts,
    offerable: bool,
) -> Outcome {
    prompted(
        decide(change, facts, RuleLookup::Readable(&[]), attempt()),
        offerable,
    )
    .finalize_answer(
        candidate,
        facts,
        RuleLookup::Readable(&[]),
        &context(),
        10,
        &answer(Choice::Once),
    )
}

pub(super) fn assert_once(outcome: Outcome) {
    assert!(
        matches!(
            outcome,
            Outcome::Commit {
                provenance: Provenance::Once
            }
        ),
        "{outcome:?}"
    );
}

pub(super) fn assert_standing(outcome: Outcome, version: RuleVersion) {
    assert!(
        matches!(
            outcome,
            Outcome::Commit {
                provenance: Provenance::StandingRule { rule_version }
            } if rule_version == version
        ),
        "expected standing rule version {}, got {outcome:?}",
        version.0
    );
}

pub(super) fn assert_outcome_refuse(outcome: Outcome, expected: Refuse) {
    match outcome {
        Outcome::Refuse(code) => assert_eq!(code, expected),
        other => panic!("expected {expected:?}, got {other:?}"),
    }
}
