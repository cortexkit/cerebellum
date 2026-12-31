use super::{fixtures::*, pairs::PAIRS, CALENDAR, CONTACTS, NOTES, REMINDERS};
use crate::changes::{
    approval::{
        decide, Attempt, CardAnswer, Choice, FinalContext, InvocationState, Outcome, Pending,
        RuleLookup, RuleRow,
    },
    decode,
    target::{
        GrantGeneration, KnownBool, LinkedContacts, Sharing, TargetDetails, TargetFacts,
        TargetStore,
    },
    Change, Refuse,
};

const REMINDER: Request = Request(
    REMINDERS,
    "reminders.edit",
    br#"{"list":"L","id":"I","revision":"R","fields":{"title":"A"}}"#,
);
const EVENT: Request = Request(
    CALENDAR,
    "events.edit",
    br#"{"calendar":"L","id":"I","revision":"R","fields":{"title":"A"}}"#,
);
const CONTACT: Request = Request(
    CONTACTS,
    "contacts.edit",
    br#"{"group":"L","id":"I","revision":"R","fields":{"given_name":"A"}}"#,
);
const NOTE: Request = Request(
    NOTES,
    "notes.edit",
    br#"{"folder":"L","id":"I","revision":"R","old_text":"A","new_text":"B"}"#,
);

// Bind a fresh pending for each path to the same change and facts.
struct Paths {
    prompted: Pending,
    standing: Pending,
    rows: [RuleRow; 1],
}

impl Paths {
    fn bind(request: Request, facts: &TargetFacts) -> Self {
        let candidate = request.decode();
        let rows = [row(&candidate, facts, &standing_places(&candidate))];
        Self {
            prompted: prompted(
                decide(
                    request.decode(),
                    facts,
                    RuleLookup::Readable(&[]),
                    attempt(),
                ),
                true,
            ),
            standing: standing(decide(
                candidate,
                facts,
                RuleLookup::Readable(&rows),
                attempt(),
            )),
            rows,
        }
    }

    fn finish(
        self,
        candidate: &Change,
        facts: &TargetFacts,
        context: &FinalContext,
        now: u64,
    ) -> [Outcome; 2] {
        [
            self.prompted.finalize_answer(
                candidate,
                facts,
                RuleLookup::Readable(&[]),
                context,
                now,
                &answer(Choice::Once),
            ),
            self.standing.finalize_standing(
                candidate,
                facts,
                RuleLookup::Readable(&self.rows),
                context,
                now,
            ),
        ]
    }
}

fn assert_both_refuse(paths: [Outcome; 2], expected: Refuse) {
    for (outcome, path) in paths.into_iter().zip(["prompted", "standing"]) {
        assert!(
            matches!(outcome, Outcome::Refuse(code) if code == expected),
            "{path}: expected {expected:?}, got {outcome:?}"
        );
    }
}

