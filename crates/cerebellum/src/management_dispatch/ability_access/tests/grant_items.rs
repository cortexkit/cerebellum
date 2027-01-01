//! `ability_access.grant` with `params.items`: several abilities turned on
//! under one operator confirmation.

use super::grant::{allow, check_reply, confirmation, confirmed_lines, grant_lines, whole_reply};
use super::*;
use crate::test_support::cause_samples;
use std::sync::atomic::AtomicBool;

pub(super) const CALENDAR: &str = "@cortexkit/ability-calendar";
/// A test package reaching two apps, so its choices never come from the
/// fixture's calendar source.
pub(super) const NOTES: &str = "@example/ability-notes";
pub(super) const REMINDERS: &str = "@cortexkit/ability-reminders";
const THREE: [&str; 3] = [CALENDAR, NOTES, REMINDERS];
const SUMMARY: &str = "Turn on Calendar, Notes and Reminders for this Fonso";
/// Test packages named `@example/ability-notes-N`, titled "Example notes number N".
const NUMBERED: &str = "@example/ability-notes-";

/// Test packages titled "Note N".
const SHORT: &str = "@example/ability-short-";
/// Test packages whose titles have 80 characters, the most a package may have.
pub(super) const LONG: [&str; 2] = ["@example/ability-long-0", "@example/ability-long-1"];

/// A fixture that also resolves [`NOTES`] and the [`NUMBERED`], [`SHORT`] and
/// [`LONG`] packages.
pub(super) fn fixture() -> Fixture {
    fixture_with(|_, _| {})
}

/// The [`fixture`], calling `on_notes` with the route table and the manifest
/// each time [`NOTES`] is resolved. It may close the route or edit the manifest.
fn fixture_with(
    on_notes: impl Fn(&crate::RouteBindings, &mut Value) + Send + Sync + 'static,
) -> Fixture {
    let mut f = Fixture::new();
    let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
    manifest["reach"]["stores"] = json!([]);
    manifest["reach"]["apps"] = json!([
        {"title":"Editor", "linux":{"desktop_id":"org.example.editor.desktop"}},
        {"title":"Writer", "linux":{"desktop_id":"org.example.writer.desktop"}},
    ]);
    let routes = Arc::clone(&f.planes.routes);
    cerebellum_ability_service::for_tests::ability::set_resolve(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(Box::new(move |name| {
            let title = if let Some(index) = name.strip_prefix(NUMBERED) {
                format!("Example notes number {index}")
            } else if let Some(index) = name.strip_prefix(SHORT) {
                format!("Note {index}")
            } else if LONG.contains(&name) {
                format!("{:x<80}", "Long title ")
            } else if name == NOTES {
                "Notes".into()
            } else {
                return None;
            };
            let mut manifest = manifest.clone();
            manifest["name"] = json!(name);
            manifest["title"] = json!(title);
            if name == NOTES {
                on_notes(&routes, &mut manifest);
            }
            Some(parse_builtin(&serde_json::to_vec(&manifest).unwrap()).unwrap())
        })),
    );
    f
}

