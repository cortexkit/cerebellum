use cerebellum_ability::{
    changes::{
        decode,
        target::{PlaceResolution, TargetStore},
    },
    helper_server::pim_changes::expected_result,
};
use serde_json::json;

use super::*;

// Tuesday, 3 November 2026, 18:00 UTC. Berlin is one hour ahead of UTC then.
const SIX: i64 = 1_793_728_800_000;
const HOUR: i64 = 3_600_000;

/// One change and what the helper found for it.
struct Case {
    ability: &'static str,
    action: &'static str,
    /// The input without the place and the item.
    fields: Option<serde_json::Value>,
    details: serde_json::Value,
    before: Option<serde_json::Value>,
    /// Ids, kinds and sharing of the affected places. The first is requested.
    places: Vec<(&'static str, &'static str, serde_json::Value)>,
    place: serde_json::Value,
    other_groups: serde_json::Value,
    zone: Option<&'static str>,
}

impl Case {
    fn change(&self) -> Change {
        let key = match self.ability {
            "reminders" => "list",
            "calendar" => "calendar",
            _ => "group",
        };
        let mut input = json!({key: self.places[0].0});
        if self.before.is_some() {
            input["id"] = json!("item");
            input["revision"] = json!("1");
        }
        if let Some(fields) = &self.fields {
            input["fields"] = fields.clone();
        }
        let ability = format!("@cortexkit/ability-{}", self.ability);
        decode(&ability, self.action, input.to_string().as_bytes()).unwrap()
    }

    fn inspection(&self) -> Inspection {
        let facts: Vec<_> = self
            .places
            .iter()
            .map(|(id, kind, sharing)| {
                json!({"id": id, "resolution": {"unique": {"source": "source", "kind": kind,
                    "access": "write", "sharing": sharing}}})
            })
            .collect();
        let subject = match &self.before {
            Some(before) => json!({"kind": "existing", "before": before, "fresh": {
                "place": self.places[0].0, "item": "item", "revision": "1", "complete": "yes",
                "details": self.details}}),
            None => json!({"kind": "create", "destination": self.details}),
        };
        serde_json::from_value(json!({"store": {"readable": facts}, "subject": subject,
            "place": self.place, "other_groups": self.other_groups}))
        .unwrap()
    }

    fn try_text(&self) -> Shown<String> {
        self.render().map(|preview| preview.text)
    }

    fn render(&self) -> Shown<RenderedPreview> {
        let (change, inspection) = (self.change(), self.inspection());
        let expected = expected_result(&change, &inspection).unwrap();
        let TargetStore::Readable(places) = &inspection.store else {
            unreachable!()
        };
        let sharing = places
            .iter()
            .map(|place| match &place.resolution {
                PlaceResolution::Unique(found) => (place.id.clone(), found.sharing.clone()),
                _ => unreachable!(),
            })
            .collect();
        Preview {
            change: &change,
            inspection: &inspection,
            expected: &expected,
            sharing: &sharing,
            computer: Some("Studio"),
            zone: self
                .zone
                .map(|zone| SourceTimeZone::from_iana_name(Some(zone)).unwrap()),
            shows_a_time: Cell::new(false),
        }
        .render()
    }

    fn text(&self) -> String {
        let text = self.try_text().ok().expect("a complete text");
        assert!(!text.to_lowercase().contains("agent"), "{text}");
        text
    }

    #[track_caller]
    fn refuses_as_unknown(&self) {
        assert!(matches!(self.try_text(), Err(PreviewError::Unknown)));
    }
}

fn shared(state: &str) -> serde_json::Value {
    json!({state: {"identity": "id", "revision": "1"}})
}

