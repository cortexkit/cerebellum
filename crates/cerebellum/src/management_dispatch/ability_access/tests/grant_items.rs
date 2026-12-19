//! `ability_access.grant` with `params.items`: several abilities turned on
//! under one operator confirmation.

use super::grant::{allow, check_reply, confirmation, recv};
use super::*;

pub(super) const CALENDAR: &str = "@cortexkit/ability-calendar";
/// A test package reaching two apps, so its choices never come from the
/// fixture's calendar source.
pub(super) const NOTES: &str = "@example/ability-notes";
pub(super) const REMINDERS: &str = "@cortexkit/ability-reminders";
const THREE: [&str; 3] = [CALENDAR, NOTES, REMINDERS];
const SUMMARY: &str = "Turn on Calendar, Notes and Reminders for this Fonso";
/// Test packages named `@example/ability-notes-N`, titled "Example notes number N".
const NUMBERED: &str = "@example/ability-notes-";

/// A fixture that also resolves [`NOTES`] and the [`NUMBERED`] packages.
pub(super) fn fixture() -> Fixture {
    let mut f = Fixture::new();
    let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
    manifest["reach"]["stores"] = json!([]);
    manifest["reach"]["apps"] = json!([
        {"title":"Editor", "linux":{"desktop_id":"org.example.editor.desktop"}},
        {"title":"Writer", "linux":{"desktop_id":"org.example.writer.desktop"}},
    ]);
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .ability_access_fixture
        .resolve = Some(Box::new(move |name| {
        let title = match name.strip_prefix(NUMBERED) {
            Some(index) => format!("Example notes number {index}"),
            None if name == NOTES => "Notes".into(),
            None => return None,
        };
        let mut manifest = manifest.clone();
        manifest["name"] = json!(name);
        manifest["title"] = json!(title);
        Some(parse_builtin(&serde_json::to_vec(&manifest).unwrap()).unwrap())
    }));
    f
}

fn grant_frame(corr: u64, params: &Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        1,
        corr,
        serde_json::to_vec(&json!({"method": GRANT, "params": params})).unwrap(),
    )
    .unwrap()
}

async fn start(f: &Fixture, writer: &mpsc::Sender<Frame>, corr: u64, params: &Value) {
    crate::handle_frame(grant_frame(corr, params), writer, &f.planes)
        .await
        .unwrap();
}

async fn reply(outgoing: &mut mpsc::Receiver<Frame>, corr: u64) -> Value {
    let reply = recv(outgoing).await;
    assert_eq!(
        (
            reply.header.ty,
            reply.header.channel,
            reply.header.epoch,
            reply.header.corr
        ),
        (FrameType::Response, 19, 1, corr),
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert!(outgoing.try_recv().is_err(), "unexpected extra frame");
    serde_json::from_slice(&reply.body).unwrap()
}

/// One item as the single form would send it, picking the offered option at
/// `option`: for a store, 0 is the fixture's "live" calendar and 1 is "other";
/// for [`NOTES`], 0 is Editor and 1 is Writer.
async fn item(f: &Fixture, ability: &str, option: usize) -> Value {
    let reply = call(
        &f.planes,
        CHOICES,
        json!({"agent_id": AGENT, "ability": ability}),
    )
    .await;
    let offer = &reply["result"];
    let section = &offer["sections"][0];
    let key = section["key"]
        .as_str()
        .unwrap_or_else(|| panic!("{ability}: {reply}"));
    json!({
        "ability": ability,
        "reach_digest": offer["reach_digest"],
        "picks": {key: [section["options"][option]["id"]]},
    })
}

pub(super) async fn items(f: &Fixture, picks: &[(&str, usize)]) -> Value {
    let mut items = Vec::new();
    for (ability, option) in picks {
        items.push(item(f, ability, *option).await);
    }
    json!({"agent_id": AGENT, "items": items})
}

fn rows(f: &Fixture, abilities: &[&str]) -> Vec<bool> {
    abilities
        .iter()
        .map(|ability| f.store().snapshot(AGENT, ability).unwrap().row.is_some())
        .collect()
}

fn notices(f: &Fixture) -> Vec<Value> {
    f.planes.calls.events.drain_queued_access_changes()
}

fn granted(ability: &str) -> Value {
    json!({"agent_id": AGENT, "ability": ability, "state": "granted"})
}

/// The operator.confirm outcomes recorded in the ability journal.
async fn confirmations(f: &Fixture) -> Vec<Value> {
    f.planes
        .browser
        .journal_export_for_test()
        .await
        .lines()
        .filter_map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            (row["detail"]["event"] == "operator.confirm").then(|| row["detail"]["outcome"].clone())
        })
        .collect()
}

