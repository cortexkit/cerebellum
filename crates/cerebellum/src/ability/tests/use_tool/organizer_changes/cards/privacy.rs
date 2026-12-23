//! Where the person's data may be during a change: in the complete text of the
//! card and in what goes to the helper, and nowhere else. Every name and text
//! here starts with "private-", so a scan finds any that gets out.

use std::io::{self, Write};

use super::*;
use crate::{
    journal::call_records::{CallRecords, InMemoryCallRecordStorage},
    test_support::mail_vectors::excludes,
};

const MARKERS: &[&str] = &["private-"];
/// What a journal row about a change may say.
const ROW: [&str; 13] = [
    "ability",
    "duration_ms",
    "event",
    "host_calls",
    "item",
    "operation",
    "outcome",
    "package_digest",
    "place",
    "review_id",
    "rule_id",
    "saved_item",
    "version",
];

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Case {
    ability: &'static str,
    action: &'static str,
    input: Value,
    /// What the helper finds.
    inspected: Value,
    /// The place and the item by which the journal may name the change.
    ids: (&'static str, Option<&'static str>),
}

impl Case {
    /// The id after the save, which isn't the one in the request. A deleted
    /// item keeps the id it was deleted under.
    fn saved_id(&self) -> Option<&'static str> {
        (!self.action.ends_with(".delete")).then_some("saved")
    }
}

fn reminder_case(action: &'static str) -> Case {
    let fields = json!({"title": "private-new", "notes": "private-new-notes", "due_ms": 60_000});
    if action == "reminders.create" {
        return Case {
            ability: REMINDERS,
            action,
            input: json!({"list": "home", "fields": fields}),
            inspected: inspected(json!({"kind": "create", "destination": "reminders"})),
            ids: ("home", None),
        };
    }
    let mut input = task("home", "1");
    if action == "reminders.edit" {
        input["fields"] = fields;
    }
    let mut inspected = inspected_task("1");
    let before = &mut inspected["inspection"]["subject"]["before"]["values"];
    before["notes"] = json!("private-notes");
    before["alerts"] =
        json!([{"kind": "location", "place": "private-library", "proximity": "enter"}]);
    Case {
        ability: REMINDERS,
        action,
        input,
        inspected,
        ids: ("home", Some("task")),
    }
}

fn event_case(action: &'static str) -> Case {
    let fields = json!({"title": "private-new", "notes": "private-new-notes",
        "location": "private-new-location", "start_ms": 120_000, "end_ms": 180_000});
    let mut inspected = inspected_event("1", true);
    if action == "events.create" {
        inspected["inspection"]["subject"] = json!({"kind": "create", "destination": {"events": {
            "recurring": "no", "role": "organizer", "invitees": "no"}}});
        return Case {
            ability: CALENDAR,
            action,
            input: json!({"calendar": "first", "fields": fields}),
            inspected,
            ids: ("first", None),
        };
    }
    let mut input = json!({"calendar": "first", "id": "event", "revision": "1"});
    if action == "events.edit" {
        input["fields"] = fields;
    }
    let before = &mut inspected["inspection"]["subject"]["before"]["values"];
    before["notes"] = json!("private-notes");
    before["location"] = json!("private-location");
    Case {
        ability: CALENDAR,
        action,
        input,
        inspected,
        ids: ("first", Some("event")),
    }
}