fn reminder(action: &'static str, before: serde_json::Value) -> Case {
    Case {
        ability: "reminders",
        action,
        fields: None,
        details: json!({"reminders": {"recurring": "no", "due": "instant"}}),
        before: Some(json!({"store": "reminder", "values": before})),
        places: vec![("home", "list", json!("unknown"))],
        place: json!({"name": "Groceries", "account": "iCloud", "name_unique": "yes"}),
        other_groups: json!([]),
        zone: Some("Europe/Berlin"),
    }
}

fn event(action: &'static str, before: serde_json::Value) -> Case {
    Case {
        ability: "calendar",
        details: json!({"events": {"recurring": "no", "role": "organizer", "invitees": "yes",
            "span_kind": "timed"}}),
        before: Some(json!({"store": "event", "values": before})),
        places: vec![("home", "calendar", json!("unknown"))],
        place: json!({"name": "Private", "account": "iCloud", "name_unique": "yes"}),
        ..reminder(action, json!({}))
    }
}

/// A contact in the group "family", which is the requested one, and in "team".
fn contact(action: &'static str, before: serde_json::Value) -> Case {
    Case {
        ability: "contacts",
        details: json!({"contacts": {
            "location": {"owning_account": "account", "memberships": [
                {"id": "family", "kind": "contact_group"}, {"id": "team", "kind": "contact_group"}]},
            "names": {"given_name": "Ada", "family_name": null, "organization": null},
            "linked": "all_in_scope",
            "postal": {"revision_covers_addresses": "yes", "current_addresses_displayable": "yes",
                "replacement_preserves_other_content": "yes"}}}),
        before: Some(json!({"store": "contact", "values": before})),
        places: vec![
            ("family", "contact_group", json!("unknown")),
            ("account", "contact_account", shared("verified_private")),
            ("team", "contact_group", shared("verified_shared")),
        ],
        place: json!({"name": "Family", "account": "iCloud", "name_unique": "yes"}),
        other_groups: json!([{"id": "team", "name": "Team"}]),
        ..reminder(action, json!({}))
    }
}

fn milk() -> serde_json::Value {
    json!({"title": "Buy milk", "notes": "Oat\nor soy", "due": {"kind": "instant", "due_ms": SIX},
        "alerts": [
            {"kind": "absolute", "at_ms": SIX},
            {"kind": "absolute", "at_ms": SIX},
            {"kind": "location", "place": "Shop", "proximity": "enter"},
            {"kind": "relative", "offset_ms": -5_400_000},
        ],
        "alerts_at_due": 1, "done": false, "completion": {"kind": "none"}})
}

fn dinner() -> serde_json::Value {
    json!({"title": "Dinner", "notes": "", "location": "Old town",
        "span": {"kind": "timed", "start_ms": SIX, "end_ms": SIX + 2 * HOUR},
        "original_start_ms": SIX,
        "invitees": [{"name": "Lin", "address": "mailto:lin@example.com"},
            {"name": "", "address": "mailto:sam@example.com"}],
        "alerts": [{"kind": "relative", "offset_ms": 0}], "map_place": true})
}

fn address(street: &str, country: &str, code: &str) -> serde_json::Value {
    json!({"label": "_$!<Home>!$_", "street": street, "city": "Bern", "sub_locality": "",
        "region": "", "sub_administrative_area": "", "postal_code": "3000",
        "country": country, "country_code": code})
}

fn ada() -> serde_json::Value {
    json!({"name_prefix": "", "given_name": "Ada", "middle_name": "", "family_name": "Lovelace",
        "previous_family_name": "Byron", "name_suffix": "", "nickname": "",
        "phonetic_given_name": "", "phonetic_middle_name": "", "phonetic_family_name": "",
        "organization": "", "phonetic_organization": "",
        "phones": [{"label": "_$!<Mobile>!$_", "value": "+41 1"}, {"label": "Boat", "value": "+41 2"}],
        "emails": [{"label": "", "value": "ada@example.com"}],
        "addresses": [address("Main St 1", "Switzerland", "ch")],
        "account_id": "account", "group_ids": ["family", "team"]})
}