pub(super) fn grant_frame(corr: u64, params: &Value) -> Frame {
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

pub(super) async fn start(f: &Fixture, writer: &mpsc::Sender<Frame>, corr: u64, params: &Value) {
    crate::handle_frame(grant_frame(corr, params), writer, &f.planes)
        .await
        .unwrap();
}

/// The reply without its causes, which the recorded samples check.
pub(super) async fn reply(outgoing: &mut mpsc::Receiver<Frame>, corr: u64) -> Value {
    let reply = whole_reply(outgoing, corr).await;
    assert!(outgoing.try_recv().is_err(), "unexpected extra frame");
    without_causes(reply)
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

pub(super) fn notices(f: &Fixture) -> Vec<Value> {
    f.planes.calls.events.drain_queued_access_changes()
}

fn granted(ability: &str) -> Value {
    json!({"agent_id": AGENT, "ability": ability, "state": "granted"})
}

/// The operator.confirm outcomes recorded in the ability journal.
async fn confirmations(f: &Fixture) -> Vec<Value> {
    f.planes
        .activity_lines_for_test()
        .lines()
        .filter_map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            (row["what"] == "operator.confirm").then(|| row["how"].clone())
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
    assert_eq!(f.store().save_count(), 1);
    assert_eq!(notices(&f), THREE.map(granted));
    assert_eq!(grant_lines(&f).await, confirmed_lines(&THREE, None));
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

/// Assert that a batch refused after the confirmation left no trace.
fn assert_nothing_saved(f: &Fixture, abilities: &[&str]) {
    assert_eq!(rows(f, abilities), vec![false; abilities.len()]);
    assert_eq!(f.store().save_count(), 0);
    assert!(notices(f).is_empty());
    assert!(f.planes.consent_drain.history.pending_for_test().is_empty());
}

#[tokio::test]
async fn choices_changed_after_the_prompt_refuse_the_whole_batch() {
    let f = fixture();
    // Only Calendar, the middle item, picks the "live" calendar, which
    // disappears while the operator is asked.
    let order = [NOTES, CALENDAR, REMINDERS];
    let params = items(&f, &[(NOTES, 0), (CALENDAR, 0), (REMINDERS, 1)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(
        &mut outgoing,
        "Turn on Notes, Calendar and Reminders for this Fonso",
    )
    .await;
    f.choices
        .lock()
        .unwrap()
        .retain(|choice| choice.id != "live");
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"outcome": "ability_changed", "detail": {"ability": CALENDAR}})
    );
    assert_nothing_saved(&f, &order);
    assert_eq!(
        grant_lines(&f).await,
        confirmed_lines(&order, Some("ability_changed"))
    );
}

#[tokio::test]
async fn a_package_changed_after_the_prompt_refuses_the_whole_batch() {
    for member in ["reach", "acts"] {
        let changed = Arc::new(AtomicBool::new(false));
        let f = fixture_with({
            let changed = changed.clone();
            move |_, manifest| {
                if !changed.load(Ordering::SeqCst) {
                } else if member == "reach" {
                    manifest["reach"]["sites"] = json!(["https://example.com"]);
                } else {
                    manifest["operations"][0]["acts"] = json!(true);
                }
            }
        });
        let params = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 0)]).await;
        let (writer, mut outgoing) = mpsc::channel(8);
        start(&f, &writer, 7, &params).await;
        let check = confirmation(&mut outgoing, SUMMARY).await;
        changed.store(true, Ordering::SeqCst);
        allow(&f, check);
        assert_eq!(
            reply(&mut outgoing, 7).await,
            json!({"outcome": "ability_changed", "detail": {"ability": NOTES}}),
            "{member}"
        );
        assert_nothing_saved(&f, &THREE);
    }
}

#[tokio::test]
async fn a_revoke_after_the_prompt_refuses_the_whole_batch() {
    let f = fixture();
    let params = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 0)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    revoke(&f, NOTES).await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"outcome": "ability_changed", "detail": {"ability": NOTES}})
    );
    assert_nothing_saved(&f, &THREE);
}

async fn revoke(f: &Fixture, ability: &str) {
    assert_eq!(
        call(
            &f.planes,
            REVOKE,
            json!({"agent_id": AGENT, "ability": ability})
        )
        .await,
        json!({"result": {"state": "none"}})
    );
}

#[tokio::test]
async fn several_changes_after_the_prompt_are_all_named_in_request_order() {
    let f = fixture();
    let params = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 1)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    // Calendar loses its choice, and Reminders' stamp goes stale.
    f.choices
        .lock()
        .unwrap()
        .retain(|choice| choice.id != "live");
    revoke(&f, REMINDERS).await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"outcome": "ability_changed", "detail": {
            "ability": CALENDAR, "abilities": [CALENDAR, REMINDERS],
        }})
    );
    assert_nothing_saved(&f, &THREE);
}

