use std::{cell::RefCell, rc::Rc};

use cerebellum_ability::{changes::decode, time::SourceTimeZone, validate_scope};
use cerebellum_macos::ability_store::{
    AlertReading, ContactDetails, ContactNameDetails, ContactReading, DueDateComponents,
    EventDetails, EventReading, EventWrite, LabeledValue, ParticipantReading, ReminderDetails,
    ReminderReading, ReminderWrite, StructuredLocationReading,
};
use serde_json::{json, Value};

use super::{super::readback::NativeItem, *};
use crate::{occurrence_id, revisions};

const ZONE: &str = "Europe/Paris";

type Resolve = Box<dyn Fn() -> InspectResult<Resolved<()>>>;
type Save = Box<dyn Fn(Write) -> Result<String, SaveError>>;
type Read = Box<dyn Fn(&str) -> Lookup>;

/// A synthetic framework. It records every call, so a test can tell which
/// opened store did what and that nothing was saved twice.
struct Fake {
    calls: RefCell<Vec<String>>,
    resolve: Resolve,
    save: Save,
    lookup: Read,
}

struct FakeStore(Rc<Fake>, usize);

impl FakeStore {
    fn record(&self, call: &str) {
        self.0.calls.borrow_mut().push(format!("{call} {}", self.1));
    }
}

impl ChangeStore for FakeStore {
    type Target<'store> = ();

    fn resolve(&self, _: &Change, _: &BoundScope) -> InspectResult<Resolved<()>> {
        self.record("resolve");
        (self.0.resolve)()
    }

    fn save(&self, (): (), write: Write) -> Result<String, SaveError> {
        self.record("save");
        (self.0.save)(write)
    }

    fn lookup(&self, _: &Change, id: &str) -> Lookup {
        self.record("lookup");
        (self.0.lookup)(id)
    }
}

fn change(store: &str, action: &str, input: &Value) -> Change {
    decode(
        &format!("@cortexkit/ability-{store}"),
        action,
        &serde_json::to_vec(input).unwrap(),
    )
    .unwrap()
}

/// Apply with what the host would send for `approved`, and return the reply
/// with the calls the framework saw.
fn run_at(
    change: &Change,
    approved: Inspection,
    fake: Fake,
    in_time: bool,
) -> (Value, Vec<String>) {
    let (token, key) = match change.ability() {
        cerebellum_ability::changes::Ability::Calendar => (Token::Calendar, "calendar"),
        cerebellum_ability::changes::Ability::Reminders => (Token::Reminders, "list"),
        _ => (Token::Contacts, "group"),
    };
    let scope = validate_scope(token, &json!({ (key): [change.place()] })).unwrap();
    let args = ApplyArgs {
        input: Value::Null,
        expected: expected_result(change, &approved).unwrap(),
        approved,
    };
    let fake = Rc::new(fake);
    let opened = RefCell::new(0);
    let reply = apply_change(
        change,
        &scope,
        &args,
        Some(ZONE),
        || in_time,
        || {
            *opened.borrow_mut() += 1;
            let store = FakeStore(fake.clone(), *opened.borrow());
            store.record("open");
            store
        },
    );
    let calls = fake.calls.take();
    (serde_json::to_value(reply).unwrap(), calls)
}

fn run(change: &Change, approved: Inspection, fake: Fake) -> (Value, Vec<String>) {
    run_at(change, approved, fake, true)
}

const SAVED: [&str; 5] = ["open 1", "resolve 1", "save 1", "open 2", "lookup 2"];
const NOT_SAVED: [&str; 2] = ["open 1", "resolve 1"];

fn place(kind: ResolvedPlaceKind) -> Place {
    Place {
        id: "P".into(),
        name: "Place".into(),
        account: Some("Account".into()),
        source: Some("source".into()),
        kind,
        access: Access::Write,
        sharing: Sharing::Unknown,
    }
}

fn inspected(place: &Place, subject: InspectedSubject) -> Inspection {
    Inspection {
        store: TargetStore::Readable(vec![place.fact()]),
        subject,
        place: place.display(&[]),
        other_groups: Vec::new(),
    }
}