pub(crate) fn reminder_sample() -> RenderedPreview {
    reminder("reminders.complete", milk())
        .render()
        .ok()
        .unwrap()
}

#[test]
fn a_change_card_keeps_personal_fields_in_the_preview_only() {
    let mut values = ada();
    let mut markers = Vec::new();
    let mut mark = |key: &str| {
        let value = format!("personal-{key}");
        markers.push(value.clone());
        json!(value)
    };
    for (key, value) in values.as_object_mut().unwrap() {
        if value.is_string() && key != "account_id" {
            *value = mark(key);
        }
    }
    values["phones"] = json!([{"label": mark("phone-label"), "value": mark("phone-number")}]);
    values["emails"] = json!([{"label": mark("email-label"), "value": mark("email-address")}]);
    for (key, value) in values["addresses"][0].as_object_mut().unwrap() {
        *value = mark(key);
    }
    let mut case = contact("contacts.delete", values);
    case.place["name"] = mark("requested-group");
    case.place["account"] = mark("owning-account");
    case.other_groups[0]["name"] = mark("other-group");
    let preview = case.render().ok().unwrap();
    let filed = crate::ability_use::organizer::approval::params(
        Operation::ContactsDelete,
        case.action,
        false,
        "review",
        preview,
    )
    .unwrap();
    let text = filed.params["transient_preview"]["text"].as_str().unwrap();
    let words = filed.words.unwrap();
    for marker in markers {
        assert!(text.contains(&marker), "fixture didn't show {marker}");
        assert!(
            !words.to_string().contains(&marker),
            "words contain {marker}"
        );
    }
    assert_eq!(
        words["preview_notes"],
        json!([
            {"code": "contact_leaves_every_group"},
            {"code": "change_cannot_be_undone", "values": {"item": "contact"}},
        ])
    );
}

#[test]
fn completing_a_reminder_shows_its_place_and_only_what_changes() {
    assert_eq!(
        reminder("reminders.complete", milk()).text(),
        "Computer: “Studio”
List: “Groceries” (“iCloud”), may be shared with others
Reminder: “Buy milk”
Due: Tue 3 Nov 2026, 19:00

Time zone: Europe/Berlin"
    );
    let text = reminder("reminders.reopen", milk()).text();
    assert!(text.starts_with("Computer: “Studio”\n"), "{text}");
    assert!(
        text.contains("Nothing in this reminder would be different."),
        "{text}"
    );
}

#[test]
fn deleting_a_reminder_shows_all_of_it() {
    assert_eq!(
        reminder("reminders.delete", milk()).text(),
        "Computer: “Studio”
List: “Groceries” (“iCloud”), may be shared with others

Title: “Buy milk”
Notes: “Oat
    or soy”
Due: Tue 3 Nov 2026, 19:00
Alerts:
- Tue 3 Nov 2026, 19:00
- Tue 3 Nov 2026, 19:00
- on arriving at “Shop”
- 1 hour 30 minutes before

The reminder may have details that aren't shown here. This can't be undone in Alfonso.

Time zone: Europe/Berlin"
    );
}

#[test]
fn moving_or_clearing_a_due_time_says_what_happens_to_each_alert() {
    let mut case = reminder("reminders.edit", milk());
    case.fields = Some(json!({"due_ms": SIX + 30_000, "title": "Buy oat milk"}));
    let text = case.text();
    let changes = "Title
Before: “Buy milk”
After: “Buy oat milk”

Due
Before: Tue 3 Nov 2026, 19:00
After: Tue 3 Nov 2026, 19:00:30

Alerts at the old due time
Before:
- Tue 3 Nov 2026, 19:00
After:
- Tue 3 Nov 2026, 19:00:30

Other alerts, which stay:
- Tue 3 Nov 2026, 19:00
- on arriving at “Shop”
- 1 hour 30 minutes before

Time zone:";
    assert!(text.contains(changes), "{text}");
    // The change says both times, so the old one isn't there a third time.
    assert_eq!(text.matches("\nDue: ").count(), 0, "{text}");

    case.fields = Some(json!({"due_ms": null}));
    let text = case.text();
    let alert = "After: none

Alerts at the old due time
Before:
- Tue 3 Nov 2026, 19:00
After: none

Other alerts, which stay:
- Tue";
    assert!(text.contains(alert), "{text}");

    let mut alone = milk();
    alone["alerts"] = json!([]);
    alone["alerts_at_due"] = json!(0);
    case.before = Some(json!({"store": "reminder", "values": alone}));
    let text = case.text();
    assert!(!text.contains("lerts"), "{text}");
}

