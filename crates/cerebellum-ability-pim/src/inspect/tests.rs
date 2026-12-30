use std::{cell::RefCell, collections::BTreeSet};

use cerebellum_ability::changes::decode;
use cerebellum_macos::ability_store::{
    ContactDetails, ContactNameDetails, EventDetails, EventReading, MembershipPlace,
    ParticipantReading, PostalAddressReading, ReminderDetails, ReminderReading,
};
use serde_json::json;

use super::{
    super::{
        revisions, validate_scope, ContactContainer, ContactReading, ContactSource,
        ContainerReading, DueDateComponents, GroupReading, Result as ReadResult, SourceTimeZone,
        FAILED,
    },
    *,
};

fn place(id: &str, name: &str, account: Option<&str>, kind: ResolvedPlaceKind) -> Place {
    Place {
        id: id.into(),
        name: name.into(),
        account: account.map(str::to_owned),
        source: Some("source-id".into()),
        kind,
        access: Access::Write,
        sharing: Sharing::Unknown,
    }
}

#[test]
fn trimmed_name_uniqueness_includes_unpicked_places_of_the_same_kind() {
    let subject = place(
        "picked",
        " Work ",
        Some(" Local "),
        ResolvedPlaceKind::Calendar,
    );
    let mut other = place("unpicked", "Work", Some("Local"), ResolvedPlaceKind::List);
    assert_eq!(subject.display(&[]).name.as_str(), "Work");
    assert_eq!(
        subject.display(std::slice::from_ref(&other)).name_unique,
        KnownBool::Yes
    );
    other.kind = ResolvedPlaceKind::Calendar;
    assert_eq!(
        subject.display(std::slice::from_ref(&other)).name_unique,
        KnownBool::No
    );
    other.account = None;
    assert_eq!(subject.display(&[other]).name_unique, KnownBool::Unknown);
}

#[test]
fn fake_sharing_facts_round_trip_and_require_nonblank_identity_and_revision() {
    let change = decode(
        "@cortexkit/ability-reminders",
        "reminders.create",
        br#"{"list":"P","fields":{"title":"Synthetic"}}"#,
    )
    .unwrap();
    let caller = Caller {
        computer: "computer".into(),
        fonso: "fonso".into(),
    };
    let generation = GrantGeneration(123);
    let mut place = place("P", "List", Some("Account"), ResolvedPlaceKind::List);
    for (claim, wire_name) in [
        (Sharing::VerifiedShared as fn(_) -> _, "verified_shared"),
        (Sharing::VerifiedPrivate, "verified_private"),
    ] {
        for (identity, revision, valid) in [
            ("share-id", "revision-2", true),
            (" ", "revision-2", false),
            ("share-id", "", false),
        ] {
            place.sharing = claim(VerifiedSharing {
                identity: identity.into(),
                revision: revision.into(),
            });
            let wire = serde_json::to_value(place.fact()).unwrap();
            assert_eq!(
                wire["resolution"]["unique"]["sharing"][wire_name],
                json!({"identity": identity, "revision": revision})
            );
            let facts = TargetFacts {
                caller: caller.clone(),
                current_generation: Some(generation),
                grant: Some(WriteGrant {
                    caller: caller.clone(),
                    ability: change.ability(),
                    generation,
                    enabled: KnownBool::Yes,
                    write_opt_in: KnownBool::Yes,
                    access: Access::Write,
                    picked_places: Some(BTreeSet::from(["P".into()])),
                }),
                store: TargetStore::Readable(vec![serde_json::from_value(wire).unwrap()]),
                subject: Subject::Create(Destination::Reminders),
            };
            assert_eq!(
                validate(&change, &facts).err(),
                (!valid).then_some(cerebellum_ability::changes::Refuse::Sharing)
            );
        }
    }
}

fn event(organizer: Option<ParticipantReading>, invitees: Vec<ParticipantReading>) -> EventDetails {
    EventDetails {
        reading: EventReading {
            event_identifier: Some("series".into()),
            calendar_identifier: Some("P".into()),
            title: "Synthetic event".into(),
            start_unix_seconds: 0.0,
            end_unix_seconds: 86_400.0,
            occurrence_unix_seconds: Some(0.0),
            all_day: true,
            has_recurrence_rules: false,
            detached: true,
            location: Some("North Wing".into()),
            notes: Some("a\r\nb".into()),
        },
        item_identifier: "event".into(),
        modified_unix_seconds: None,
        time_zone: None,
        organizer,
        invitees,
        alerts: vec![],
        structured_location: None,
    }
}

