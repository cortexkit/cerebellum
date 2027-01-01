//! Recorded cards and replies for changes to Reminders, Calendar and Contacts,
//! taken from the real flow with made-up data.
//! `tests/vectors/ability-changes-v1/README.md` describes the files.

use super::*;
use crate::test_support::organizer_vectors::check;

/// One change, what the helper finds and saves for it, and the choices the
/// person must get.
struct Sample {
    case: &'static str,
    ability: &'static str,
    action: &'static str,
    input: Value,
    inspected: Value,
    /// The reply to the `apply`.
    saved: Value,
    choices: &'static [&'static str],
}

const ONE: &[&str] = &["once", "deny"];
const ALWAYS_TOO: &[&str] = &["once", "always", "deny"];
// Tuesday, 3 November 2026, 18:00 in London.
const SIX: i64 = 1_793_728_800_000;
const HOUR: i64 = 3_600_000;

fn saved(id: &str) -> Value {
    json!({"status": "done", "id": id, "revision": "revision-2"})
}

fn place(id: &str, kind: &str, sharing: Value) -> Value {
    json!({"id": id, "resolution": {"unique": {
        "source": "account", "kind": kind, "access": "write", "sharing": sharing}}})
}

fn inspection(places: Value, name: &str, subject: Value) -> Value {
    json!({"status": "inspected", "inspection": {
        "store": {"readable": places},
        "place": {"name": name, "account": "iCloud", "name_unique": "yes"},
        "subject": subject,
    }})
}

fn existing(place: &str, id: &str, details: Value, store: &str, before: Value) -> Value {
    json!({"kind": "existing", "fresh": {
        "place": place, "item": id, "revision": "revision-1", "complete": "yes",
        "details": details,
    }, "before": {"store": store, "values": before}})
}

fn inspected_reminder(due: &str, before: Value) -> Value {
    let details = json!({"reminders": {"recurring": "no", "due": due}});
    let subject = existing("home", "reminder-1", details, "reminder", before);
    let places = json!([place("home", "list", json!("unknown"))]);
    inspection(places, "Household", subject)
}

fn existing_reminder() -> Value {
    json!({"list": "home", "id": "reminder-1", "revision": "revision-1"})
}

fn complete() -> Sample {
    Sample {
        case: "reminders.complete, with the standing approval",
        ability: REMINDERS,
        action: COMPLETE,
        input: existing_reminder(),
        inspected: inspected_reminder(
            "instant",
            json!({"title": "Water the plants", "notes": "The ones on the balcony too.",
                "due": {"kind": "instant", "due_ms": SIX}, "alerts": [], "done": false,
                "completion": {"kind": "none"}}),
        ),
        saved: saved("reminder-1"),
        choices: ALWAYS_TOO,
    }
}

fn move_due_time() -> Sample {
    let mut input = existing_reminder();
    input["fields"] = json!({"due_ms": SIX + 24 * HOUR});
    Sample {
        case: "reminders.edit, a new due time with alerts",
        ability: REMINDERS,
        action: "reminders.edit",
        input,
        inspected: inspected_reminder(
            "instant",
            json!({"title": "Return the library books", "notes": "",
                "due": {"kind": "instant", "due_ms": SIX}, "alerts_at_due": 1,
                "alerts": [
                    {"kind": "absolute", "at_ms": SIX},
                    {"kind": "absolute", "at_ms": SIX - 2 * HOUR},
                    {"kind": "location", "place": "Library", "proximity": "enter"},
                ],
                "done": false, "completion": {"kind": "none"}}),
        ),
        saved: saved("reminder-1"),
        choices: ALWAYS_TOO,
    }
}

/// A deletion shows the whole item, here with notes that nearly fill the card.
fn near_the_limit() -> Sample {
    let notes: Vec<_> = (1..=1_090)
        .map(|line| {
            format!("{line}. A made-up line of long notes, so that the card is nearly full.")
        })
        .collect();
    Sample {
        case: "reminders.delete, a text near the size limit",
        ability: REMINDERS,
        action: "reminders.delete",
        input: existing_reminder(),
        inspected: inspected_reminder(
            "none",
            json!({"title": "Packing list", "notes": notes.join("\n"),
                "due": {"kind": "none"}, "alerts": [], "done": false,
                "completion": {"kind": "none"}}),
        ),
        saved: json!({"status": "done", "id": "reminder-1"}),
        choices: ONE,
    }
}