#[test]
fn a_new_reminder_is_shown_in_full_and_says_that_no_alert_is_added() {
    let mut case = reminder("reminders.create", json!({}));
    case.before = None;
    case.details = json!("reminders");
    case.places[0].2 = shared("verified_shared");
    case.fields = Some(json!({"title": "Buy milk", "due_ms": SIX}));
    assert_eq!(
        case.text(),
        "Computer: “Studio”
List: “Groceries” (“iCloud”), shared with others

Title: “Buy milk”
Due: Tue 3 Nov 2026, 19:00

No alert is added for the due time.

Time zone: Europe/Berlin"
    );
    assert_eq!(
        case.render().ok().unwrap().notes,
        [Phrase::NoAlertForDueTime]
    );
    case.fields = Some(json!({"title": "Buy milk"}));
    case.places[0].2 = shared("verified_private");
    assert_eq!(
        case.text(),
        "Computer: “Studio”
List: “Groceries” (“iCloud”)

Title: “Buy milk”"
    );
    assert!(case.render().ok().unwrap().notes.is_empty());
}

#[test]
fn an_event_edit_names_the_invitees_and_the_map_place_it_removes() {
    let mut case = event("events.edit", dinner());
    case.fields = Some(json!({"location": "Harbour", "start_ms": SIX, "end_ms": SIX + 8 * HOUR}));
    assert_eq!(
        case.text(),
        "Computer: “Studio”
Calendar: “Private” (“iCloud”), may be shared with others
Event: “Dinner”

Time
Before: Tue 3 Nov 2026, 19:00 to 21:00
After: Tue 3 Nov 2026, 19:00 to Wed 4 Nov 2026, 03:00

Location
Before: “Old town”
After: “Harbour”

The event's location is also a place on the map. This change removes that place and leaves only the text of the location, if there is any.

Invitees:
- “Lin” (“lin@example.com”)
- “sam@example.com”

The invitees may be notified.

Time zone: Europe/Berlin"
    );
    assert_eq!(
        case.render().ok().unwrap().notes,
        [Phrase::MapPlaceRemoved, Phrase::InviteesMayBeNotified]
    );
    // The same text still removes the place on the map.
    case.fields = Some(json!({"location": "Old town"}));
    let text = case.text();
    assert!(text.contains("removes that place"), "{text}");
    assert!(!text.contains("Nothing in this"), "{text}");
    case.fields = Some(json!({"title": "Lunch"}));
    let text = case.text();
    assert!(!text.contains("removes that place"), "{text}");
    let time = "Event: “Dinner”\nTime: Tue 3 Nov 2026, 19:00 to 21:00\n\nTitle\n";
    assert!(text.contains(time), "{text}");
    case.fields = Some(json!({"title": "Dinner"}));
    let unchanged = case.render().ok().unwrap();
    assert!(unchanged
        .text
        .contains("Nothing in this event would be different."));
    assert_eq!(
        unchanged.notes,
        [
            Phrase::NothingWouldBeDifferent {
                item: UnchangedItem::Event
            },
            Phrase::InviteesMayBeNotified
        ]
    );
}