fn alarm_at(seconds: f64) -> AlertReading {
    AlertReading {
        absolute_unix_seconds: Some(seconds),
        relative_seconds: 0.0,
        location: None,
        proximity: 0,
        kind: 0,
        email_address: None,
        sound_name: Some("Glass".into()),
    }
}

fn reminder() -> ReminderDetails {
    ReminderDetails {
        reading: ReminderReading {
            identifier: "r".into(),
            calendar_identifier: Some("P".into()),
            title: "Task".into(),
            notes: Some("Keep".into()),
            due: Some(DueDateComponents {
                year: Some(2027),
                month: Some(3),
                day: Some(4),
                hour: Some(9),
                minute: Some(0),
                second: Some(0),
                nanosecond: None,
                time_zone: Some("UTC".into()),
            }),
            completed: false,
            completed_unix_seconds: None,
        },
        recurring: false,
        modified_unix_seconds: Some(1.0),
        alerts: vec![alarm_at(1_804_150_800.0), alarm_at(5.0)],
    }
}

fn resolved_reminder(details: ReminderDetails, place: &Place) -> InspectResult<Resolved<()>> {
    Ok(Resolved {
        inspection: inspected(place, event_kit::reminder_subject(place, "r", &details)?),
        before: Some(NativeItem::Reminder(Box::new(details))),
        target: (),
    })
}

fn list() -> Place {
    place(ResolvedPlaceKind::List)
}

fn approved_reminder() -> Inspection {
    resolved_reminder(reminder(), &list()).unwrap().inspection
}

fn write_reminder(details: &mut ReminderDetails, write: ReminderWrite) {
    let reading = &mut details.reading;
    if let Some(title) = write.title {
        reading.title = title;
    }
    if let Some(notes) = write.notes {
        reading.notes = notes;
    }
    if let Some(due) = write.due {
        reading.due = due;
    }
    if let Some(completed) = write.completed {
        reading.completed = completed;
        reading.completed_unix_seconds = completed.then_some(77.0);
    }
    let mut removed = Vec::new();
    for (index, at) in write.alerts {
        match at {
            Some(at) => details.alerts[index].absolute_unix_seconds = Some(at),
            None => removed.push(index),
        }
    }
    let mut index = 0;
    details.alerts.retain(|_| {
        index += 1;
        !removed.contains(&(index - 1))
    });
    details.modified_unix_seconds = Some(2.0);
}

/// Reads the fixture, saves by changing it, and reads the changed one back.
fn working_reminders(before: fn() -> ReminderDetails) -> Fake {
    let saved = Rc::new(RefCell::new(None));
    let stored = saved.clone();
    Fake {
        calls: RefCell::default(),
        resolve: Box::new(move || resolved_reminder(before(), &list())),
        save: Box::new(move |write| {
            let Write::Reminder(write) = write else {
                panic!("a reminder write")
            };
            let mut details = before();
            write_reminder(&mut details, write);
            *stored.borrow_mut() = Some(details);
            Ok("r".into())
        }),
        lookup: Box::new(move |id| {
            assert_eq!(id, "r");
            Lookup::Found(NativeItem::Reminder(Box::new(
                saved.borrow_mut().take().expect("saved once"),
            )))
        }),
    }
}

fn reminder_input(fields: Option<Value>) -> Value {
    let mut input = json!({
        "list": "P", "id": "r", "revision": revisions::reminder_digest(&reminder()).unwrap()
    });
    if let Some(fields) = fields {
        input["fields"] = fields;
    }
    input
}

#[test]
fn completing_saves_once_and_reads_back_from_a_new_store() {
    let change = change("reminders", "reminders.complete", &reminder_input(None));
    let (reply, calls) = run(&change, approved_reminder(), working_reminders(reminder));
    let mut after = reminder();
    after.reading.completed = true;
    after.reading.completed_unix_seconds = Some(77.0);
    after.modified_unix_seconds = Some(2.0);
    assert_eq!(
        reply,
        json!({"status":"done", "id":"r", "revision": revisions::reminder_digest(&after).unwrap()})
    );
    assert_eq!(calls, SAVED);
}