fn person(current_user: bool) -> ParticipantReading {
    ParticipantReading {
        url: "mailto:person@example.test".into(),
        name: Some("Synthetic person".into()),
        role: 0,
        status: 0,
        kind: 1,
        current_user,
    }
}

#[test]
fn detached_event_uses_native_role_invitees_and_the_reader_revision() {
    let place = place(
        "P",
        "Calendar",
        Some("Account"),
        ResolvedPlaceKind::Calendar,
    );
    let zone = SourceTimeZone::from_iana_name(Some("UTC")).unwrap();
    for (details, role, invitees) in [
        (event(None, vec![]), EventRole::Organizer, KnownBool::No),
        (
            event(None, vec![person(false)]),
            EventRole::Unknown,
            KnownBool::Yes,
        ),
        (
            event(Some(person(false)), vec![]),
            EventRole::Invitee,
            KnownBool::No,
        ),
        (
            event(Some(person(true)), vec![person(false)]),
            EventRole::Organizer,
            KnownBool::Yes,
        ),
    ] {
        let revision = revisions::event_digest(&details).unwrap();
        let subject = event_kit::event_subject(&place, "event", &details, zone).unwrap();
        let InspectedSubject::Existing { fresh, .. } = &subject else {
            panic!("expected existing event")
        };
        let TargetDetails::Events(facts) = &fresh.details else {
            panic!("expected event facts")
        };
        assert_eq!(fresh.revision, revision);
        assert_eq!(facts.role, role);
        assert_eq!(facts.invitees, invitees);
        assert_eq!(facts.recurring, KnownBool::Yes);
        assert_eq!(facts.span_kind, SpanKind::Date);
        let wire = serde_json::to_value(subject).unwrap();
        assert_eq!(
            wire["before"]["values"]["span"],
            json!({"kind": "all_day", "start_date": "1970-01-01", "end_date": "1970-01-02"})
        );
        assert_eq!(wire["before"]["values"]["notes"], "a\nb");
    }
}

#[test]
fn reminder_with_clock_but_no_zone_is_floating() {
    let place = place("P", "List", Some("Account"), ResolvedPlaceKind::List);
    let details = ReminderDetails {
        reading: ReminderReading {
            identifier: "reminder".into(),
            calendar_identifier: Some("P".into()),
            title: "Synthetic reminder".into(),
            notes: None,
            due: Some(DueDateComponents {
                year: Some(2026),
                month: Some(12),
                day: Some(3),
                hour: Some(0),
                minute: Some(15),
                second: None,
                nanosecond: None,
                time_zone: None,
            }),
            completed: true,
            completed_unix_seconds: Some(1_000.55),
        },
        modified_unix_seconds: None,
        recurring: true,
        alerts: vec![],
    };
    let revision = revisions::reminder_digest(&details).unwrap();
    let wire =
        serde_json::to_value(event_kit::reminder_subject(&place, "reminder", &details).unwrap())
            .unwrap();
    assert_eq!(wire["fresh"]["revision"], revision);
    assert_eq!(
        wire["fresh"]["details"]["reminders"],
        json!({"recurring": "yes", "due": "floating"})
    );
    assert_eq!(
        wire["before"]["values"]["due"],
        json!({"kind": "floating", "date": "2026-12-03", "hour": 0, "minute": 15, "second": 0})
    );
    assert_eq!(
        wire["before"]["values"]["completion"]["completed_ms"],
        1_000_000
    );
}

struct ContactFixture {
    picked_member: bool,
    membership_reads: RefCell<Vec<String>>,
    detail_reads: RefCell<Vec<String>>,
}

impl ContactFixture {
    fn new(picked_member: bool) -> Self {
        Self {
            picked_member,
            membership_reads: RefCell::default(),
            detail_reads: RefCell::default(),
        }
    }
}