#[tokio::test]
async fn a_batch_of_three_asks_once_and_commits_three() {
    let f = fixture();
    let params = items(&f, &[(CALENDAR, 0), (NOTES, 1), (REMINDERS, 1)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    assert_eq!(rows(&f, &THREE), [false; 3]);
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"result": {"items": [
            {"ability": CALENDAR, "state": "granted"},
            {"ability": NOTES, "state": "granted"},
            {"ability": REMINDERS, "state": "granted"},
        ]}})
    );
    assert_eq!(rows(&f, &THREE), [true; 3]);
    let row = |ability| f.store().snapshot(AGENT, ability).unwrap().row.unwrap();
    assert_eq!(
        row(CALENDAR).picks.stores[Token::Calendar.as_str()],
        ["live"]
    );
    assert_eq!(row(NOTES).picks.apps, ["Writer"]);
    assert_eq!(
        row(REMINDERS).picks.stores[Token::Reminders.as_str()],
        ["other"]
    );
    assert_eq!(notices(&f), THREE.map(granted));
    assert_eq!(confirmations(&f).await, [json!("confirmed")]);
}

#[tokio::test]
async fn one_invalid_item_refuses_the_batch_before_any_prompt() {
    let f = fixture();
    let valid = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 0)]).await;
    let mut stale = valid.clone();
    stale["items"][1]["reach_digest"] = json!("sha256:stale");
    let mut not_offered = valid.clone();
    not_offered["items"][2]["picks"] = json!({"reminders": ["not-listed"]});
    let mut unknown = valid.clone();
    unknown["items"][1]["ability"] = json!(UNKNOWN);
    for (params, expected) in [
        (
            stale,
            json!({"outcome": "ability_changed", "detail": {"ability": NOTES}}),
        ),
        (
            not_offered,
            json!({"outcome": "invalid_request", "detail": {
                "field": "picks", "reason": "not_offered", "ability": REMINDERS,
            }}),
        ),
        (
            unknown,
            json!({"outcome": "ability_unknown", "detail": {"ability": UNKNOWN}}),
        ),
    ] {
        // `exchange` fails on any frame besides the reply, so no prompt was sent.
        let (ty, reply) = exchange(&f.planes, grant_frame(7, &params)).await;
        assert_eq!((ty, &reply), (FrameType::Response, &expected));
        assert_eq!(rows(&f, &THREE), [false; 3]);
        assert!(notices(&f).is_empty());
        assert!(confirmations(&f).await.is_empty());
    }
}

#[tokio::test]
async fn a_declined_batch_commits_nothing() {
    let f = fixture();
    let params = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 0)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    check_reply(
        &f,
        check,
        FrameType::Error,
        json!({"code": "operator_declined", "message": "refused"}),
    );
    assert_eq!(
        reply(&mut outgoing, 7).await,
        refusal("operator_confirmation_declined")
    );
    assert_eq!(rows(&f, &THREE), [false; 3]);
    assert!(notices(&f).is_empty());
    assert_eq!(
        confirmations(&f).await,
        [json!("operator_confirmation_declined")]
    );
}

#[tokio::test]
async fn an_item_changed_after_the_prompt_refuses_alone() {
    let f = fixture();
    // Only Calendar picks the "live" calendar, which disappears while the
    // operator is asked. The items after it still commit.
    let params = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 1)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    f.choices
        .lock()
        .unwrap()
        .retain(|choice| choice.id != "live");
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"result": {"items": [
            {"ability": CALENDAR, "refusal": {"outcome": "ability_changed"}},
            {"ability": NOTES, "state": "granted"},
            {"ability": REMINDERS, "state": "granted"},
        ]}})
    );
    assert_eq!(rows(&f, &THREE), [false, true, true]);
    assert_eq!(notices(&f), [granted(NOTES), granted(REMINDERS)]);
}