fn contact_case(action: &'static str) -> Case {
    let entry = |value: &str| json!([{"label": "private-label", "value": value}]);
    let fields = json!({"given_name": "private-new", "family_name": "private-new-family",
        "organization": "private-new-organization", "phones": entry("private-new-phone"),
        "emails": entry("private-new-email"), "addresses": [{"label": null,
            "street": "private-new-street", "city": "private-new-city", "region": "",
            "postal_code": "private-new-code", "country": "private-new-country"}]});
    let mut inspected = inspected_person(json!([{"id": "team", "name": "private-team"}]));
    if action == "contacts.create" {
        inspected["inspection"]["other_groups"] = json!([]);
        inspected["inspection"]["subject"] = json!({"kind": "create", "destination": {"contacts": {
            "owning_account": "account", "projected": {"owning_account": "account",
                "memberships": [{"id": "family", "kind": "contact_group"}]}}}});
        return Case {
            ability: CONTACTS,
            action,
            input: json!({"group": "family", "fields": fields}),
            inspected,
            ids: ("family", None),
        };
    }
    let mut input = json!({"group": "family", "id": "person", "revision": "1"});
    if action == "contacts.edit" {
        input["fields"] = fields;
    }
    let subject = &mut inspected["inspection"]["subject"];
    let before = &mut subject["before"]["values"];
    before["given_name"] = json!("private-given");
    before["phones"] = entry("private-phone");
    before["emails"] = entry("private-email");
    subject["fresh"]["details"]["contacts"]["names"]["given_name"] = json!("private-given");
    Case {
        ability: CONTACTS,
        action,
        input,
        inspected,
        ids: ("family", Some("person")),
    }
}

/// How the change ends.
#[derive(Clone, Copy, Debug)]
enum End {
    Done,
    Declined,
    /// The place was renamed while the card was open.
    Differs,
    NotSaved,
    /// The helper answers with something that isn't a valid reply and contains
    /// the person's data.
    Uncertain,
}

impl End {
    fn code(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Declined => "declined",
            Self::Differs => "item_changed",
            Self::NotSaved => "not_saved",
            Self::Uncertain => "uncertain",
        }
    }
}

struct Watched {
    rig: Rig,
    calls: InMemoryCallRecordStorage,
    /// Every reply to the Fonso.
    replies: Vec<Value>,
}

impl Watched {
    fn new() -> Self {
        let mut rig = rig();
        let calls = InMemoryCallRecordStorage::new();
        rig.f.planes.calls = Arc::new(CallRecords::open(
            Box::new(calls.clone()),
            crate::wall_clock_ms(),
        ));
        rig.approval_features(true, true);
        Self {
            rig,
            calls,
            replies: Vec::new(),
        }
    }

    /// Have the item read, and found and saved like this.
    fn prepare(&self, case: &Case, end: End) {
        let read = json!({"item": {"id": case.input["id"], "list": "home", "calendar": "first",
            "groups": ["family", "team"], "revision": "1", "truncated": []}});
        self.rig
            .begin_read(case.ability)
            .unwrap()
            .record_reply(&read);
        self.rig.inspect_replies(case.inspected.clone());
        let done = match case.saved_id() {
            Some(id) => json!({"status": "done", "id": id, "revision": "2"}),
            None => json!({"status": "done", "id": case.ids.1}),
        };
        self.rig.on_apply(OnApply::Reply(match end {
            End::NotSaved => refused("not_saved"),
            End::Uncertain => json!({"status": "private-status", "title": "private-title"}),
            _ => done,
        }));
    }

    async fn call(&self, case: &Case, input: Value, key: &str) -> Value {
        let (ability, action) = (case.ability, case.action);
        let call = self.rig.call(CHANNEL, ability, action, input, Some(key));
        call.await.1
    }

    /// Make the change with a card, and send it again.
    async fn asked(&mut self, case: &Case, end: End) {
        self.prepare(case, end);
        let key = format!("{}-{end:?}", case.action);
        let change = self.call(case, case.input.clone(), &key);
        let (card, reply) = self
            .rig
            .answered(change, |card| {
                if matches!(end, End::Differs) {
                    let mut renamed = case.inspected.clone();
                    renamed["inspection"]["place"]["name"] = json!("private-renamed");
                    self.rig.inspect_replies(renamed);
                }
                let declines = matches!(end, End::Declined);
                chosen(card, if declines { "deny" } else { "once" })
            })
            .await;
        assert_ended(&reply, end);
        let text = card["transient_preview"]["text"].as_str().unwrap();
        assert!(text.contains("private-"), "{text}");
        assert_eq!(self.call(case, case.input.clone(), &key).await, reply);

        let rows = self.rows(case.action).await;
        let ended = rows.last().unwrap();
        assert_eq!(ended["outcome"], end.code());
        assert_eq!(ended["review_id"], card["requester_ref"]);
        assert!(ended.get("rule_id").is_none());
        self.assert_ids(case, end, ended);
        self.replies.push(reply);
    }