#[test]
fn a_due_edit_is_written_in_this_computers_zone_and_moves_only_its_own_alert() {
    for (due_ms, alerts) in [
        // 2027-07-01T10:00:00Z is 12:00 in Paris.
        (
            json!(1_814_436_000_123_i64),
            vec![(0, Some(1_814_436_000.0))],
        ),
        (Value::Null, vec![(0, None)]),
    ] {
        let clears = due_ms.is_null();
        let change = change(
            "reminders",
            "reminders.edit",
            &reminder_input(Some(json!({"due_ms": due_ms, "title": "New"}))),
        );
        let mut fake = working_reminders(reminder);
        let save = fake.save;
        fake.save = Box::new(move |write| {
            let Write::Reminder(plan) = &write else {
                panic!("a reminder write")
            };
            assert_eq!(plan.alerts, alerts);
            assert!(plan.notes.is_none() && plan.completed.is_none());
            let due = plan.due.as_ref().expect("the due time changes");
            assert_eq!(due.is_none(), clears);
            if let Some(due) = due {
                assert_eq!((due.hour, due.minute), (Some(12), Some(0)));
                assert_eq!(due.time_zone.as_deref(), Some(ZONE));
            }
            save(write)
        });
        let (reply, calls) = run(&change, approved_reminder(), fake);
        assert_eq!(reply["status"], "done");
        assert_eq!(calls, SAVED);
    }
}

#[test]
fn the_repeated_hour_that_would_read_back_earlier_is_refused_before_a_save() {
    // Paris repeats 02:00 to 03:00 on 31 October 2027. Both instants are 02:30.
    for (due_ms, saves) in [(1_824_942_600_000_i64, true), (1_824_946_200_000, false)] {
        let change = change(
            "reminders",
            "reminders.edit",
            &reminder_input(Some(json!({"due_ms": due_ms}))),
        );
        let (reply, calls) = run(&change, approved_reminder(), working_reminders(reminder));
        if saves {
            assert_eq!(reply["status"], "done");
        } else {
            assert_eq!(reply, json!({"status":"refused", "code":"not_saved"}));
            assert_eq!(calls, NOT_SAVED);
        }
    }
}

#[test]
fn any_changed_or_missing_fact_is_item_changed_and_saves_nothing() {
    let differences: Vec<Resolve> = vec![
        Box::new(|| {
            let mut details = reminder();
            details.reading.title = "Edited elsewhere".into();
            resolved_reminder(details, &list())
        }),
        Box::new(|| {
            let mut details = reminder();
            details.recurring = true;
            resolved_reminder(details, &list())
        }),
        Box::new(|| {
            let mut list = list();
            list.access = Access::ReadOnly;
            resolved_reminder(reminder(), &list)
        }),
        Box::new(|| {
            let mut list = list();
            list.source = None;
            resolved_reminder(reminder(), &list)
        }),
        Box::new(|| {
            let mut list = list();
            list.sharing = Sharing::VerifiedShared(VerifiedSharing {
                identity: "share".into(),
                revision: "1".into(),
            });
            resolved_reminder(reminder(), &list)
        }),
        Box::new(|| Err(ChangeRefusal::ItemNotFound)),
        Box::new(|| Err(ChangeRefusal::ItemUnverifiable)),
    ];
    for resolve in differences {
        let fake = Fake {
            resolve,
            ..working_reminders(reminder)
        };
        let change = change("reminders", "reminders.complete", &reminder_input(None));
        let (reply, calls) = run(&change, approved_reminder(), fake);
        assert_eq!(reply, json!({"status":"refused", "code":"item_changed"}));
        assert_eq!(calls, NOT_SAVED);
    }
}

#[test]
fn facts_that_forbid_a_change_are_refused_even_when_they_were_approved() {
    fn recurring() -> ReminderDetails {
        ReminderDetails {
            recurring: true,
            ..reminder()
        }
    }
    let input = json!({
        "list": "P", "id": "r", "revision": revisions::reminder_digest(&recurring()).unwrap()
    });
    let change_recurring = change("reminders", "reminders.complete", &input);
    let approved = resolved_reminder(recurring(), &list()).unwrap().inspection;
    let (reply, calls) = run(&change_recurring, approved, working_reminders(recurring));
    assert_eq!(reply, json!({"status":"refused", "code":"item_recurring"}));
    assert_eq!(calls, NOT_SAVED);

    fn read_only() -> InspectResult<Resolved<()>> {
        let mut list = list();
        list.access = Access::ReadOnly;
        resolved_reminder(reminder(), &list)
    }
    let change = change("reminders", "reminders.complete", &reminder_input(None));
    let (reply, calls) = run(
        &change,
        read_only().unwrap().inspection,
        Fake {
            resolve: Box::new(read_only),
            ..working_reminders(reminder)
        },
    );
    assert_eq!(
        reply,
        json!({"status":"refused", "code":"place_unavailable"})
    );
    assert_eq!(calls, NOT_SAVED);
}