#[tokio::test]
async fn sixteen_items_ask_once_with_a_count_and_commit_all() {
    let f = fixture();
    // Long titles make the listed summary too long for operator.confirm.
    let names: Vec<String> = (0..16).map(|index| format!("{NUMBERED}{index}")).collect();
    let picks: Vec<_> = names.iter().map(|name| (name.as_str(), 0)).collect();
    let params = items(&f, &picks).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, "Turn on 16 abilities for this Fonso").await;
    allow(&f, check);
    let reply = reply(&mut outgoing, 7).await;
    let results = reply["result"]["items"].as_array().unwrap();
    assert_eq!(results.len(), 16);
    for (result, name) in results.iter().zip(&names) {
        assert_eq!(*result, json!({"ability": name, "state": "granted"}));
    }
    assert_eq!(notices(&f).len(), 16);
    assert_eq!(confirmations(&f).await, [json!("confirmed")]);
}

#[tokio::test]
async fn malformed_items_are_refused_without_loading_the_store() {
    let f = Fixture::new();
    let one = json!({"ability": CALENDAR, "reach_digest": "sha256:x", "picks": {}});
    let numbered = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|index| {
                json!({"ability": format!("@example/ability-n{index}"), "reach_digest": "sha256:x", "picks": {}})
            })
            .collect()
    };
    f.set_bytes(b"not JSON");
    for (params, field, reason) in [
        (
            json!({"agent_id": AGENT, "items": numbered(17)}),
            "/items",
            "invalid_value",
        ),
        (
            json!({"agent_id": AGENT, "items": []}),
            "/items",
            "invalid_value",
        ),
        (
            json!({"agent_id": AGENT, "items": [one, {"ability": NOTES, "reach_digest": "sha256:x", "picks": {}}, one]}),
            "/items/2/ability",
            "invalid_value",
        ),
        (
            json!({"agent_id": AGENT, "items": [one], "ability": CALENDAR}),
            "/ability",
            "unknown_field",
        ),
        (
            json!({"agent_id": AGENT, "items": [one], "picks": {}}),
            "/picks",
            "unknown_field",
        ),
        (
            json!({"agent_id": AGENT, "items": {}}),
            "/items",
            "wrong_type",
        ),
        (
            json!({"agent_id": AGENT, "items": [one, 1]}),
            "/items/1",
            "wrong_type",
        ),
        (
            json!({"agent_id": AGENT, "items": [{"ability": CALENDAR, "picks": {}}]}),
            "/items/0/reach_digest",
            "missing_field",
        ),
        (
            json!({"agent_id": AGENT, "items": [{"ability": CALENDAR, "reach_digest": "sha256:x", "picks": {"a/b": [1]}}]}),
            "/items/0/picks/a~1b/0",
            "wrong_type",
        ),
        (
            json!({"agent_id": AGENT, "items": [{"ability": "calendar", "reach_digest": "sha256:x", "picks": {}}]}),
            "/items/0/ability",
            "invalid_value",
        ),
        (
            json!({"agent_id": AGENT, "items": [{"ability": CALENDAR, "reach_digest": "sha256:x", "picks": {}, "extra": 1}]}),
            "/items/0/extra",
            "unknown_field",
        ),
    ] {
        assert_eq!(
            call(&f.planes, GRANT, params).await,
            invalid(field, reason),
            "{field}"
        );
    }
    assert_eq!(f.store().load_count(), 0);
    // Sixteen distinct abilities pass parsing and reach the store.
    assert_eq!(
        call(
            &f.planes,
            GRANT,
            json!({"agent_id": AGENT, "items": numbered(16)})
        )
        .await,
        refusal("ability_grants_unavailable")
    );
}

#[test]
fn the_manifest_advertises_the_items_form() {
    let manifest = crate::manifest::build("cerebellum");
    let provides = &manifest.capabilities.as_ref().unwrap().provides;
    assert!(provides.iter().any(|name| name == GRANT_ITEMS_CAPABILITY));
}
