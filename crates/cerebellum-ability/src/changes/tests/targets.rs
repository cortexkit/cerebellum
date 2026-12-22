use super::{fixtures::*, pairs::all_existing, CALENDAR, CONTACTS, NOTES, REMINDERS};
use crate::changes::{
    approval::{decide, Choice, Decision, Outcome, Provenance, RuleLookup},
    decode,
    target::{
        validate, Access, Destination, DueKind, EventFacts, EventProjection, EventRole,
        GrantGeneration,
        KnownBool::{No, Unknown, Yes},
        LinkedContacts, NoteFacts, PlaceResolution, ReminderFacts, ResolvedPlaceKind, Sharing,
        SpanKind, Subject, TargetDetails, TargetFacts, TargetStore, ValidatedTarget,
    },
    Ability, Change, Refuse,
};

const COMPLETE: Request = Request(
    REMINDERS,
    "reminders.complete",
    br#"{"list":"L","id":"I","revision":"R"}"#,
);
const EVENT_TITLE: Request = Request(
    CALENDAR,
    "events.edit",
    br#"{"calendar":"L","id":"I","revision":"R","fields":{"title":"A"}}"#,
);
const EVENT_DELETE: Request = Request(
    CALENDAR,
    "events.delete",
    br#"{"calendar":"L","id":"I","revision":"R"}"#,
);
const EVENT_CREATE: Request = Request(
    CALENDAR,
    "events.create",
    br#"{"calendar":"L","fields":{"title":"A","start_ms":0,"end_ms":1}}"#,
);
const NOTE_APPEND: Request = Request(
    NOTES,
    "notes.append",
    br#"{"folder":"L","id":"I","revision":"R","text":"A"}"#,
);
const NOTE_BODY: Request = Request(
    NOTES,
    "notes.edit",
    br#"{"folder":"L","id":"I","revision":"R","fields":{"body":""}}"#,
);
const NOTE_TITLE: Request = Request(
    NOTES,
    "notes.edit",
    br#"{"folder":"L","id":"I","revision":"R","fields":{"title":"A"}}"#,
);
const NOTE_DELETE: Request = Request(
    NOTES,
    "notes.delete",
    br#"{"folder":"L","id":"I","revision":"R"}"#,
);
const CONTACT_EDIT: Request = Request(
    CONTACTS,
    "contacts.edit",
    br#"{"group":"L","id":"I","revision":"R","fields":{"given_name":"A"}}"#,
);

fn valid(change: &Change, facts: &TargetFacts) -> ValidatedTarget {
    validate(change, facts)
        .unwrap_or_else(|code| panic!("expected valid {:?}, got {code:?}", change.operation()))
}

fn refuses(change: &Change, facts: &TargetFacts, code: Refuse) {
    assert_eq!(
        validate(change, facts).err(),
        Some(code),
        "{:?}",
        change.operation()
    );
}