#[test]
fn only_a_listed_error_means_that_nothing_was_saved() {
    let error = |domain: &str, code| {
        SaveError::Reported(FrameworkError {
            domain: domain.into(),
            code,
        })
    };
    let refused = json!({"status":"refused", "code":"not_saved"});
    let unknown = json!({"status":"unknown"});
    for (error, expected) in [
        (error("EKErrorDomain", 6), &refused),
        (error("EKErrorDomain", 0), &refused),
        (error("CNErrorDomain", 206), &refused),
        (error("CNErrorDomain", 300), &refused),
        (SaveError::NotStarted, &refused),
        (error("EKErrorDomain", 5), &unknown),
        (error("EKErrorDomain", 9999), &unknown),
        (error("CNErrorDomain", 6), &unknown),
        (error("CNErrorDomain", 1), &unknown),
        (error("CNErrorDomain", 204), &unknown),
        (error("NSCocoaErrorDomain", 6), &unknown),
    ] {
        let error = RefCell::new(Some(error));
        let fake = Fake {
            save: Box::new(move |_| Err(error.borrow_mut().take().expect("one save"))),
            ..working_reminders(reminder)
        };
        let change = change("reminders", "reminders.complete", &reminder_input(None));
        let (reply, calls) = run(&change, approved_reminder(), fake);
        assert_eq!(&reply, expected);
        assert_eq!(calls, ["open 1", "resolve 1", "save 1"]);
    }
}

#[test]
fn a_failed_or_different_readback_is_unknown_and_nothing_is_saved_again() {
    let readings: Vec<Read> = vec![
        Box::new(|_| Lookup::Unreadable),
        Box::new(|_| Lookup::NotFound),
        Box::new(|_| Lookup::Found(NativeItem::Reminder(Box::new(reminder())))),
    ];
    for lookup in readings {
        let fake = Fake {
            lookup,
            ..working_reminders(reminder)
        };
        let change = change("reminders", "reminders.complete", &reminder_input(None));
        let (reply, calls) = run(&change, approved_reminder(), fake);
        assert_eq!(reply, json!({"status":"unknown"}));
        assert_eq!(calls, SAVED);
    }
}

#[test]
fn no_save_starts_at_the_deadline() {
    let change = change("reminders", "reminders.complete", &reminder_input(None));
    let (reply, calls) = run_at(
        &change,
        approved_reminder(),
        working_reminders(reminder),
        false,
    );
    assert_eq!(
        reply,
        json!({"status":"refused", "code":"helper_unavailable"})
    );
    assert_eq!(calls, NOT_SAVED);
}

#[test]
fn a_result_that_does_not_follow_from_the_approved_facts_is_refused() {
    let input = reminder_input(None);
    let change = change("reminders", "reminders.complete", &input);
    let scope = validate_scope(Token::Reminders, &json!({"list": ["P"]})).unwrap();
    let store = FakeStore(Rc::new(working_reminders(reminder)), 1);
    let args = ApplyArgs {
        input,
        expected: cerebellum_ability::helper_server::pim_changes::ExpectedResult::Deleted,
        approved: approved_reminder(),
    };
    assert_eq!(
        prepare(&store, &change, &scope, &args, Some(ZONE)).err(),
        Some(ChangeRefusal::InvalidRequest)
    );
}