fn create_event() -> Sample {
    let places = json!([place("first", "calendar", json!("unknown"))]);
    Sample {
        case: "events.create, with the standing approval",
        ability: CALENDAR,
        action: "events.create",
        input: json!({"calendar": "first", "fields": {
            "title": "Dentist", "location": "12 Sample Street", "start_ms": SIX,
            "end_ms": SIX + HOUR, "notes": "Bring the insurance card."}}),
        inspected: inspection(
            places,
            "Family",
            json!({"kind": "create", "destination": {"events": {
                "recurring": "no", "role": "organizer", "invitees": "no"}}}),
        ),
        saved: saved("event-2"),
        choices: ALWAYS_TOO,
    }
}

fn event_with_invitee(case: &'static str, action: &'static str) -> Sample {
    let places = json!([place("first", "calendar", json!("unknown"))]);
    let details = json!({"events": {"recurring": "no", "role": "organizer",
        "invitees": "yes", "span_kind": "timed"}});
    let before = json!({"title": "Dinner with Robin", "notes": "Table for two.",
        "location": "Sample Bistro",
        "span": {"kind": "timed", "start_ms": SIX, "end_ms": SIX + 2 * HOUR},
        "original_start_ms": null,
        "invitees": [{"name": "Robin Example", "address": "mailto:robin@example.com"}],
        "alerts": [{"kind": "relative", "offset_ms": -HOUR}], "map_place": false});
    let subject = existing("first", "event-1", details, "event", before);
    Sample {
        case,
        ability: CALENDAR,
        action,
        input: json!({"calendar": "first", "id": "event-1", "revision": "revision-1"}),
        inspected: inspection(places, "Family", subject),
        saved: saved("event-1"),
        choices: ONE,
    }
}

fn edit_event() -> Sample {
    let mut sample = event_with_invitee(
        "events.edit, an event with an invitee, once only",
        "events.edit",
    );
    sample.input["fields"] = json!({"start_ms": SIX + HOUR, "end_ms": SIX + 3 * HOUR});
    sample
}

fn delete_event() -> Sample {
    Sample {
        saved: json!({"status": "done", "id": "event-1"}),
        ..event_with_invitee("events.delete", "events.delete")
    }
}

fn edit_contact() -> Sample {
    let mut before = json!({
        "given_name": "Robin", "family_name": "Example", "organization": "Sample Bakery",
        "phones": [{"label": "_$!<Home>!$_", "value": "+44 20 7946 0001"}],
        "emails": [{"label": "_$!<Work>!$_", "value": "robin@example.com"}],
        "addresses": [], "account_id": "account", "group_ids": ["family", "team"]});
    for empty in [
        "name_prefix",
        "middle_name",
        "previous_family_name",
        "name_suffix",
        "nickname",
        "phonetic_given_name",
        "phonetic_middle_name",
        "phonetic_family_name",
        "phonetic_organization",
    ] {
        before[empty] = json!("");
    }
    let details = json!({"contacts": {
        "location": {"owning_account": "account", "memberships": [
            {"id": "family", "kind": "contact_group"}, {"id": "team", "kind": "contact_group"}]},
        "names": {"given_name": "Robin", "family_name": "Example",
            "organization": "Sample Bakery"},
        "linked": "all_in_scope",
        "postal": {"revision_covers_addresses": "yes", "current_addresses_displayable": "yes",
            "replacement_preserves_other_content": "yes"}}});
    let shared = json!({"verified_shared": {"identity": "shared-team", "revision": "1"}});
    let places = json!([
        place("account", "contact_account", json!("unknown")),
        place("family", "contact_group", json!("unknown")),
        place("team", "contact_group", shared),
    ]);
    let subject = existing("family", "contact-1", details, "contact", before);
    let mut inspected = inspection(places, "Friends", subject);
    inspected["inspection"]["other_groups"] = json!([{"id": "team", "name": "Football team"}]);
    Sample {
        case: "contacts.edit, a contact in two groups, one of them shared",
        ability: CONTACTS,
        action: "contacts.edit",
        input: json!({"group": "family", "id": "contact-1", "revision": "revision-1",
            "fields": {"organization": "Example Books",
                "phones": [{"label": "_$!<Home>!$_", "value": "+44 20 7946 0002"}]}}),
        inspected,
        saved: saved("contact-1"),
        choices: ONE,
    }
}

