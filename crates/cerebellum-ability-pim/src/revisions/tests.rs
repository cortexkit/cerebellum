use std::cell::RefCell;

use cerebellum_ability::page::validate_result;
use cerebellum_macos::ability_store::{ContactNameDetails, PostalAddressReading};

use super::*;

fn zone() -> SourceTimeZone {
    SourceTimeZone::from_iana_name(Some("UTC")).unwrap()
}

fn revision(item: &Value) -> &str {
    let revision = item["revision"].as_str().expect("complete revision");
    assert_eq!(revision.len(), 64);
    assert!(revision.bytes().all(|byte| byte.is_ascii_hexdigit()));
    revision
}

fn sample_alert(offset: f64) -> AlertReading {
    AlertReading {
        absolute_unix_seconds: None,
        relative_seconds: offset,
        location: None,
        proximity: 0,
        kind: 0,
        email_address: None,
        sound_name: None,
    }
}

struct FixtureEvent<'a> {
    key: &'static str,
    start: f64,
    notes: &'a str,
    reads: &'a RefCell<Vec<&'static str>>,
}

impl Occurrence for FixtureEvent<'_> {
    fn reading(&self) -> EventReading {
        EventReading {
            event_identifier: Some(self.key.into()),
            calendar_identifier: Some("calendar".into()),
            title: "Walk".into(),
            start_unix_seconds: self.start,
            end_unix_seconds: self.start + 60.0,
            occurrence_unix_seconds: Some(self.start),
            all_day: false,
            has_recurrence_rules: false,
            detached: false,
            location: None,
            notes: Some(self.notes.into()),
        }
    }

    fn details(&self) -> Option<EventDetails> {
        self.reads.borrow_mut().push(self.key);
        let invitee = |name: &str| ParticipantReading {
            url: format!("mailto:{name}@example.test"),
            name: Some(name.into()),
            role: 1,
            status: 1,
            kind: 1,
            current_user: false,
        };
        Some(EventDetails {
            reading: self.reading(),
            item_identifier: self.key.into(),
            modified_unix_seconds: Some(5.5),
            time_zone: Some("UTC".into()),
            organizer: None,
            invitees: vec![invitee("Alex"), invitee("Pat")],
            alerts: vec![sample_alert(-5.0), sample_alert(-15.0)],
            structured_location: None,
        })
    }
}

#[test]
fn event_list_and_get_fetch_only_returned_details_and_keep_cut_notes_versioned() {
    let scope = validate_scope(Token::Calendar, &json!({"calendar":["calendar"]})).unwrap();
    let list_args = validate_args(
        Token::Calendar,
        "events.list",
        &json!({
            "from_ms":0, "to_ms":300_000, "limit":1,
        }),
    )
    .unwrap();
    let trace = RefCell::new(Vec::new());
    let notes = "n".repeat(128 * 1024);
    let make = |key, start| FixtureEvent {
        key,
        start,
        notes: &notes,
        reads: &trace,
    };
    let list = event_reply(
        "events.list",
        &list_args,
        &scope,
        zone(),
        (0, 400_000),
        |_, _| vec![make("later", 200.0), make("first", 100.0)],
    )
    .unwrap();
    assert_eq!(&*trace.borrow(), &["first"]);
    assert!(list["next_cursor"].is_string());
    let item = &list["items"][0];
    assert_eq!(item["truncated"], json!(["notes"]));
    assert!(item["notes"].as_str().unwrap().len() < notes.len());
    let from_list = revision(item);

    trace.borrow_mut().clear();
    let get_args = validate_args(Token::Calendar, "events.get", &json!({"id":item["id"]})).unwrap();
    let get = event_reply(
        "events.get",
        &get_args,
        &scope,
        zone(),
        (0, 400_000),
        |_, _| vec![make("later", 200.0), make("first", 100.0)],
    )
    .unwrap();
    assert_eq!(&*trace.borrow(), &["first"]);
    assert_eq!(revision(&get["item"]), from_list);
    assert_eq!(
        validate_result(
            Token::Calendar,
            "events.get",
            &get_args,
            &scope,
            get.clone()
        )
        .unwrap(),
        get
    );

    let mut details = make("first", 100.0).details().unwrap();
    details.invitees.reverse();
    details.alerts.reverse();
    assert_eq!(event_digest(&details).unwrap(), from_list);
    details.invitees[0].name = Some("A different invitee".into());
    assert_ne!(event_digest(&details).unwrap(), from_list);
    details = make("first", 100.0).details().unwrap();
    details.alerts[0].relative_seconds -= 1.0;
    assert_ne!(event_digest(&details).unwrap(), from_list);
    details = make("first", 100.0).details().unwrap();
    details.reading.notes.as_mut().unwrap().push('x');
    assert_ne!(event_digest(&details).unwrap(), from_list);
    details = make("first", 100.0).details().unwrap();
    details.modified_unix_seconds = Some(5.5001);
    assert_ne!(event_digest(&details).unwrap(), from_list);
}