#[test]
fn a_removal_is_done_only_when_the_item_is_gone() {
    let change = change("reminders", "reminders.delete", &reminder_input(None));
    for (gone, expected) in [
        (true, json!({"status":"done", "id":"r"})),
        (false, json!({"status":"unknown"})),
    ] {
        let fake = Fake {
            save: Box::new(|write| {
                assert!(matches!(write, Write::Delete));
                Ok("r".into())
            }),
            lookup: Box::new(move |_| {
                if gone {
                    Lookup::NotFound
                } else {
                    Lookup::Found(NativeItem::Reminder(Box::new(reminder())))
                }
            }),
            ..working_reminders(reminder)
        };
        let (reply, calls) = run(&change, approved_reminder(), fake);
        assert_eq!(reply, expected);
        assert_eq!(calls, SAVED);
    }
}

fn zone() -> SourceTimeZone {
    SourceTimeZone::from_iana_name(Some(ZONE)).unwrap()
}

fn plain_location(title: &str) -> StructuredLocationReading {
    StructuredLocationReading {
        title: Some(title.into()),
        radius: 0.0,
        coordinates: None,
    }
}

fn event() -> EventDetails {
    EventDetails {
        reading: EventReading {
            event_identifier: Some("series".into()),
            calendar_identifier: Some("P".into()),
            title: "Event".into(),
            start_unix_seconds: 1000.0,
            end_unix_seconds: 2000.0,
            occurrence_unix_seconds: Some(1000.0),
            all_day: false,
            has_recurrence_rules: false,
            detached: false,
            location: Some("Room 1".into()),
            notes: None,
        },
        item_identifier: "item".into(),
        modified_unix_seconds: Some(1.0),
        time_zone: Some("UTC".into()),
        organizer: None,
        invitees: vec![],
        alerts: vec![alarm_at(900.0)],
        structured_location: Some(plain_location("Room 1")),
    }
}

fn event_with_map_place() -> EventDetails {
    EventDetails {
        structured_location: Some(StructuredLocationReading {
            coordinates: Some((41.5, 29.25)),
            ..plain_location("Room 1")
        }),
        ..event()
    }
}

/// What EventKit does with a location: its plain text is also reported as the
/// title of a structured location without coordinates.
fn write_event(details: &mut EventDetails, write: EventWrite) {
    let reading = &mut details.reading;
    if let Some(title) = write.title {
        reading.title = title;
    }
    if let Some(notes) = write.notes {
        reading.notes = notes;
    }
    if let Some(location) = write.location {
        details.structured_location = location.as_deref().map(plain_location);
        reading.location = location;
    }
    if let Some(span) = write.span {
        reading.all_day = span.all_day;
        reading.start_unix_seconds = span.start_unix_seconds;
        reading.end_unix_seconds = span.end_unix_seconds;
        reading.occurrence_unix_seconds = Some(span.start_unix_seconds);
    }
    if let Some(zone) = write.time_zone {
        details.time_zone = Some(zone);
    }
    details.modified_unix_seconds = Some(2.0);
}

fn resolved_event(details: EventDetails) -> InspectResult<Resolved<()>> {
    let calendar = place(ResolvedPlaceKind::Calendar);
    let id = occurrence_id("series", 1_000_000).unwrap();
    Ok(Resolved {
        inspection: inspected(
            &calendar,
            event_kit::event_subject(&calendar, &id, &details, zone())?,
        ),
        before: Some(NativeItem::Event {
            details: Box::new(details),
            zone: zone(),
        }),
        target: (),
    })
}

fn event_fake(resolve: Resolve, before: fn() -> EventDetails) -> Fake {
    let saved = Rc::new(RefCell::new(None));
    let stored = saved.clone();
    Fake {
        calls: RefCell::default(),
        resolve,
        save: Box::new(move |write| {
            let Write::Event(write) = write else {
                panic!("an event write")
            };
            let mut details = before();
            write_event(&mut details, write);
            *stored.borrow_mut() = Some(details);
            Ok("item".into())
        }),
        lookup: Box::new(move |_| {
            Lookup::Found(NativeItem::Event {
                details: Box::new(saved.borrow_mut().take().expect("saved once")),
                zone: zone(),
            })
        }),
    }
}

fn event_edit(before: &EventDetails, fields: Value) -> Change {
    change(
        "calendar",
        "events.edit",
        &json!({
            "calendar": "P", "id": occurrence_id("series", 1_000_000).unwrap(),
            "revision": revisions::event_digest(before).unwrap(), "fields": fields
        }),
    )
}