/// A Mac called "Studio" in London, whose Fonso has read the item.
async fn ready(sample: &Sample) -> Rig {
    let mut rig = rig();
    cerebellum_ability_service::for_tests::ability::set_computer(
        &mut rig.management().abilities,
        Some(("Studio", "Europe/London")),
    );
    rig.approval_features(true, true);
    if let Some(id) = sample.input.get("id") {
        let read = json!({"item": {"id": id, "list": "home", "calendar": "first",
            "groups": ["family", "team"], "revision": "revision-1", "truncated": []}});
        rig.begin_read(sample.ability).unwrap().record_reply(&read);
    }
    rig.inspect_replies(sample.inspected.clone());
    rig.on_apply(OnApply::Reply(sample.saved.clone()));
    rig
}

impl Sample {
    /// The filed card and the reply to the Fonso.
    async fn answered(&self, rig: &Rig, answer: impl FnOnce(&Value) -> Value) -> (Value, Value) {
        let change = rig.change(self.ability, self.action, self.input.clone());
        let (card, reply) = rig.answered(change, answer).await;
        assert_eq!(choices(&card), self.choices, "{}", self.case);
        (card, reply)
    }
}

/// The request as it was filed, except for the two members that differ from one
/// card to the next.
pub(super) fn fixed(mut card: Value) -> Value {
    assert_eq!(card["requester_ref"].as_str().unwrap().len(), 32);
    card["requester_ref"] = json!(format!("{:032x}", 1));
    let lifetime = card["expires_in_ms"].as_u64().unwrap();
    assert!((1..=600_000).contains(&lifetime));
    card["expires_in_ms"] = json!(600_000);
    card
}

#[tokio::test]
async fn cards_for_changes_match_the_recorded_samples() {
    let mut cards = Vec::new();
    for sample in [
        complete(),
        move_due_time(),
        create_event(),
        edit_event(),
        delete_event(),
        edit_contact(),
        near_the_limit(),
    ] {
        let rig = ready(&sample).await;
        let (legacy, _) = sample.answered(&rig, |card| chosen(card, "once")).await;
        let rig = ready(&sample).await;
        rig.service.report_features(Some(CingulateFeatures {
            transient_preview_once: true,
            option_presence: true,
            card_words: true,
            ..Default::default()
        }));
        let (card, reply) = sample.answered(&rig, |card| chosen(card, "once")).await;
        crate::consent_card::words::assert_words_cover(sample.case, &card, &card["words"]);
        let mut english = fixed(card.clone());
        english.as_object_mut().unwrap().remove("words").unwrap();
        assert_eq!(
            fixed(legacy).to_string(),
            english.to_string(),
            "{}",
            sample.case
        );
        assert_eq!(reply["result"]["status"], "done", "{reply}");
        if sample.action == "reminders.delete" {
            let text = card["transient_preview"]["text"].as_str().unwrap();
            assert!((78_000..=81_920).contains(&text.len()), "{}", text.len());
        }
        cards.push(json!({"case": sample.case,
            "request": {"method": REQUEST, "params": fixed(card)}}));
    }
    check("change-cards.json", json!(cards));
}

#[tokio::test]
async fn replies_to_changes_match_the_recorded_samples() {
    let mut replies = Vec::new();
    for case in [
        "done",
        "done, but the standing approval wasn't saved",
        "done, but the standing approval isn't confirmed",
        "declined",
        "expired",
        "uncertain",
    ] {
        let sample = complete();
        let rig = ready(&sample).await;
        let mut choice = Some("once");
        match case {
            "done, but the standing approval wasn't saved" => {
                choice = Some("always");
                rig.changes().fail_at(&[(Step::Pending, Phase::Before)]);
            }
            "done, but the standing approval isn't confirmed" => {
                choice = Some("always");
                rig.changes()
                    .fail_at(&[(Step::Final, Phase::Sync), (Step::Recheck, Phase::Sync)]);
            }
            "declined" => choice = Some("deny"),
            "expired" => choice = None,
            "uncertain" => rig.on_apply(OnApply::Reply(json!({"status": "unknown"}))),
            _ => {}
        }
        let answer = |card: &Value| match choice {
            Some(choice) => chosen(card, choice),
            None => record(card, "expired", None),
        };
        let (_, reply) = sample.answered(&rig, answer).await;
        let request = json!({"ability": sample.ability, "action": sample.action,
            "input": sample.input});
        replies.push(json!({"case": case, "request": request, "reply": reply}));
    }
    check("change-replies.json", json!(replies));
}