    fn assert_ids(&self, case: &Case, end: End, row: &Value) {
        let (place, item) = case.ids;
        assert_eq!(row["place"], place, "{row}");
        assert_eq!(row.get("item").and_then(Value::as_str), item, "{row}");
        let saved = case.saved_id().filter(|_| matches!(end, End::Done));
        let named = row.get("saved_item").and_then(Value::as_str);
        assert_eq!(named, saved, "{row}");
    }

    async fn rows(&self, action: &str) -> Vec<Value> {
        let export = self.rig.planes.browser.journal_export_for_test().await;
        export
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["detail"].clone())
            .filter(|row| row["event"] == "ability_use" && row["operation"] == action)
            .collect()
    }

    /// Nothing of the person's data is in anything that is stored, sent to
    /// Approvals outside the complete text, or returned to the Fonso.
    async fn assert_private(&self) {
        let journal = self.rig.planes.browser.journal_export_for_test().await;
        for line in journal.lines() {
            let row = serde_json::from_str::<Value>(line).unwrap()["detail"].clone();
            if row["operation"].as_str().is_some_and(is_change) {
                for member in row.as_object().unwrap().keys() {
                    assert!(ROW.contains(&member.as_str()), "{row}");
                }
            }
        }
        excludes("journal", journal.as_bytes(), MARKERS);
        excludes("call records", &self.calls.contents().unwrap(), MARKERS);
        for reply in &self.replies {
            excludes("reply", reply.to_string().as_bytes(), MARKERS);
        }
        for (method, mut params) in self.rig.service.calls() {
            if let Some(preview) = params.get_mut("transient_preview") {
                preview.as_object_mut().unwrap().remove("text").unwrap();
            }
            excludes(&method, params.to_string().as_bytes(), MARKERS);
        }
    }
}

fn is_change(operation: &str) -> bool {
    let verbs = ["create", "edit", "delete", "complete", "reopen"];
    operation
        .rsplit_once('.')
        .is_some_and(|(_, verb)| verbs.contains(&verb))
}

fn assert_ended(reply: &Value, end: End) {
    let ended = reply.get("outcome").unwrap_or(&reply["result"]["status"]);
    assert_eq!(ended, end.code(), "{reply}");
}

#[tokio::test]
async fn a_change_leaves_personal_data_only_in_the_card_text_however_it_ends() {
    let log = Log::default();
    let output = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || output.clone())
        .finish();
    // The runtime of this test has one thread, so its tasks log here too.
    let _subscriber = tracing::subscriber::set_default(subscriber);
    tracing::debug!("organizer-change-trace-control");
    for case in [
        reminder_case(COMPLETE),
        reminder_case(REOPEN),
        reminder_case("reminders.create"),
        reminder_case("reminders.edit"),
        reminder_case("reminders.delete"),
        event_case("events.create"),
        event_case("events.edit"),
        event_case("events.delete"),
        contact_case("contacts.create"),
        contact_case("contacts.edit"),
        contact_case("contacts.delete"),
    ] {
        let mut watched = Watched::new();
        for end in [
            End::Declined,
            End::Differs,
            End::NotSaved,
            End::Uncertain,
            End::Done,
        ] {
            watched.asked(&case, end).await;
        }
        watched.assert_private().await;
    }
    let log = log.0.lock().unwrap().clone();
    assert!(String::from_utf8_lossy(&log).contains("organizer-change-trace-control"));
    excludes("tracing output", &log, MARKERS);
}