#[test]
fn a_plain_text_location_can_be_edited_and_reads_back_as_done() {
    for before in [event, event_with_map_place] {
        for location in [json!("Room 2"), Value::Null] {
            let change = event_edit(&before(), json!({"location": location}));
            let approved = resolved_event(before()).unwrap().inspection;
            let (reply, calls) = run(
                &change,
                approved,
                event_fake(Box::new(move || resolved_event(before())), before),
            );
            assert_eq!(reply["status"], "done");
            assert_eq!(calls, SAVED);
        }
    }
}

#[test]
fn a_map_place_moved_under_the_same_title_is_a_changed_event() {
    let change = event_edit(&event_with_map_place(), json!({"title": "New"}));
    let approved = resolved_event(event_with_map_place()).unwrap().inspection;
    let moved = || {
        let mut details = event_with_map_place();
        details.structured_location.as_mut().unwrap().coordinates = Some((41.5, 29.5));
        resolved_event(details)
    };
    let (reply, calls) = run(
        &change,
        approved,
        event_fake(Box::new(moved), event_with_map_place),
    );
    assert_eq!(reply, json!({"status":"refused", "code":"item_changed"}));
    assert_eq!(calls, NOT_SAVED);
}

#[test]
fn an_invitee_added_after_approval_stops_the_change() {
    let change = event_edit(&event(), json!({"title": "New"}));
    let approved = resolved_event(event()).unwrap().inspection;
    let invited = || {
        let mut details = event();
        details.invitees.push(ParticipantReading {
            url: "mailto:person@example.test".into(),
            name: None,
            role: 0,
            status: 0,
            kind: 1,
            current_user: false,
        });
        resolved_event(details)
    };
    let (reply, calls) = run(&change, approved, event_fake(Box::new(invited), event));
    assert_eq!(reply, json!({"status":"refused", "code":"item_changed"}));
    assert_eq!(calls, NOT_SAVED);
}

#[test]
fn new_events_are_written_as_approved() {
    fn blank() -> EventDetails {
        let mut details = event();
        details.reading.location = None;
        details.structured_location = None;
        details.time_zone = None;
        details.alerts.clear();
        details
    }
    let created = || {
        Ok(Resolved {
            inspection: inspected(
                &place(ResolvedPlaceKind::Calendar),
                InspectedSubject::Create {
                    destination: Destination::Events(Some(EventProjection {
                        recurring: KnownBool::No,
                        role: EventRole::Organizer,
                        invitees: KnownBool::No,
                    })),
                },
            ),
            before: None,
            target: (),
        })
    };
    // Paris is one hour ahead of UTC on 4 March 2027.
    for (span, all_day, start, end, time_zone) in [
        (
            json!({"start_date": "2027-03-04", "end_date": "2027-03-06"}),
            true,
            1_804_114_800.0,
            1_804_287_599.0,
            None,
        ),
        (
            json!({"start_ms": 1_804_150_800_123_i64, "end_ms": 1_804_154_400_000_i64}),
            false,
            1_804_150_800.0,
            1_804_154_400.0,
            Some(ZONE.to_owned()),
        ),
    ] {
        let mut fields = span;
        fields["title"] = json!("Created");
        fields["notes"] = json!("a\nb");
        let change = change(
            "calendar",
            "events.create",
            &json!({"calendar": "P", "fields": fields}),
        );
        let mut fake = event_fake(Box::new(created), blank);
        let save = fake.save;
        fake.save = Box::new(move |write| {
            let Write::Event(plan) = &write else {
                panic!("an event write")
            };
            let span = plan.span.as_ref().unwrap();
            assert_eq!(
                (span.all_day, span.start_unix_seconds, span.end_unix_seconds),
                (all_day, start, end)
            );
            assert_eq!(plan.time_zone, time_zone);
            assert_eq!(plan.notes, Some(Some("a\nb".into())));
            save(write)
        });
        let (reply, calls) = run(&change, created().unwrap().inspection, fake);
        assert_eq!(reply["status"], "done");
        assert_eq!(calls, SAVED);
    }
}