fn reminder(id: &str, title: &str) -> ReminderReading {
    ReminderReading {
        identifier: id.into(),
        calendar_identifier: Some("list".into()),
        title: title.into(),
        notes: None,
        due: None,
        completed: false,
        completed_unix_seconds: None,
    }
}

#[test]
fn reminder_list_withholds_a_changed_projection_and_get_returns_fresh_revision() {
    let scope = validate_scope(Token::Reminders, &json!({"list":["list"]})).unwrap();
    let list = validate_args(Token::Reminders, "reminders.list", &json!({"limit":1})).unwrap();
    let seen = RefCell::new(Vec::new());
    let detail = |id: &str| {
        seen.borrow_mut().push(id.to_owned());
        Some(ReminderDetails {
            reading: reminder(id, "changed"),
            modified_unix_seconds: Some(22.0),
            recurring: false,
            alerts: vec![sample_alert(12.0)],
        })
    };
    let value = reminder_reply(
        "reminders.list",
        &list,
        &scope,
        zone(),
        [reminder("b", "b"), reminder("a", "original")],
        detail,
    )
    .unwrap();
    assert_eq!(&*seen.borrow(), &["a"]);
    assert_eq!(value["items"][0]["title"], "original");
    assert!(value["items"][0].get("revision").is_none());

    let get = validate_args(Token::Reminders, "reminders.get", &json!({"id":"a"})).unwrap();
    let value = reminder_reply(
        "reminders.get",
        &get,
        &scope,
        zone(),
        [reminder("a", "changed")],
        detail,
    )
    .unwrap();
    assert_eq!(
        revision(&value["item"]),
        reminder_digest(&detail("a").unwrap()).unwrap()
    );
}

#[derive(Default)]
struct FixtureContacts {
    reads: RefCell<Vec<String>>,
    fail_unpicked_group: bool,
    change_cut_suffix: bool,
}

fn contact(id: &str, suffix: char) -> ContactReading {
    ContactReading {
        identifier: id.into(),
        given_name: format!("{}{suffix}", "A".repeat(16 * 1024)),
        family_name: "Example".into(),
        organization_name: "Office".into(),
        phones: Vec::new(),
        emails: ["alex", "pat"]
            .iter()
            .map(|name| LabeledReading {
                label: Some("work".into()),
                value: format!("{name}@example.test"),
            })
            .collect(),
    }
}

fn contact_details(id: &str, suffix: char) -> ContactDetails {
    let mut reading = contact(id, suffix);
    reading.emails.reverse();
    ContactDetails {
        reading,
        names: ContactNameDetails {
            middle: "J".into(),
            ..Default::default()
        },
        addresses: vec![PostalAddressReading {
            label: None,
            street: "1 Example Lane".into(),
            sub_locality: String::new(),
            city: "Springfield".into(),
            sub_administrative_area: String::new(),
            state: String::new(),
            postal_code: "12345".into(),
            country: "United States".into(),
            iso_country_code: "US".into(),
        }],
    }
}

impl ContactSource for FixtureContacts {
    fn group_readings(&self) -> Result<Vec<GroupReading>> {
        Ok(["first", "second", "unpicked"]
            .into_iter()
            .map(|id| GroupReading {
                identifier: id.into(),
                name: id.into(),
            })
            .collect())
    }

    fn account_readings(&self) -> Result<Vec<ContainerReading>> {
        Ok(vec![ContainerReading {
            identifier: "account".into(),
            name: "Hidden account".into(),
        }])
    }

    fn group_accounts(&self, _: &str) -> Result<Vec<ContainerReading>> {
        self.account_readings()
    }