#[test]
fn deleting_an_event_shows_all_of_it() {
    assert_eq!(
        event("events.delete", dinner()).text(),
        "Computer: “Studio”
Calendar: “Private” (“iCloud”), may be shared with others

Title: “Dinner”
Time: Tue 3 Nov 2026, 19:00 to 21:00
Location: “Old town”
Invitees:
- “Lin” (“lin@example.com”)
- “sam@example.com”
Alerts:
- at its time

The invitees may be notified.

The event may have details that aren't shown here. This can't be undone in Alfonso.

Time zone: Europe/Berlin"
    );
}

#[test]
fn an_all_day_event_is_shown_with_its_last_day() {
    let mut case = event("events.create", json!({}));
    case.before = None;
    case.details = json!({"events": {"recurring": "no", "role": "organizer", "invitees": "no"}});
    for (end, time) in [
        ("2026-11-04", "Time: Tue 3 Nov 2026, all day"),
        (
            "2026-11-06",
            "Time: Tue 3 Nov 2026 until the end of Thu 5 Nov 2026, all day",
        ),
    ] {
        case.fields = Some(json!({"title": "Trip", "start_date": "2026-11-03", "end_date": end}));
        let text = case.text();
        assert!(text.ends_with(time), "{text}");
        assert!(!text.contains("notified"), "{text}");
        assert!(!text.contains("Time zone"), "{text}");
    }
}

#[test]
fn deleting_a_contact_shows_all_of_it_and_every_place_it_leaves() {
    assert_eq!(
        contact("contacts.delete", ada()).text(),
        "Computer: “Studio”
Group: “Family” (“iCloud”)

First name: “Ada”
Last name: “Lovelace”
Previous last name: “Byron”
Phones:
- Mobile: “+41 1”
- “Boat”: “+41 2”
Emails:
- “ada@example.com”
Postal addresses:
- Home: street “Main St 1”, city “Bern”, postal code “3000”, country “Switzerland” (“ch”)

This removes the contact from its account and from every group it is in, not only from the place on this card.

The contact may have details that aren't shown here. This can't be undone in Alfonso.

This affects:
- The account “iCloud”
- The group “Family”, may be shared with others
- The group “Team”, shared with others"
    );
}

#[test]
fn a_contact_edit_shows_the_country_of_every_address_before_and_after() {
    let mut case = contact("contacts.edit", ada());
    let new = |label, country| {
        json!({"label": label, "street": "Main St 1", "city": "Bern", "region": "",
            "postal_code": "3000", "country": country})
    };
    case.fields = Some(
        json!({"addresses": [new("Home", "Switzerland"), new("Home", "")],
        "phones": [{"label": "Boat", "value": "+41 2"},
            {"label": "_$!<Mobile>!$_", "value": "+41 1"}]}),
    );
    let text = case.text();
    let changes = "Contact: “Ada Lovelace”

Postal addresses
Before:
- Home: street “Main St 1”, city “Bern”, postal code “3000”, country “Switzerland” (“ch”)
After:
- “Home”: street “Main St 1”, city “Bern”, postal code “3000”, country “Switzerland” (“ch”)
- “Home”: street “Main St 1”, city “Bern”, postal code “3000”, no country

This affects:";
    // The phones are the same ones in another order.
    assert!(text.contains(changes), "{text}");
}

#[test]
fn a_new_contact_affects_its_group_and_account() {
    let mut case = contact("contacts.create", json!({}));
    case.before = None;
    case.places.pop();
    case.other_groups = json!([]);
    case.details = json!({"contacts": {"owning_account": "account", "projected": {
        "owning_account": "account",
        "memberships": [{"id": "family", "kind": "contact_group"}]}}});
    case.fields = Some(json!({"organization": "Engines"}));
    let text = case.text();
    let item = "Organization: “Engines”

This affects:
- The account “iCloud”
- The group “Family”, may be shared with others";
    assert!(text.ends_with(item), "{text}");
}