impl ContactSource for ContactFixture {
    fn group_readings(&self) -> ReadResult<Vec<GroupReading>> {
        Ok(vec![
            GroupReading {
                identifier: "picked".into(),
                name: "Picked group".into(),
            },
            GroupReading {
                identifier: "other".into(),
                name: "Hidden group label".into(),
            },
        ])
    }
    fn account_readings(&self) -> ReadResult<Vec<ContainerReading>> {
        Ok(vec![
            ContainerReading {
                identifier: "home".into(),
                name: "Approved account label".into(),
            },
            ContainerReading {
                identifier: "hidden".into(),
                name: "Hidden account label".into(),
            },
        ])
    }
    fn group_accounts(&self, _: &str) -> ReadResult<Vec<ContainerReading>> {
        Ok(self.account_readings()?.into_iter().take(1).collect())
    }
    fn records(&self, _: &ContactContainer, _: Option<&str>) -> ReadResult<Vec<ContactReading>> {
        panic!("inspection must not read all the contact contents in a group or account")
    }
    fn member_ids(&self, place: MembershipPlace<'_>) -> ReadResult<Vec<String>> {
        let (key, contains) = match place {
            MembershipPlace::Group("picked") => ("picked", self.picked_member),
            MembershipPlace::Group("other") => ("other", true),
            MembershipPlace::Account("home") => ("home", true),
            MembershipPlace::Account("hidden") => ("hidden", false),
            _ => return Err(FAILED),
        };
        self.membership_reads.borrow_mut().push(key.into());
        Ok(if contains {
            vec!["item".into()]
        } else {
            Vec::new()
        })
    }
    fn details(&self, ids: &[&str]) -> ReadResult<Vec<ContactDetails>> {
        assert_eq!(ids, &["item"]);
        self.detail_reads.borrow_mut().push(ids[0].to_owned());
        Ok(vec![contact_details()])
    }
}

fn address() -> PostalAddressReading {
    PostalAddressReading {
        label: Some("Home".into()),
        street: "123 Synthetic Lane".into(),
        sub_locality: String::new(),
        city: "Town".into(),
        sub_administrative_area: String::new(),
        state: "Region".into(),
        postal_code: "12345".into(),
        country: "United States".into(),
        iso_country_code: "US".into(),
    }
}

fn contact_details() -> ContactDetails {
    ContactDetails {
        reading: ContactReading {
            identifier: "item".into(),
            given_name: "Synthetic".into(),
            family_name: "Person".into(),
            organization_name: "Example".into(),
            phones: vec![],
            emails: vec![],
        },
        names: ContactNameDetails::default(),
        addresses: vec![address()],
    }
}

fn resolve_source(
    fixture: &ContactFixture,
    change: &Change,
    scope: &BoundScope,
    unified: impl FnOnce(&str) -> Option<String>,
) -> InspectResult<Resolved<contacts::ContactTarget<()>>> {
    contacts::resolve_source(fixture, change, scope, unified, |id| {
        Some((fixture.details(&[id]).ok()?.pop()?, ()))
    })
}

fn inspect_source(
    fixture: &ContactFixture,
    change: &Change,
    scope: &BoundScope,
    unified: impl FnOnce(&str) -> Option<String>,
) -> InspectResult<Inspection> {
    resolve_source(fixture, change, scope, unified).map(|resolved| resolved.inspection)
}

fn contact_scope() -> BoundScope {
    validate_scope(Token::Contacts, &json!({"group": ["g:picked"]})).unwrap()
}

#[test]
fn contact_outside_requested_pick_is_not_found_before_any_content_fetch() {
    let change = decode(
        "@cortexkit/ability-contacts",
        "contacts.delete",
        br#"{"group":"g:picked","id":"item","revision":"old"}"#,
    )
    .unwrap();
    let fixture = ContactFixture::new(false);
    let refused = inspect_source(&fixture, &change, &contact_scope(), |_| {
        panic!("unscoped linkage lookup")
    });
    assert_eq!(refused.err(), Some(ChangeRefusal::ItemNotFound));
    assert_eq!(*fixture.membership_reads.borrow(), ["picked"]);
    assert!(fixture.detail_reads.borrow().is_empty());
}