fn contact() -> ContactDetails {
    let labeled = |value: &str| LabeledValue {
        label: Some("work".into()),
        value: value.into(),
    };
    ContactDetails {
        reading: ContactReading {
            identifier: "c".into(),
            given_name: "Synthetic".into(),
            family_name: "Person".into(),
            organization_name: String::new(),
            phones: vec![labeled("+1-202-555-0101")],
            emails: vec![labeled("person@example.test")],
        },
        names: ContactNameDetails::default(),
        addresses: vec![],
    }
}

fn resolved_contact(linked: LinkedContacts, extra_group: bool) -> InspectResult<Resolved<()>> {
    let account = "a:home".to_owned();
    let mut group = place(ResolvedPlaceKind::ContactGroup);
    group.source = Some(account.clone());
    group.access = Access::Unknown;
    let mut owner = place(ResolvedPlaceKind::ContactAccount);
    owner.id = account.clone();
    owner.source = Some(account.clone());
    owner.access = Access::Unknown;
    let mut location = ContactLocation {
        owning_account: account.clone(),
        memberships: vec![ContactMembership {
            id: "P".into(),
            kind: ResolvedPlaceKind::ContactGroup,
        }],
    };
    let mut affected = std::collections::BTreeSet::from(["P".to_owned(), account]);
    if extra_group {
        affected.insert("g:other".into());
        location.memberships.push(ContactMembership {
            id: "g:other".into(),
            kind: ResolvedPlaceKind::ContactGroup,
        });
    }
    let subject =
        contacts::contact_subject(&group, "c", &affected, location.clone(), linked, &contact());
    Ok(Resolved {
        inspection: Inspection {
            store: TargetStore::Readable(vec![group.fact(), owner.fact()]),
            subject,
            place: group.display(&[]),
            other_groups: Vec::new(),
        },
        before: Some(NativeItem::Contact {
            details: Box::new(contact()),
            location,
            linked,
        }),
        target: (),
    })
}

#[test]
fn a_contact_edit_writes_only_the_named_field_and_rechecks_links_and_groups() {
    use LinkedContacts::{AllInScope, Unknown};

    let good = || resolved_contact(AllInScope, false);
    let approved = || good().unwrap().inspection;
    let places = std::collections::BTreeSet::from(["P".to_owned(), "a:home".to_owned()]);
    let change = change(
        "contacts",
        "contacts.edit",
        &json!({
            "group": "P", "id": "c", "revision": revisions::contact_digest(&contact(), &places),
            "fields": {"phones": [{"label": null, "value": "+1-202-555-0199"}]}
        }),
    );
    let fake = |resolve: Resolve| Fake {
        calls: RefCell::default(),
        resolve,
        save: Box::new(|write| {
            let Write::Contact(write) = write else {
                panic!("a contact write")
            };
            assert!(write.given_name.is_none() && write.family_name.is_none());
            assert!(write.organization_name.is_none());
            assert!(write.emails.is_none() && write.addresses.is_none());
            let phones = write.phones.expect("the phones change");
            assert_eq!(phones.len(), 1);
            assert_eq!(phones[0].label, None);
            assert_eq!(phones[0].value, "+1-202-555-0199");
            Ok("c".into())
        }),
        lookup: Box::new(|_| {
            let mut details = contact();
            details.reading.phones[0] = LabeledValue {
                label: None,
                value: "+1-202-555-0199".into(),
            };
            let Some(NativeItem::Contact {
                location, linked, ..
            }) = resolved_contact(AllInScope, false).unwrap().before
            else {
                unreachable!()
            };
            Lookup::Found(NativeItem::Contact {
                details: Box::new(details),
                location,
                linked,
            })
        }),
    };
    let (reply, calls) = run(&change, approved(), fake(Box::new(good)));
    assert_eq!(reply["status"], "done");
    assert_eq!(calls, SAVED);

    let changed: [Resolve; 2] = [
        Box::new(|| resolved_contact(Unknown, false)),
        Box::new(|| resolved_contact(AllInScope, true)),
    ];
    for resolve in changed {
        let (reply, calls) = run(&change, approved(), fake(resolve));
        assert_eq!(reply, json!({"status":"refused", "code":"item_changed"}));
        assert_eq!(calls, NOT_SAVED);
    }
}