#[test]
fn a_contact_picked_through_its_account_names_the_account_and_the_groups() {
    let mut case = contact("contacts.delete", ada());
    case.places.swap(0, 1);
    case.place = json!({"name": "iCloud", "account": "", "name_unique": "yes"});
    case.other_groups = json!([{"id": "team", "name": "Team"}, {"id": "family", "name": " \n"}]);
    let text = case.text();
    assert!(text.contains("\nAccount: “iCloud”\n"), "{text}");
    let places = "This affects:
- The account “iCloud”
- The group “Untitled”, may be shared with others
- The group “Team”, shared with others";
    assert!(text.ends_with(places), "{text}");
}

#[test]
fn a_group_without_a_name_from_the_helper_is_never_left_out() {
    for other_groups in [
        json!([]),
        json!([{"id": "other", "name": "Other"}]),
        json!([{"id": "team", "name": "Team"}, {"id": "team", "name": "Team"}]),
        json!([{"id": "team", "name": "Team"}, {"id": "other", "name": "Other"}]),
        json!([{"id": "team", "name": "Team"}, {"id": "family", "name": "Family"}]),
    ] {
        let mut case = contact("contacts.delete", ada());
        case.other_groups = other_groups;
        case.refuses_as_unknown();
    }
    let mut case = reminder("reminders.delete", milk());
    case.other_groups = json!([{"id": "team", "name": "Team"}]);
    case.refuses_as_unknown();
}

#[test]
fn a_time_that_cannot_be_told_is_not_shown_in_another_zone() {
    let mut case = reminder("reminders.complete", milk());
    case.zone = None;
    case.refuses_as_unknown();
    // An hour that a clock change repeats is told apart by its offset.
    let mut twice = milk();
    twice["alerts"] = json!([
        {"kind": "absolute", "at_ms": 1_792_888_200_000_i64},
        {"kind": "absolute", "at_ms": 1_792_891_800_000_i64},
    ]);
    twice["alerts_at_due"] = json!(0);
    let text = reminder("reminders.delete", twice).text();
    let alerts = "- Sun 25 Oct 2026, 02:30 (UTC+02:00)\n- Sun 25 Oct 2026, 02:30 (UTC+01:00)\n";
    assert!(text.contains(alerts), "{text}");
}

#[test]
fn an_item_without_any_details_is_called_empty() {
    let mut item = milk();
    for (name, empty) in [
        ("title", json!("")),
        ("notes", json!("")),
        ("due", json!({"kind": "none"})),
        ("alerts", json!([])),
        ("alerts_at_due", json!(0)),
    ] {
        item[name] = empty;
    }
    let text = reminder("reminders.delete", item).text();
    assert!(text.contains("\n\nThe reminder is empty.\n\n"), "{text}");
}

#[test]
fn text_from_an_item_cannot_pass_for_a_line_of_the_card() {
    let mut item = milk();
    item["title"] = json!("a\u{2028}Due: never\u{202e}b\u{85}c");
    item["notes"] = json!("x\r\n\nThis affects:\n- Nothing");
    let text = reminder("reminders.delete", item).text();
    assert!(
        text.contains("Title: “a[U+2028]Due: never[U+202E]b[U+0085]c”\n"),
        "{text}"
    );
    assert!(
        text.contains("Notes: “x\n    \n    This affects:\n    - Nothing”\n"),
        "{text}"
    );
}

#[test]
fn a_text_over_the_limit_is_refused_and_one_at_the_limit_is_complete() {
    let sized = |bytes: usize| {
        let mut item = milk();
        item["notes"] = json!("n".repeat(bytes));
        reminder("reminders.delete", item)
    };
    let rest = sized(1).text().len() - 1;
    let largest = sized(MAX_BYTES - rest);
    assert_eq!(largest.text().len(), 81_920);
    assert!(matches!(
        sized(MAX_BYTES - rest + 1).try_text(),
        Err(PreviewError::TooLarge)
    ));
}