    fn records(&self, place: &ContactContainer, only: Option<&str>) -> Result<Vec<ContactReading>> {
        assert!(matches!(place.id().as_str(), "g:first" | "g:second"));
        Ok(["b", "a"]
            .into_iter()
            .filter(|id| only.is_none_or(|only| only == *id))
            .map(|id| contact(id, 'x'))
            .collect())
    }

    fn member_ids(&self, place: MembershipPlace<'_>) -> Result<Vec<String>> {
        let id = match place {
            MembershipPlace::Group(id) => format!("g:{id}"),
            MembershipPlace::Account(id) => format!("a:{id}"),
        };
        self.reads.borrow_mut().push(id.clone());
        if self.fail_unpicked_group && id == "g:unpicked" {
            return Err(FAILED);
        }
        Ok(vec!["a".into(), "b".into()])
    }

    fn details(&self, ids: &[&str]) -> Result<Vec<ContactDetails>> {
        self.reads
            .borrow_mut()
            .push(format!("details:{}", ids.join(",")));
        let suffix = if self.change_cut_suffix { 'z' } else { 'x' };
        Ok(ids.iter().map(|id| contact_details(id, suffix)).collect())
    }
}

#[test]
fn contacts_list_and_get_read_full_page_records_and_id_only_memberships_once() {
    let fixture = FixtureContacts::default();
    let scope = validate_scope(Token::Contacts, &json!({"group":["g:first","g:second"]})).unwrap();
    let args = validate_args(Token::Contacts, "contacts.list", &json!({"limit":1})).unwrap();
    let value = contact_call(&fixture, "contacts.list", &args, &scope).unwrap();
    assert_eq!(
        &*fixture.reads.borrow(),
        &[
            "a:account",
            "g:first",
            "g:second",
            "g:unpicked",
            "details:a"
        ]
    );
    let item = &value["items"][0];
    assert_eq!(item["groups"], json!(["g:first", "g:second"]));
    assert_eq!(item["truncated"], json!(["given_name"]));
    let from_list = revision(item);

    let get_scope = validate_scope(Token::Contacts, &json!({"group":["g:second"]})).unwrap();
    let get_args = validate_args(Token::Contacts, "contacts.get", &json!({"id":"a"})).unwrap();
    let get = contact_call(&fixture, "contacts.get", &get_args, &get_scope).unwrap();
    assert_eq!(get["item"]["groups"], json!(["g:second"]));
    assert_eq!(revision(&get["item"]), from_list);
    assert!(!get.to_string().contains("g:unpicked"));
    assert!(!get.to_string().contains("Hidden account"));

    let places = ["a:account", "g:first", "g:second", "g:unpicked"]
        .map(str::to_owned)
        .into();
    let mut details = contact_details("a", 'x');
    details.reading.emails.reverse();
    assert_eq!(contact_digest(&details, &places), from_list);
    details.addresses[0].iso_country_code = "ZZ".into();
    assert_ne!(contact_digest(&details, &places), from_list);
    let mut places: BTreeSet<_> = places;
    places.remove("g:unpicked");
    assert_ne!(
        contact_digest(&contact_details("a", 'x'), &places),
        from_list
    );
}

#[test]
fn contacts_keep_the_read_when_an_unpicked_group_or_uncut_projection_cannot_be_verified() {
    let scope = validate_scope(Token::Contacts, &json!({"group":["g:first"]})).unwrap();
    let args = validate_args(Token::Contacts, "contacts.get", &json!({"id":"a"})).unwrap();
    let plain = contact_call(&FixtureContacts::default(), "contacts.get", &args, &scope).unwrap();
    let expected = &plain["item"]["given_name"];
    let incomplete = FixtureContacts {
        fail_unpicked_group: true,
        ..Default::default()
    };
    let changed = FixtureContacts {
        change_cut_suffix: true,
        ..Default::default()
    };
    for fixture in [&incomplete, &changed] {
        let value = contact_call(fixture, "contacts.get", &args, &scope).unwrap();
        assert_eq!(&value["item"]["given_name"], expected);
        assert_eq!(value["item"]["truncated"], json!(["given_name"]));
        assert!(value["item"].get("revision").is_none());
    }
    assert!(!incomplete
        .reads
        .borrow()
        .iter()
        .any(|entry| entry.starts_with("details:")));
}