#[tokio::test]
async fn a_route_closed_during_the_recheck_saves_nothing() {
    let confirmed = Arc::new(AtomicBool::new(false));
    // The route closes while the middle item is rechecked.
    let f = fixture_with({
        let confirmed = confirmed.clone();
        move |routes, _| {
            if confirmed.load(Ordering::SeqCst) {
                routes.remove(19, 1);
            }
        }
    });
    let params = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 0)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    confirmed.store(true, Ordering::SeqCst);
    allow(&f, check);
    tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        while f.planes.health.oldest_in_flight_instant().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(f.planes.routes.get(19, 1).is_none());
    assert_nothing_saved(&f, &THREE);
    assert_eq!(
        grant_lines(&f).await,
        confirmed_lines(&THREE, Some("route_closed"))
    );
}

#[tokio::test]
async fn a_failed_save_keeps_the_earlier_grants_and_publishes_nothing() {
    let mut f = fixture();
    f.seed(true, &["other"]);
    Arc::get_mut(
        Arc::get_mut(&mut f.planes.management)
            .unwrap()
            .abilities
            .ability_grants
            .as_mut()
            .unwrap(),
    )
    .unwrap()
    .fail_saves();
    let path = f
        .home
        .path()
        .join("cortexkit/cerebellum/journal")
        .join(STORE_FILE);
    let before = fs::read(&path).unwrap();
    let saves = f.store().save_count();
    let params = items(&f, &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 0)]).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    allow(&f, check);
    let refused = whole_reply(&mut outgoing, 7).await;
    let name = "ability_access.grant.items.not_saved";
    cause_samples::sample(name, FrameType::Response, &refused);
    let refused = without_causes(refused);
    assert_eq!(refused, refusal("ability_grants_unavailable"));
    assert_eq!(f.store().save_count(), saves + 1);
    assert_eq!(fs::read(&path).unwrap(), before);
    let kept = f.store().snapshot(AGENT, CALENDAR).unwrap().row.unwrap();
    assert_eq!(kept.picks.stores[Token::Calendar.as_str()], ["other"]);
    assert_eq!(rows(&f, &THREE), [true, false, false]);
    assert!(notices(&f).is_empty());
    assert_eq!(
        grant_lines(&f).await,
        confirmed_lines(&THREE, Some("ability_grants_unavailable"))
    );
}

/// A batch mixing two built-in abilities with an installed one, whose grant
/// also clears the marker an earlier update left.
#[tokio::test]
async fn an_installed_item_is_rechecked_with_the_batch_and_a_lost_marker_write_still_succeeds() {
    use crate::ability_catalog::reconcile::tests::{
        fail_marker_writes, grant_store, install_card_version, mark_withdrawn, reports_queued, ROOT,
    };
    use crate::ability_tests::catalog::service_fixture::Home;

    let home = Home::new();
    let catalog = home.load();
    install_card_version(&catalog, 1, "1.0.0", "first", false).await;
    let mut f = fixture();
    f.planes.catalog = Some(crate::ability_tests::catalog::service_fixture::consumer(
        &catalog,
    ));
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(grant_store(&catalog).clone());
    let order = [CALENDAR, ROOT, REMINDERS];
    if !cfg!(ability_package_host_reviewed) {
        let calendar = item(&f, CALENDAR, 0).await;
        let installed = json!({"ability": ROOT, "reach_digest": "sha256:test", "picks": {}});
        let reminders = item(&f, REMINDERS, 0).await;
        let params = json!({"agent_id": AGENT, "items": [calendar, installed, reminders]});
        let answer = call(&f.planes, GRANT, params).await;
        assert_eq!(answer["outcome"], "ability_host_unavailable", "{answer}");
        assert_eq!(answer["detail"]["ability"], ROOT);
        assert_nothing_saved(&f, &order);
        assert_eq!(reports_queued(&catalog), 0);
        return;
    }
    let picks = [(CALENDAR, 0), (ROOT, 0), (REMINDERS, 0)];
    let summary = "Turn on Calendar, Package sample and Reminders for this Fonso";
    let (writer, mut outgoing) = mpsc::channel(8);

    let params = items(&f, &picks).await;
    start(&f, &writer, 7, &params).await;
    let check = confirmation(&mut outgoing, summary).await;
    // The same version reinstalled is a different installation from the one the
    // operator was asked about.
    install_card_version(&catalog, 2, "1.0.0", "second", false).await;
    mark_withdrawn(&catalog, AGENT);
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await["detail"],
        json!({"ability": ROOT})
    );
    assert_nothing_saved(&f, &order);
    assert_eq!(reports_queued(&catalog), 0);
    assert!(catalog.withdrawn(AGENT, ROOT).unwrap());

    let granted_reply = json!({"result": {"items": order.map(|ability| {
        json!({"ability": ability, "state": "granted"})
    })}});
    let params = items(&f, &picks).await;
    start(&f, &writer, 8, &params).await;
    let check = confirmation(&mut outgoing, summary).await;
    allow(&f, check);
    assert_eq!(reply(&mut outgoing, 8).await, granted_reply);
    assert_eq!(rows(&f, &order), [true; 3]);
    assert_eq!(notices(&f), order.map(granted));
    assert_eq!(reports_queued(&catalog), 1);
    assert!(!catalog.withdrawn(AGENT, ROOT).unwrap());

    // The rows are saved before the marker, so a refusal here would tell the
    // caller that nothing was saved.
    mark_withdrawn(&catalog, AGENT);
    fail_marker_writes(&catalog);
    let params = items(&f, &picks).await;
    // The same choices once more need no confirmation.
    start(&f, &writer, 9, &params).await;
    assert_eq!(reply(&mut outgoing, 9).await, granted_reply);
    assert_eq!(rows(&f, &order), [true; 3]);
    assert_eq!(notices(&f), order.map(granted));
    assert!(catalog.withdrawn(AGENT, ROOT).unwrap());
}