#[test]
fn contact_only_exposes_unpicked_memberships_as_ids_and_facts() {
    let change = decode(
        "@cortexkit/ability-contacts",
        "contacts.delete",
        br#"{"group":"g:picked","id":"item","revision":"old"}"#,
    )
    .unwrap();
    let fixture = ContactFixture::new(true);
    let inspect = inspect_source(&fixture, &change, &contact_scope(), |_| {
        Some("unified-id".into())
    })
    .unwrap();
    let wire = serde_json::to_value(inspect).unwrap();
    assert_eq!(
        wire["place"],
        json!({"name": "Picked group", "account": "Approved account label", "name_unique": "yes"})
    );
    let contact = &wire["subject"]["fresh"]["details"]["contacts"];
    assert_eq!(contact["location"]["owning_account"], "a:home");
    assert_eq!(
        contact["location"]["memberships"],
        json!([
            {"id": "g:other", "kind": "contact_group"}, {"id": "g:picked", "kind": "contact_group"}
        ])
    );
    assert_eq!(contact["linked"], "unknown");
    assert_eq!(
        contact["postal"],
        json!({"revision_covers_addresses": "yes", "current_addresses_displayable": "yes", "replacement_preserves_other_content": "yes"})
    );
    let places = BTreeSet::from(["g:picked".into(), "g:other".into(), "a:home".into()]);
    assert_eq!(
        wire["subject"]["fresh"]["revision"],
        revisions::contact_digest(&contact_details(), &places)
    );
    assert_eq!(
        wire["subject"]["before"]["values"]["addresses"][0]["country_code"],
        "US"
    );
    let facts = wire["store"]["readable"].as_array().unwrap();
    assert_eq!(facts.len(), 3);
    assert!(facts
        .iter()
        .all(|fact| fact["resolution"]["unique"]["sharing"] == "unknown"));
    assert!(!wire.to_string().contains("Hidden"));
    assert_eq!(*fixture.detail_reads.borrow(), ["item"]);
}

#[test]
fn the_other_groups_of_a_contact_are_named_only_when_they_are_picked() {
    let fixture = ContactFixture::new(true);
    let other_groups = |place: &str, scope: &[&str]| {
        let input = json!({"group": place, "id": "item", "revision": "old"}).to_string();
        let change = decode(
            "@cortexkit/ability-contacts",
            "contacts.delete",
            input.as_bytes(),
        )
        .unwrap();
        let scope = validate_scope(Token::Contacts, &json!({"group": scope})).unwrap();
        let inspection =
            inspect_source(&fixture, &change, &scope, |id| Some(id.to_owned())).unwrap();
        serde_json::to_value(inspection).unwrap()["other_groups"].clone()
    };
    // The account is never a group. Without another picked group the member is
    // left out.
    assert!(other_groups("g:picked", &["g:picked", "a:home"]).is_null());
    assert_eq!(
        other_groups("g:picked", &["g:picked", "g:other"]),
        json!([{"id": "g:other", "name": "Hidden group label"}])
    );
    assert_eq!(
        other_groups("a:home", &["a:home", "g:picked"]),
        json!([{"id": "g:picked", "name": "Picked group"}])
    );
}

#[test]
fn create_projects_group_and_account_without_fetching_any_item() {
    let change = decode(
        "@cortexkit/ability-contacts",
        "contacts.create",
        br#"{"group":"g:picked","fields":{"given_name":"New"}}"#,
    )
    .unwrap();
    let fixture = ContactFixture::new(false);
    let resolved = resolve_source(&fixture, &change, &contact_scope(), |_| {
        panic!("create has no contact to link")
    })
    .unwrap();
    // One save adds the contact to both.
    assert!(matches!(
        &resolved.target,
        contacts::ContactTarget::New { account, group: Some(group) }
            if account == "home" && group == "picked"
    ));
    assert!(resolved.before.is_none());
    let wire = serde_json::to_value(resolved.inspection).unwrap();
    assert_eq!(
        wire["subject"],
        json!({"kind": "create", "destination": {"contacts": {
            "owning_account": "a:home", "projected": {"owning_account": "a:home", "memberships": [{"id": "g:picked", "kind": "contact_group"}]}
        }}})
    );
    assert!(fixture.detail_reads.borrow().is_empty());
    assert!(fixture.membership_reads.borrow().is_empty());
}

#[test]
fn postal_replacement_checks_unsupported_parts_labels_and_conflicting_codes() {
    let fits = contacts::addresses_fit;
    assert!(fits(&[]));
    assert!(fits(&[address()]));
    let good = address();
    for unsupported in [
        PostalAddressReading {
            sub_locality: "District".into(),
            ..address()
        },
        PostalAddressReading {
            sub_administrative_area: "County".into(),
            ..address()
        },
        PostalAddressReading {
            country: " ".into(),
            ..address()
        },
        PostalAddressReading {
            iso_country_code: "XX".into(),
            ..address()
        },
        PostalAddressReading {
            label: Some("two\nlines".into()),
            ..address()
        },
    ] {
        assert!(!fits(&[address(), unsupported]));
    }
    assert!(fits(&[
        good,
        PostalAddressReading {
            country: "Canada".into(),
            iso_country_code: "CA".into(),
            ..address()
        }
    ]));
}