#[test]
fn equivalent_spelling_commits_but_changed_strings_diverge_on_both_paths() {
    for request in [REMINDER, EVENT, CONTACT, NOTE] {
        let change = request.decode();
        let facts = facts_for(&change);
        let original = std::str::from_utf8(request.2).unwrap();
        let candidate = |text| {
            decode(
                request.0,
                request.1,
                original.replace(r#""A""#, text).as_bytes(),
            )
            .unwrap()
        };
        let equivalent = candidate(r#""\u0041""#);
        let [card, rule] = Paths::bind(request, &facts).finish(&equivalent, &facts, &context(), 10);
        assert_once(card);
        assert_standing(rule, VERSION);

        let changed = candidate(r#""B""#);
        assert_both_refuse(
            Paths::bind(request, &facts).finish(&changed, &facts, &context(), 10),
            Refuse::Diverged,
        );
    }
}

#[test]
fn substituting_only_the_item_revision_or_place_diverges_even_with_valid_facts() {
    let original = facts_for(&REMINDER.decode());
    for input in [
        br#"{"list":"L","id":"I2","revision":"R","fields":{"title":"A"}}"#.as_slice(),
        br#"{"list":"L","id":"I","revision":"R2","fields":{"title":"A"}}"#,
        br#"{"list":"L2","id":"I","revision":"R","fields":{"title":"A"}}"#,
    ] {
        let replacement = Request(REMINDER.0, REMINDER.1, input);
        let candidate = replacement.decode();
        let fresh = facts_for(&candidate);
        let [card, rule] =
            Paths::bind(replacement, &fresh).finish(&candidate, &fresh, &context(), 10);
        assert_once(card);
        assert_standing(rule, VERSION);
        assert_both_refuse(
            Paths::bind(REMINDER, &original).finish(&candidate, &fresh, &context(), 10),
            Refuse::Diverged,
        );
    }
}

#[test]
fn nullable_member_presence_and_array_order_are_bound_on_both_paths() {
    for (app, action, original, changed) in [
        (REMINDERS, "reminders.edit",
            br#"{"list":"L","id":"I","revision":"R","fields":{"title":"A","notes":null}}"#.as_slice(),
            REMINDER.2),
        (CONTACTS, "contacts.edit",
            br#"{"group":"L","id":"I","revision":"R","fields":{"phones":[{"label":null,"value":"1"},{"label":null,"value":"2"}]}}"#.as_slice(),
            br#"{"group":"L","id":"I","revision":"R","fields":{"phones":[{"label":null,"value":"2"},{"label":null,"value":"1"}]}}"#.as_slice()),
    ] {
        let request = Request(app, action, original);
        let candidate = decode(app, action, changed).unwrap();
        let facts = facts_for(&request.decode());
        assert_both_refuse(
            Paths::bind(request, &facts).finish(&candidate, &facts, &context(), 10),
            Refuse::Diverged,
        );
    }
}

#[test]
fn invitees_appearing_and_reminders_list_moving_invalidate_both_pendings() {
    let event = EVENT.decode();
    let mut facts = facts_for(&event);
    let bound = Paths::bind(EVENT, &facts);
    let TargetDetails::Events(details) = &mut fresh_mut(&mut facts).details else {
        panic!("expected event facts");
    };
    details.invitees = KnownBool::Yes;
    // The change is still valid, but now needs its own confirmation with no Always option.
    assert_once(once(EVENT.decode(), &event, &facts, false));
    assert_both_refuse(
        bound.finish(&event, &facts, &context(), 10),
        Refuse::Diverged,
    );

    let reminder = REMINDER.decode();
    let mut facts = facts_for(&reminder);
    let bound = Paths::bind(REMINDER, &facts);
    resolved_mut(&mut facts, "L").source = "moved-to-another-account".into();
    assert_both_refuse(
        bound.finish(&reminder, &facts, &context(), 10),
        Refuse::Diverged,
    );
}

#[test]
fn contact_linked_state_and_memberships_are_checked_at_commit() {
    let candidate = CONTACT.decode();
    let initial = facts_for(&candidate);
    for linked in [LinkedContacts::SomeOutside, LinkedContacts::Unknown] {
        let mut fresh = facts_for(&candidate);
        contact_mut(&mut fresh).linked = linked;
        assert_both_refuse(
            Paths::bind(CONTACT, &initial).finish(&candidate, &fresh, &context(), 10),
            Refuse::LinkedContact,
        );
    }

    let mut initial = facts_for(&candidate);
    initial
        .grant
        .as_mut()
        .unwrap()
        .picked_places
        .as_mut()
        .unwrap()
        .insert(SECOND_GROUP.into());
    let bound = Paths::bind(CONTACT, &initial);
    // The second group was already picked and writable; only actual membership changed.
    contact_mut(&mut initial)
        .location
        .as_mut()
        .unwrap()
        .memberships
        .push(membership(SECOND_GROUP));
    assert_once(once(CONTACT.decode(), &candidate, &initial, false));
    assert_both_refuse(
        bound.finish(&candidate, &initial, &context(), 10),
        Refuse::Diverged,
    );
}

#[test]
fn either_sharing_component_of_either_affected_place_is_bound_on_both_paths() {
    let candidate = CONTACT.decode();
    let initial = facts_for(&candidate);
    for id in [GROUP, ACCOUNT] {
        for change_identity in [true, false] {
            let mut fresh = facts_for(&candidate);
            let Sharing::VerifiedShared(sharing) = &mut resolved_mut(&mut fresh, id).sharing else {
                panic!("expected a verified shared place");
            };
            if change_identity {
                sharing.identity = "new-sharing-identity".into();
            } else {
                sharing.revision = "new-sharing-revision".into();
            }
            assert_both_refuse(
                Paths::bind(CONTACT, &initial).finish(&candidate, &fresh, &context(), 10),
                Refuse::Diverged,
            );
        }
    }
}

#[test]
fn revocation_and_reenable_invalidate_both_pendings_even_for_creates() {
    for &request in PAIRS
        .iter()
        .filter(|request| !request.1.ends_with(".delete"))
    {
        let candidate = request.decode();
        let initial = facts_for(&candidate);
        let mut fresh = facts_for(&candidate);
        let grant = fresh.grant.as_mut().unwrap();
        let new_generation = GrantGeneration(grant.generation.0 + 1);
        grant.enabled = KnownBool::No;
        assert_both_refuse(
            Paths::bind(request, &initial).finish(&candidate, &fresh, &context(), 10),
            Refuse::Grant,
        );

        let grant = fresh.grant.as_mut().unwrap();
        grant.enabled = KnownBool::Yes;
        grant.generation = new_generation;
        fresh.current_generation = Some(new_generation);
        if candidate.existing().is_some() {
            read_mut(&mut fresh).generation = new_generation;
        }
        let [card, rule] = Paths::bind(request, &fresh).finish(&candidate, &fresh, &context(), 10);
        assert_once(card);
        assert_standing(rule, VERSION);
        assert_both_refuse(
            Paths::bind(request, &initial).finish(&candidate, &fresh, &context(), 10),
            Refuse::Diverged,
        );
    }
}

#[test]
fn unavailable_target_store_at_commit_refuses_both_paths() {
    for request in [REMINDER, EVENT, CONTACT, NOTE] {
        let candidate = request.decode();
        let mut facts = facts_for(&candidate);
        let bound = Paths::bind(request, &facts);
        facts.store = TargetStore::Unavailable;
        assert_both_refuse(
            bound.finish(&candidate, &facts, &context(), 10),
            Refuse::Place,
        );
    }
}

#[test]
fn both_finalizers_require_bound_context_live_state_and_a_strictly_future_deadline() {
    for request in [REMINDER, EVENT, CONTACT, NOTE] {
        let candidate = request.decode();
        let facts = facts_for(&candidate);
        let deadline = attempt().deadline;
        let finalize =
            |context, now| Paths::bind(request, &facts).finish(&candidate, &facts, &context, now);

        let [card, rule] = finalize(context(), deadline - 1);
        assert_once(card);
        assert_standing(rule, VERSION);
        assert_both_refuse(finalize(context(), deadline), Refuse::Expired);
        for state in [InvocationState::Cancelled, InvocationState::Stopped] {
            assert_both_refuse(
                finalize(FinalContext { state, ..context() }, deadline - 1),
                Refuse::NotLive,
            );
        }
        for changed in [
            FinalContext {
                invocation_id: "wrong-invocation".into(),
                ..context()
            },
            FinalContext {
                attempt_id: "wrong-attempt".into(),
                ..context()
            },
            FinalContext {
                deadline: deadline + 10,
                ..context()
            },
        ] {
            assert_both_refuse(finalize(changed, deadline - 1), Refuse::ContextMismatch);
        }
        assert_both_refuse(
            finalize(
                FinalContext {
                    deadline: deadline + 10,
                    ..context()
                },
                deadline + 1,
            ),
            Refuse::ContextMismatch,
        );
    }
}

#[test]
fn finalizers_do_not_accept_the_other_mode() {
    for request in [REMINDER, EVENT, CONTACT, NOTE] {
        let candidate = request.decode();
        let facts = facts_for(&candidate);
        let Paths {
            prompted,
            standing,
            rows,
        } = Paths::bind(request, &facts);
        assert_outcome_refuse(
            prompted.finalize_standing(
                &candidate,
                &facts,
                RuleLookup::Readable(&[]),
                &context(),
                10,
            ),
            Refuse::ModeMismatch,
        );
        assert_outcome_refuse(
            standing.finalize_answer(
                &candidate,
                &facts,
                RuleLookup::Readable(&rows),
                &context(),
                10,
                &answer(Choice::Once),
            ),
            Refuse::ModeMismatch,
        );
    }
}

#[test]
fn one_card_answer_cannot_authorize_an_identical_create_in_the_same_invocation() {
    for &request in PAIRS
        .iter()
        .filter(|request| request.1.ends_with(".create"))
    {
        let candidate = request.decode();
        let facts = facts_for(&candidate);
        let begin = |attempt_id: &str| {
            prompted(
                decide(
                    request.decode(),
                    &facts,
                    RuleLookup::Readable(&[]),
                    Attempt {
                        attempt_id: attempt_id.into(),
                        ..attempt()
                    },
                ),
                true,
            )
        };
        let finalize = |pending: Pending, attempt_id: &str, card: &CardAnswer| {
            pending.finalize_answer(
                &candidate,
                &facts,
                RuleLookup::Readable(&[]),
                &FinalContext {
                    attempt_id: attempt_id.into(),
                    ..context()
                },
                10,
                card,
            )
        };
        let first = begin("attempt");
        let second = begin("second-attempt");
        let first_answer = answer(Choice::Once);
        assert_outcome_refuse(
            finalize(second, "second-attempt", &first_answer),
            Refuse::ContextMismatch,
        );
        assert_once(finalize(first, "attempt", &first_answer));
        assert_once(finalize(
            begin("another-attempt"),
            "another-attempt",
            &CardAnswer {
                attempt_id: "another-attempt".into(),
                choice: Choice::Once,
            },
        ));
    }
}