/// One check is enough however many abilities there are. When their names don't
/// fit into its line, the line says how many there are.
#[tokio::test]
async fn a_batch_whose_titles_do_not_fit_is_asked_once_with_the_number() {
    let names: Vec<String> = (0..16).map(|index| format!("{NUMBERED}{index}")).collect();
    let numbered: Vec<_> = names.iter().map(|name| (name.as_str(), 0)).collect();
    // Two of the longest titles leave room for Calendar and nothing more.
    let long = [(LONG[0], 0), (LONG[1], 0), (CALENDAR, 0), (REMINDERS, 0)];
    let listed: Vec<_> = (0..6)
        .map(|n| format!("Example notes number {n}"))
        .collect();
    let named = format!(
        "Turn on {} and Example notes number 6 for this Fonso",
        listed.join(", ")
    );
    for (picks, summary) in [
        (&numbered[..], "Turn on 16 abilities for this Fonso"),
        (&long[..], "Turn on 4 abilities for this Fonso"),
        // Seven of these names still fit, so the line names them.
        (&numbered[..7], named.as_str()),
    ] {
        let f = fixture();
        let params = items(&f, picks).await;
        let (writer, mut outgoing) = mpsc::channel(8);
        start(&f, &writer, 7, &params).await;
        let check = confirmation(&mut outgoing, summary).await;
        allow(&f, check);
        let reply = reply(&mut outgoing, 7).await;
        let results = reply["result"]["items"].as_array().unwrap();
        assert_eq!(results.len(), picks.len());
        assert_eq!(f.store().save_count(), 1);
        assert_eq!(confirmations(&f).await, [json!("confirmed")]);
    }
}

#[tokio::test]
async fn sixteen_items_ask_once_naming_each_and_commit_all() {
    let f = fixture();
    let names: Vec<String> = (0..16).map(|index| format!("{SHORT}{index}")).collect();
    let picks: Vec<_> = names.iter().map(|name| (name.as_str(), 0)).collect();
    let params = items(&f, &picks).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, &params).await;
    let listed: Vec<_> = (0..15).map(|index| format!("Note {index}")).collect();
    let summary = format!("Turn on {} and Note 15 for this Fonso", listed.join(", "));
    let check = confirmation(&mut outgoing, &summary).await;
    allow(&f, check);
    let reply = reply(&mut outgoing, 7).await;
    let results = reply["result"]["items"].as_array().unwrap();
    assert_eq!(results.len(), 16);
    for (result, name) in results.iter().zip(&names) {
        assert_eq!(*result, json!({"ability": name, "state": "granted"}));
    }
    assert_eq!(f.store().save_count(), 1);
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