#[tokio::test]
async fn a_change_under_a_standing_approval_names_the_rule_and_no_personal_data() {
    for (case, operation) in [
        (reminder_case(COMPLETE), Operation::RemindersComplete),
        (
            reminder_case("reminders.create"),
            Operation::RemindersCreate,
        ),
        (event_case("events.create"), Operation::EventsCreate),
    ] {
        let mut watched = Watched::new();
        let rule = watched.rig.save_rule(case.ability, operation, case.ids.0);
        for end in [End::NotSaved, End::Uncertain, End::Done] {
            watched.prepare(&case, end);
            let key = format!("{end:?}");
            let reply = watched.call(&case, case.input.clone(), &key).await;
            assert_ended(&reply, end);
            watched.replies.push(reply);
            let rows = watched.rows(case.action).await;
            let ended = rows.last().unwrap();
            assert_eq!(ended["outcome"], end.code());
            assert_eq!(ended["rule_id"], json!(rule.id));
            assert!(ended.get("review_id").is_none());
            watched.assert_ids(&case, end, ended);
        }
        assert!(watched.rig.cards().is_empty());
        watched.assert_private().await;
    }
}

/// A request can have text where an id or a member name belongs, and a helper
/// can answer with text where a code belongs.
#[tokio::test]
async fn text_in_the_wrong_place_reaches_no_record_and_no_error() {
    let mut watched = Watched::new();
    let case = reminder_case("reminders.edit");
    watched.prepare(&case, End::Done);
    let with = |member: &str, value: Value| {
        let mut input = case.input.clone();
        input[member] = value;
        input
    };
    for (index, (input, code)) in [
        (with("list", json!("private-list")), "place_unavailable"),
        (with("id", json!("private-title")), "read_required"),
        (with("revision", json!("private-revision")), "read_required"),
        (with("private-member", json!(1)), "ability_input_invalid"),
        (
            with("fields", json!("private-title")),
            "ability_input_invalid",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = watched.call(&case, input, &format!("wrong-{index}")).await;
        assert_eq!(reply["outcome"], code, "{reply}");
        watched.replies.push(reply);
    }
    watched.rig.inspect_replies(refused("private-title"));
    let reply = watched.call(&case, case.input.clone(), "helper").await;
    assert_eq!(reply["outcome"], "helper_unavailable", "{reply}");
    watched.replies.push(reply);

    let rows = watched.rows(case.action).await;
    assert_eq!(rows.len(), watched.replies.len());
    for member in ["place", "item"] {
        assert!(rows[0].get(member).is_none(), "{}", rows[0]);
    }
    assert_eq!(rows[1]["place"], "home");
    assert!(rows[1].get("item").is_none(), "{}", rows[1]);
    assert_eq!(rows.last().unwrap()["item"], "task");
    watched.assert_private().await;
}

/// The names of the place and its account are shown again under Permissions, so
/// a standing approval keeps them. It keeps nothing about the item.
#[tokio::test]
async fn a_saved_standing_approval_keeps_only_the_names_of_its_place() {
    let watched = Watched::new();
    let case = reminder_case("reminders.edit");
    watched.prepare(&case, End::Done);
    let change = watched.call(&case, case.input.clone(), "always");
    let (_, reply) = watched
        .rig
        .answered(change, |card| chosen(card, "always"))
        .await;
    assert_ended(&reply, End::Done);
    let path = cerebellum_core::format_floor::module_directory(&watched.rig.home)
        .join(cerebellum_core::format_floor::ABILITY_CHANGES_TREE)
        .join("ability-changes.json");
    let stored = std::fs::read_to_string(path).unwrap();
    assert!(stored.contains("private-list") && stored.contains("private-account"));
    let names = stored
        .replace("private-list", "")
        .replace("private-account", "");
    excludes("standing approval", names.as_bytes(), MARKERS);
    watched.assert_private().await;
}