#[test]
fn write_gates_refuse_before_a_matching_rule_can_authorize() {
    type Gate = (&'static str, Refuse, fn(&mut TargetFacts));
    let gates: &[Gate] = &[
        ("opt-in off", Refuse::Grant, |f| {
            f.grant.as_mut().unwrap().write_opt_in = No
        }),
        ("read-only grant", Refuse::Grant, |f| {
            f.grant.as_mut().unwrap().access = Access::ReadOnly
        }),
        ("read-only place", Refuse::Place, |f| {
            resolved_mut(f, "L").access = Access::ReadOnly
        }),
        ("unpicked place", Refuse::Place, |f| {
            f.grant
                .as_mut()
                .unwrap()
                .picked_places
                .as_mut()
                .unwrap()
                .clear()
        }),
        ("ambiguous place", Refuse::Place, |f| {
            place_fact_mut(f, "L").resolution = PlaceResolution::Ambiguous
        }),
        ("unavailable store", Refuse::Place, |f| {
            f.store = TargetStore::Unavailable
        }),
        ("unknown place", Refuse::Place, |f| {
            place_fact_mut(f, "L").resolution = PlaceResolution::Unknown
        }),
        ("wrong place kind", Refuse::Place, |f| {
            resolved_mut(f, "L").kind = ResolvedPlaceKind::Folder
        }),
        ("unknown place access", Refuse::Place, |f| {
            resolved_mut(f, "L").access = Access::Unknown
        }),
        ("missing place source", Refuse::Place, |f| {
            resolved_mut(f, "L").source.clear()
        }),
        ("missing caller identity", Refuse::Grant, |f| {
            f.caller.fonso.clear()
        }),
        ("unknown picks", Refuse::Grant, |f| {
            f.grant.as_mut().unwrap().picked_places = None
        }),
    ];
    for (name, code, set_gate) in gates {
        let mut facts = existing(Ability::Reminders);
        let rows = [row(&COMPLETE.decode(), &facts, &["L"])];
        let _pending = standing(decide(
            COMPLETE.decode(),
            &facts,
            RuleLookup::Readable(&rows),
            attempt(),
        ));
        set_gate(&mut facts);
        let decision = decide(
            COMPLETE.decode(),
            &facts,
            RuleLookup::Readable(&rows),
            attempt(),
        );
        assert!(
            matches!(decision, Decision::Refuse(actual) if actual == *code),
            "{name}: expected {code:?}, got {decision:?}"
        );
    }
}

#[test]
fn unknown_place_access_is_allowed_only_for_contacts() {
    for (request, ability) in [
        (COMPLETE, Ability::Reminders),
        (EVENT_TITLE, Ability::Calendar),
        (NOTE_TITLE, Ability::Notes),
    ] {
        let change = request.decode();
        let mut facts = existing(ability);
        valid(&change, &facts);
        resolved_mut(&mut facts, change.place()).access = Access::Unknown;
        refuses(&change, &facts, Refuse::Place);
    }

    for request_place in [GROUP, ACCOUNT] {
        let input = format!(
            r#"{{"group":"{request_place}","id":"I","revision":"R","fields":{{"given_name":"A"}}}}"#
        );
        let change = decode(CONTACTS, "contacts.edit", input.as_bytes()).unwrap();
        let mut facts = facts_for(&change);
        for id in standing_places(&change) {
            resolved_mut(&mut facts, id).access = Access::Unknown;
        }
        valid(&change, &facts);

        if request_place == GROUP {
            resolved_mut(&mut facts, ACCOUNT).access = Access::ReadOnly;
            refuses(&change, &facts, Refuse::Membership);
        }
        resolved_mut(&mut facts, request_place).access = Access::ReadOnly;
        refuses(&change, &facts, Refuse::Place);
    }
}

#[test]
fn removing_authority_refuses_both_finalizers_even_for_a_create_without_a_read() {
    for (request, ability, create) in [
        (COMPLETE, Ability::Reminders, false),
        (EVENT_CREATE, Ability::Calendar, true),
    ] {
        let setup = || {
            if create {
                creating(ability, "L")
            } else {
                existing(ability)
            }
        };
        let candidate = request.decode();
        let initial = setup();
        let rows = [row(&candidate, &initial, &["L"])];
        for valid_grant in [true, false] {
            let mut fresh = setup();
            if !valid_grant {
                fresh.grant = None;
            }
            let prompt = prompted(
                decide(
                    request.decode(),
                    &initial,
                    RuleLookup::Readable(&[]),
                    attempt(),
                ),
                true,
            );
            let standing = standing(decide(
                request.decode(),
                &initial,
                RuleLookup::Readable(&rows),
                attempt(),
            ));
            let prompted_outcome = prompt.finalize_answer(
                &candidate,
                &fresh,
                RuleLookup::Readable(&[]),
                &context(),
                10,
                &answer(Choice::Once),
            );
            let standing_outcome = standing.finalize_standing(
                &candidate,
                &fresh,
                RuleLookup::Readable(&rows),
                &context(),
                10,
            );
            if valid_grant {
                assert_once(prompted_outcome);
                assert!(
                    matches!(standing_outcome, Outcome::Commit { provenance: Provenance::StandingRule { rule_version } } if rule_version == VERSION),
                    "{standing_outcome:?}"
                );
            } else {
                assert_outcome_refuse(prompted_outcome, Refuse::Grant);
                assert_outcome_refuse(standing_outcome, Refuse::Grant);
            }
        }
    }
}

#[test]
fn every_existing_operation_requires_a_scoped_current_and_complete_read() {
    type ChangeFact = (Refuse, fn(&mut TargetFacts));
    let failures: &[ChangeFact] = &[
        (Refuse::StaleRead, |f| {
            read_mut(f).item = "other-item".into()
        }),
        (Refuse::StaleRead, |f| {
            read_mut(f).revision = "other-revision".into()
        }),
        (Refuse::StaleRead, |f| {
            read_mut(f).place = "other-place".into()
        }),
        (Refuse::StaleRead, |f| {
            read_mut(f).caller.fonso = "other-fonso".into()
        }),
        (Refuse::StaleRead, |f| {
            read_mut(f).caller.computer = "other-computer".into()
        }),
        (Refuse::StaleRead, |f| {
            read_mut(f).generation = GrantGeneration(6)
        }),
        (Refuse::StaleRead, |f| {
            fresh_mut(f).revision = "new-revision".into()
        }),
        (Refuse::IncompleteTarget, |f| read_mut(f).untruncated = No),
        (Refuse::IncompleteTarget, |f| {
            read_mut(f).untruncated = Unknown
        }),
        (Refuse::IncompleteTarget, |f| fresh_mut(f).complete = No),
        (Refuse::IncompleteTarget, |f| {
            fresh_mut(f).complete = Unknown
        }),
    ];
    for (request, ability) in all_existing() {
        let change = request.decode();
        for (code, set_fact) in failures {
            let mut facts = existing(ability);
            valid(&change, &facts);
            set_fact(&mut facts);
            refuses(&change, &facts, *code);
        }
    }
}

fn event_mut(facts: &mut TargetFacts) -> &mut EventFacts {
    match &mut fresh_mut(facts).details {
        TargetDetails::Events(event) => event,
        _ => panic!("expected event facts"),
    }
}

#[test]
fn existing_events_require_known_nonrecurrence_organizer_and_known_invitees() {
    for request in [EVENT_TITLE, EVENT_DELETE] {
        let change = request.decode();
        for recurrence in [Yes, Unknown] {
            let mut facts = existing(Ability::Calendar);
            valid(&change, &facts);
            event_mut(&mut facts).recurring = recurrence;
            refuses(&change, &facts, Refuse::Recurring);
        }
        for role in [EventRole::Invitee, EventRole::None, EventRole::Unknown] {
            let mut facts = existing(Ability::Calendar);
            valid(&change, &facts);
            event_mut(&mut facts).role = role;
            refuses(&change, &facts, Refuse::Role);
        }
        let mut facts = existing(Ability::Calendar);
        assert!(valid(&change, &facts).target_allows_standing());
        event_mut(&mut facts).invitees = Yes;
        assert!(!valid(&change, &facts).target_allows_standing());
        event_mut(&mut facts).invitees = Unknown;
        refuses(&change, &facts, Refuse::IncompleteTarget);
    }
}

#[test]
fn native_span_kind_not_normalized_preimage_controls_span_edits() {
    use crate::{items::Event, time::SourceTimeZone};

    let mut preimage = Event {
        id: "I".into(),
        calendar: "L".into(),
        all_day: Some(true),
        start_date: Some("2024-02-28".into()),
        end_date: Some("2024-02-29".into()),
        ..Event::default()
    };
    SourceTimeZone::from_iana_name(Some("UTC"))
        .unwrap()
        .normalize_event(&mut preimage)
        .unwrap();
    assert!(preimage
        .start_ms
        .zip(preimage.end_ms)
        .is_some_and(|(start, end)| start < end));
    assert_eq!(preimage.start_date.as_deref(), Some("2024-02-28"));
    assert_eq!(preimage.end_date.as_deref(), Some("2024-02-29"));
    let timed = decode(
        CALENDAR,
        "events.edit",
        br#"{"calendar":"L","id":"I","revision":"R","fields":{"start_ms":0,"end_ms":1}}"#,
    )
    .unwrap();
    let date = decode(CALENDAR, "events.edit", br#"{"calendar":"L","id":"I","revision":"R","fields":{"start_date":"2024-02-29","end_date":"2024-03-01"}}"#).unwrap();
    let title = EVENT_TITLE.decode();
    let delete = EVENT_DELETE.decode();
    // Both representations in the read belong to the same selection. Only
    // the separately supplied native span kind determines which patch fits.
    for kind in [SpanKind::Timed, SpanKind::Date, SpanKind::Unknown] {
        let mut facts = existing_at(Ability::Calendar, &preimage.calendar, &preimage.id, "R");
        event_mut(&mut facts).span_kind = kind;
        valid(&title, &facts);
        valid(&delete, &facts);
        for (change, expected_kind) in [(&timed, SpanKind::Timed), (&date, SpanKind::Date)] {
            if kind == expected_kind {
                valid(change, &facts);
            } else {
                refuses(change, &facts, Refuse::SpanKind);
            }
        }
    }
}

fn reminder_mut(facts: &mut TargetFacts) -> &mut ReminderFacts {
    match &mut fresh_mut(facts).details {
        TargetDetails::Reminders(reminder) => reminder,
        _ => panic!("expected reminder facts"),
    }
}

#[test]
fn every_existing_reminder_operation_refuses_recurring_or_unknown() {
    for (request, ability) in all_existing().filter(|(_, ability)| *ability == Ability::Reminders) {
        let change = request.decode();
        for recurrence in [Yes, Unknown] {
            let mut facts = existing(ability);
            valid(&change, &facts);
            reminder_mut(&mut facts).recurring = recurrence;
            refuses(&change, &facts, Refuse::Recurring);
        }
    }
}

#[test]
fn date_and_floating_reminders_allow_only_patches_that_leave_due_untouched() {
    for value in ["1", "null"] {
        let input =
            format!(r#"{{"list":"L","id":"I","revision":"R","fields":{{"due_ms":{value}}}}}"#);
        let due_edit = decode(REMINDERS, "reminders.edit", input.as_bytes()).unwrap();
        let title_edit = decode(
            REMINDERS,
            "reminders.edit",
            br#"{"list":"L","id":"I","revision":"R","fields":{"title":"A"}}"#,
        )
        .unwrap();
        for due in [
            DueKind::None,
            DueKind::Instant,
            DueKind::Date,
            DueKind::Floating,
        ] {
            let mut facts = existing(Ability::Reminders);
            reminder_mut(&mut facts).due = due;
            valid(&title_edit, &facts);
            if matches!(due, DueKind::Date | DueKind::Floating) {
                refuses(&due_edit, &facts, Refuse::DueKind);
            } else {
                valid(&due_edit, &facts);
            }
        }
    }
}

fn note_mut(facts: &mut TargetFacts) -> &mut NoteFacts {
    match &mut fresh_mut(facts).details {
        TargetDetails::Notes(note) => note,
        _ => panic!("expected note facts"),
    }
}

#[test]
fn unlocked_is_required_even_for_note_delete() {
    for request in [NOTE_APPEND, NOTE_BODY, NOTE_TITLE, NOTE_DELETE] {
        let change = request.decode();
        for locked in [Yes, Unknown] {
            let mut facts = existing(Ability::Notes);
            valid(&change, &facts);
            note_mut(&mut facts).locked = locked;
            refuses(&change, &facts, Refuse::Locked);
        }
    }
}

#[test]
fn each_note_preservation_flag_authorizes_only_its_own_operation() {
    let requests = [NOTE_APPEND, NOTE_BODY, NOTE_TITLE];
    for (required, request) in requests.into_iter().enumerate() {
        let change = request.decode();
        for missing in [No, Unknown] {
            let mut facts = existing(Ability::Notes);
            valid(&change, &facts);
            let note = note_mut(&mut facts);
            *[
                &mut note.append_preserves_other_content,
                &mut note.body_plain_representable,
                &mut note.title_preserves_other_content,
            ][required] = missing;
            refuses(&change, &facts, Refuse::Preservation);
        }
    }
    let both = decode(
        NOTES,
        "notes.edit",
        br#"{"folder":"L","id":"I","revision":"R","fields":{"title":"A","body":""}}"#,
    )
    .unwrap();
    let mut facts = existing(Ability::Notes);
    valid(&both, &facts);
    for yes in 0..3 {
        let note = note_mut(&mut facts);
        note.append_preserves_other_content = if yes == 0 { Yes } else { Unknown };
        note.body_plain_representable = if yes == 1 { Yes } else { Unknown };
        note.title_preserves_other_content = if yes == 2 { Yes } else { Unknown };
        for (required, request) in requests.into_iter().enumerate() {
            let change = request.decode();
            if yes == required {
                valid(&change, &facts);
            } else {
                refuses(&change, &facts, Refuse::Preservation);
            }
        }
        refuses(&both, &facts, Refuse::Preservation);
        valid(&NOTE_DELETE.decode(), &facts);
    }
    let note = note_mut(&mut facts);
    note.body_plain_representable = Unknown;
    note.title_preserves_other_content = Unknown;
    valid(&NOTE_DELETE.decode(), &facts);
}

#[test]
fn contact_links_and_remaining_name_must_be_known_and_safe() {
    let change = CONTACT_EDIT.decode();
    for linked in [LinkedContacts::SomeOutside, LinkedContacts::Unknown] {
        let mut facts = existing(Ability::Contacts);
        valid(&change, &facts);
        contact_mut(&mut facts).linked = linked;
        refuses(&change, &facts, Refuse::LinkedContact);
    }
    let mut facts = existing(Ability::Contacts);
    let clear = decode(
        CONTACTS,
        "contacts.edit",
        br#"{"group":"L","id":"I","revision":"R","fields":{"given_name":null}}"#,
    )
    .unwrap();
    contact_mut(&mut facts).names.as_mut().unwrap().organization = Some("Retained name".into());
    valid(&clear, &facts);
    contact_mut(&mut facts).names.as_mut().unwrap().organization = None;
    refuses(&clear, &facts, Refuse::Preservation);
    valid(&change, &facts);
    contact_mut(&mut facts).names = None;
    refuses(&change, &facts, Refuse::IncompleteTarget);
}

#[test]
fn account_versus_group_membership_matrix() {
    type MembershipCase = (
        &'static str,
        Option<&'static [&'static str]>,
        bool,
        Result<bool, Refuse>,
        Result<bool, Refuse>,
    );
    let cases: &[MembershipCase] = &[
        ("none", Some(&[]), false, Ok(true), Err(Refuse::Membership)),
        ("single", Some(&[GROUP]), false, Ok(false), Ok(true)),
        (
            "fully covered multi-group",
            Some(&[GROUP, SECOND_GROUP]),
            true,
            Ok(false),
            Ok(false),
        ),
        (
            "uncovered",
            Some(&[GROUP, SECOND_GROUP]),
            false,
            Err(Refuse::Membership),
            Err(Refuse::Membership),
        ),
        (
            "unknown",
            None,
            false,
            Err(Refuse::Membership),
            Err(Refuse::Membership),
        ),
    ];
    for &(name, groups, picks_second, expected_account, expected_group) in cases {
        for (request_place, expected) in [(ACCOUNT, expected_account), (GROUP, expected_group)] {
            let input = format!(
                r#"{{"group":"{request_place}","id":"I","revision":"R","fields":{{"given_name":"A"}}}}"#
            );
            let change = decode(CONTACTS, "contacts.edit", input.as_bytes()).unwrap();
            let mut facts = existing_at(Ability::Contacts, request_place, "I", "R");
            valid(&change, &facts);
            let picks = facts
                .grant
                .as_mut()
                .unwrap()
                .picked_places
                .as_mut()
                .unwrap();
            picks.insert(GROUP.into());
            if picks_second {
                picks.insert(SECOND_GROUP.into());
            }
            contact_mut(&mut facts).location = groups.map(location);
            let actual = validate(&change, &facts).map(|target| target.target_allows_standing());
            assert_eq!(actual, expected, "{name}: {request_place}");
            if actual.is_ok() {
                let mut expected_ids = [ACCOUNT]
                    .into_iter()
                    .chain(groups.unwrap().iter().copied())
                    .collect::<Vec<_>>();
                expected_ids.sort_unstable();
                let target = valid(&change, &facts);
                assert_eq!(
                    target
                        .sharing()
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    expected_ids
                );
            }
        }
    }
}

#[test]
fn every_affected_contact_place_binds_unknown_sharing() {
    let change = CONTACT_EDIT.decode();
    for affected in [ACCOUNT, GROUP, SECOND_GROUP] {
        let mut facts = existing(Ability::Contacts);
        facts
            .grant
            .as_mut()
            .unwrap()
            .picked_places
            .as_mut()
            .unwrap()
            .insert(SECOND_GROUP.into());
        contact_mut(&mut facts).location = Some(location(&[GROUP, SECOND_GROUP]));
        valid(&change, &facts);
        resolved_mut(&mut facts, affected).sharing = Sharing::Unknown;
        assert!(matches!(
            valid(&change, &facts).sharing().get(affected),
            Some(Sharing::Unknown)
        ));
    }
    let mut facts = existing(Ability::Contacts);
    facts
        .grant
        .as_mut()
        .unwrap()
        .picked_places
        .as_mut()
        .unwrap()
        .insert(SECOND_GROUP.into());
    contact_mut(&mut facts).location = Some(location(&[GROUP, SECOND_GROUP]));
    resolved_mut(&mut facts, SECOND_GROUP).access = Access::Unknown;
    valid(&change, &facts);
    resolved_mut(&mut facts, SECOND_GROUP).access = Access::ReadOnly;
    refuses(&change, &facts, Refuse::Membership);
}

#[test]
fn event_create_requires_the_personal_nonrecurring_projection() {
    let change = EVENT_CREATE.decode();
    let good = EventProjection {
        recurring: No,
        role: EventRole::Organizer,
        invitees: No,
    };
    for projection in [
        None,
        Some(EventProjection {
            recurring: Yes,
            ..good.clone()
        }),
        Some(EventProjection {
            recurring: Unknown,
            ..good.clone()
        }),
        Some(EventProjection {
            role: EventRole::Invitee,
            ..good.clone()
        }),
        Some(EventProjection {
            role: EventRole::Unknown,
            ..good.clone()
        }),
        Some(EventProjection {
            invitees: Yes,
            ..good.clone()
        }),
        Some(EventProjection {
            invitees: Unknown,
            ..good.clone()
        }),
    ] {
        let mut facts = creating(Ability::Calendar, "L");
        valid(&change, &facts);
        facts.subject = Subject::Create(Destination::Events(projection));
        refuses(&change, &facts, Refuse::Projection);
    }
}

#[test]
fn contact_create_binds_exactly_the_destination_memberships_and_owner_sharing() {
    for (id, good_memberships, wrong_memberships) in [
        (ACCOUNT, &[][..], &[GROUP][..]),
        (GROUP, &[GROUP][..], &[][..]),
    ] {
        let input = format!(r#"{{"group":"{id}","fields":{{"given_name":"A"}}}}"#);
        let change = decode(CONTACTS, "contacts.create", input.as_bytes()).unwrap();
        let mut facts = creating(Ability::Contacts, id);
        let target = valid(&change, &facts);
        let expected = [ACCOUNT]
            .into_iter()
            .chain(good_memberships.iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(
            target
                .sharing()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            expected
        );
        resolved_mut(&mut facts, ACCOUNT).sharing = Sharing::Unknown;
        assert!(matches!(
            valid(&change, &facts).sharing().get(ACCOUNT),
            Some(Sharing::Unknown)
        ));

        for (owner, projected) in [
            (Some(ACCOUNT.into()), None),
            (None, Some(location(good_memberships))),
            (
                Some("wrong-account".into()),
                Some(location(good_memberships)),
            ),
            (Some(ACCOUNT.into()), Some(location(wrong_memberships))),
            (Some(ACCOUNT.into()), Some(location(&[GROUP, SECOND_GROUP]))),
        ] {
            let mut facts = creating(Ability::Contacts, id);
            valid(&change, &facts);
            facts.subject = Subject::Create(Destination::Contacts {
                owning_account: owner,
                projected,
            });
            refuses(&change, &facts, Refuse::Projection);
        }
    }
}
