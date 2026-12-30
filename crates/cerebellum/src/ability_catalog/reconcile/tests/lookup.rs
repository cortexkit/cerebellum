use super::{
    fixture_io::catalog_io,
    grant_effects::{invoke, reply, row, seed, settings},
    *,
};
#[cfg(target_os = "linux")]
use crate::ability_grants::{turn_on::AbilityVersion, GrantRow, Picks};
use subc_protocol::FrameType;

use crate::{
    ability_catalog::report_intent::Kind, test_support::cause_samples, HealthState, Planes,
};

mod codemode_sample;
mod key_isolation;

const AGENT: &str = "agent";
const FIRST_PARTY: &str = "@cortexkit/ability-catalog-sample";
const REMOVED: &str = "@acme/ability-removed";
const STAGED: &str = "@acme/ability-staged";
const PREFETCHED: &str = "@acme/ability-prefetched";

pub(super) fn planes(home: &Home, install: &Arc<Reconciler>) -> Planes {
    let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    planes.catalog = Some(home.consumer(install));
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(install.grants.clone());
    let mut calls = crate::journal::call_records::CallRecords::in_memory();
    calls.events = install.events.clone();
    planes.calls = Arc::new(calls);
    planes
}

async fn prefetch(install: &Arc<Reconciler>, bytes: Published, pin: &Value) {
    let consumer = crate::ability_catalog::Consumer {
        opener: Arc::new(Route::new(Value::Null, vec![bytes])),
        copies: Some(install.copies.clone()),
        installations: Some(install.clone()),
        triggers: Arc::default(),
    };
    assert_eq!(
        crate::ability_catalog::prefetch::prefetch(
            json!({"generation_id": "next", "packages": [pin]}),
            Some(&consumer),
            untimed_deadline(),
        )
        .await
        .unwrap(),
        json!({"ready":true})
    );
}

async fn list(planes: &Planes) -> Vec<Value> {
    let frame = settings(planes, "ability_access.list", json!({"agent_id":AGENT})).await;
    reply(&frame)["result"]["abilities"]
        .as_array()
        .unwrap()
        .clone()
}

async fn unknown(planes: &Planes, name: &str) -> Vec<Value> {
    let response = reply(&invoke(planes, name, true).await);
    assert_eq!(response["outcome"], "ability_unknown", "{response}");
    response["detail"]["abilities"].as_array().unwrap().clone()
}

fn names(entries: &[Value]) -> Vec<&str> {
    entries
        .iter()
        .map(|row| row["ability"].as_str().unwrap())
        .collect()
}

pub(super) async fn grant(planes: &Planes, agent: &str, name: &str, digest: &str) -> Value {
    reply(
        &settings(
            planes,
            "ability_access.grant",
            json!({"agent_id":agent,"ability":name,"reach_digest":digest,"picks":{}}),
        )
        .await,
    )
}

#[tokio::test]
async fn list_and_unknown_show_only_committed_root_metadata_without_copy_reads() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(false);
    let planes = linux_list_planes(&home, &install);
    let before = list(&planes).await;
    let before_unknown = unknown(&planes, "@acme/ability-unknown").await;
    assert!(names(&before).contains(&"@cortexkit/ability-calendar"));

    let (root, pin) = publish_fixture(calendar_fixture(), FIRST_PARTY, "3.0.0", "root", true);
    let (dep, dep_pin) = packages(DEP, "1.0.0", "dep", false);
    let (removed, removed_pin) = packages(REMOVED, "1.0.0", "old", true);
    catalog_io!(run(
        &install,
        &active(
            1,
            "old",
            &[pin.clone(), dep_pin.clone(), removed_pin],
            vec![root, dep, removed],
        ),
        "1",
    ))
    .await
    .unwrap();
    let current_pins = [pin.clone(), dep_pin];
    let mut current = active(2, "current", &current_pins, vec![]);
    current.generation["active"]["consumers"] = json!(["cerebellum"]);
    catalog_io!(run(&install, &current, "2")).await.unwrap();

    let (staged, staged_pin) = packages(STAGED, "1.0.0", "staged", true);
    let mut next_pins = current_pins.to_vec();
    next_pins.push(staged_pin.clone());
    let mut route = next(3, &next_pins, vec![staged]);
    route.ack = Err(CallError::Transport);
    catalog_io!(run(&install, &route, "3")).await.unwrap_err();
    assert!(home
        .records()
        .load()
        .unwrap()
        .1
        .unwrap()
        .target
        .packages
        .contains_key(STAGED));
    assert!(home.copy(&staged_pin).is_dir());

    let (unapplied, unapplied_pin) = packages(PREFETCHED, "1.0.0", "only-copy", true);
    catalog_io!(prefetch(&install, unapplied, &unapplied_pin)).await;
    assert!(home.copy(&unapplied_pin).is_dir());
    fs::write(home.copy(&pin).join("module.wasm"), b"corrupt").unwrap();

    let listed = list(&planes).await;
    let mut expected = names(&before);
    expected.push(FIRST_PARTY);
    expected.sort_unstable();
    assert_eq!(names(&listed), expected);
    assert_eq!(
        listed
            .iter()
            .filter(|row| row["ability"] != FIRST_PARTY)
            .cloned()
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(
        listed
            .iter()
            .find(|row| row["ability"] == FIRST_PARTY)
            .unwrap(),
        &json!({
            "ability":FIRST_PARTY,"title":"Package sample","version":"3.0.0","acts":false,
            "operations":["sample.read"],
            "durable":false,"state":"none","unavailable":"ability_host_unavailable",
        })
    );
    let unknown = unknown(&planes, REMOVED).await;
    assert_eq!(names(&unknown), expected);
    assert_eq!(
        unknown
            .iter()
            .filter(|row| row["ability"] != FIRST_PARTY)
            .cloned()
            .collect::<Vec<_>>(),
        before_unknown
    );
    assert_eq!(
        unknown
            .iter()
            .find(|row| row["ability"] == FIRST_PARTY)
            .unwrap(),
        &json!({
            "ability":FIRST_PARTY,"title":"Package sample","operations":["sample.read"],
            "turned_on":false,"unavailable":"ability_host_unavailable",
        })
    );
    assert_eq!(install.copies.applied_loads.load(Relaxed), 0);

    install.set_host_reviewed(true);
    let listed = list(&planes).await;
    let entry = listed
        .iter()
        .find(|row| row["ability"] == FIRST_PARTY)
        .unwrap();
    assert!(
        entry.get("unavailable").is_none(),
        "LIST does not check the copy"
    );
    assert_eq!(install.copies.applied_loads.load(Relaxed), 0);
}

#[tokio::test]
async fn unknown_keeps_a_legacy_applied_entry_without_inventing_operation_names() {
    let home = Home::new();
    let install = home.load();
    catalog_io!(apply_card_version(&install, 1, "1.0.0", "legacy", false)).await;
    let mut applied = (*install.applied_snapshot()).clone();
    applied.packages.get_mut(ROOT).unwrap().operations = None;
    install.records.write_applied(&applied).unwrap();
    let install = home.load();
    let planes = planes(&home, &install);

    assert!(names(&list(&planes).await).contains(&ROOT));
    let entries = unknown(&planes, "@acme/ability-unknown").await;
    let entry = entries.iter().find(|row| row["ability"] == ROOT).unwrap();
    assert_eq!(entry["title"], "Package sample");
    assert!(entry.get("operations").is_none());
    assert_eq!(install.copies.applied_loads.load(Relaxed), 0);
}

#[tokio::test]
async fn unknown_off_platform_builtin_still_suggests_applied_roots() {
    let home = Home::new();
    let install = home.load();
    catalog_io!(apply_card_version(&install, 1, "1.0.0", "inc", false)).await;
    let mut planes = planes(&home, &install);
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .abilities
        .pretend(cerebellum_ability::Platform::Linux);
    let unknown = unknown(&planes, "@cortexkit/ability-mail").await;
    assert!(names(&unknown).contains(&ROOT));
    assert_eq!(names(&unknown), names(&list(&planes).await));
    assert!(!names(&unknown).contains(&"@cortexkit/ability-mail"));
}

#[tokio::test]
async fn prefetched_copy_is_neither_selectable_nor_listed() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (bytes, pin) = publish_fixture(calendar_fixture(), FIRST_PARTY, "1.0.0", "waiting", true);
    // Hold a stand-in for the shared slot without stalling any other test.
    static BUSY_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let busy = BUSY_SLOT.try_acquire().unwrap();
    crate::ability_catalog::module_load::TEST_COMPILE_SLOT
        .scope(&BUSY_SLOT, catalog_io!(prefetch(&install, bytes, &pin)))
        .await;
    drop(busy);
    assert!(home.copy(&pin).is_dir());
    let planes = planes(&home, &install);
    assert!(!names(&unknown(&planes, FIRST_PARTY).await).contains(&FIRST_PARTY));
    assert!(!names(&list(&planes).await).contains(&FIRST_PARTY));
    assert_eq!(
        grant(&planes, AGENT, FIRST_PARTY, "unused").await["outcome"],
        "ability_unknown"
    );
    assert_eq!(install.copies.applied_loads.load(Relaxed), 0);
}

#[tokio::test]
async fn key_then_revocation_then_platform_refuse_without_loading_package_bytes() {
    let home = Home::new();
    let install = home.load();
    let mut fixture = calendar_fixture();
    let platform = if cfg!(target_os = "linux") {
        "macos"
    } else {
        "linux"
    };
    fixture.ability["platforms"] = json!([platform]);
    fixture.ck["body"]["ability"]["platforms"] = json!([platform]);
    let (bytes, pin) = publish_fixture(fixture, FIRST_PARTY, "1.0.0", "inc", true);
    let (other, other_pin) = {
        let mut fixture = calendar_fixture();
        fixture.ability["platforms"] = json!([platform]);
        fixture.ck["body"]["ability"]["platforms"] = json!([platform]);
        publish_fixture(fixture, ROOT, "1.0.0", "inc", true)
    };
    let mut route = active(1, "current", &[pin.clone(), other_pin], vec![bytes, other]);
    route.generation["active"]["pinned_status"] =
        json!([{"state":"revoked","name":FIRST_PARTY,"version":"1.0.0"}]);
    run(&install, &route, "1").await.unwrap();
    let (mut first_party_row, _) = row(&install, AGENT);
    seed(&install, first_party_row.clone());
    first_party_row.ability = FIRST_PARTY.into();
    seed(&install, first_party_row);
    fs::write(home.copy(&pin).join("module.wasm"), b"corrupt").unwrap();
    let planes = planes(&home, &install);
    let loads = install.copies.applied_loads.load(Relaxed);

    for (reviewed, name, code) in [
        (false, FIRST_PARTY, "ability_host_unavailable"),
        (true, FIRST_PARTY, "ability_version_revoked"),
        (true, ROOT, "platform_unlisted"),
    ] {
        install.set_host_reviewed(reviewed);
        let before = install.grants.snapshot(AGENT, name).unwrap();
        assert_eq!(reply(&invoke(&planes, name, true).await)["outcome"], code);
        let refused = grant(&planes, AGENT, name, "unused").await;
        let sample = format!("ability_access.grant.{code}");
        cause_samples::sample(&sample, FrameType::Response, &refused);
        assert_eq!(refused["outcome"], code);
        assert_eq!(install.grants.snapshot(AGENT, name).unwrap(), before);
        let listing = list(&planes).await;
        assert_eq!(
            listing.iter().find(|row| row["ability"] == name).unwrap()["unavailable"],
            code
        );
        let identity = crate::ability_catalog::reconcile::CatalogIdentity {
            name: name.into(),
            version: "1.0.0".into(),
            incarnation: "inc".into(),
        };
        let _commit = install.serving().unwrap();
        assert_eq!(install.verify_offer(&identity).unwrap_err().code(), code);
    }
    assert_eq!(install.copies.applied_loads.load(Relaxed), loads);
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert!(install.reports.queued().is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_app_reach_is_listed_but_unenforceable_without_loading_the_copy() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = packages(ROOT, "1.0.0", "inc", true);
    run(&install, &active(1, "current", &[pin], vec![bytes]), "1")
        .await
        .unwrap();
    install.set_host_reviewed(true);
    let planes = planes(&home, &install);
    let code = "reach_unenforceable";
    assert_eq!(reply(&invoke(&planes, ROOT, true).await)["outcome"], code);
    let refused = grant(&planes, AGENT, ROOT, "unused").await;
    let sample = format!("ability_access.grant.{code}");
    cause_samples::sample(&sample, FrameType::Response, &refused);
    assert_eq!(refused["outcome"], code);
    assert_eq!(
        list(&planes)
            .await
            .iter()
            .find(|row| row["ability"] == ROOT)
            .unwrap()["unavailable"],
        code
    );
    assert_eq!(install.copies.applied_loads.load(Relaxed), 0);
}

async fn turn_off(planes: &Planes, install: &Reconciler) {
    let before = install.copies.applied_loads.load(Relaxed);
    assert_eq!(
        reply(
            &settings(
                planes,
                "ability_access.revoke",
                json!({"agent_id":AGENT,"ability":ROOT})
            )
            .await
        ),
        json!({"result":{"state":"none"}})
    );
    assert_eq!(install.copies.applied_loads.load(Relaxed), before);
    assert!(install.grants.snapshot(AGENT, ROOT).unwrap().row.is_none());
    assert!(install
        .grants
        .snapshot("other", ROOT)
        .unwrap()
        .row
        .is_some());
    assert_eq!(
        install.events.drain_queued_access_changes(),
        [json!({"agent_id":AGENT,"ability":ROOT,"state":"none"})]
    );
    let reports = install.reports.queued();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].kind, Kind::Clear);
    assert_eq!(reports[0].incarnation, "inc");
    assert_eq!(reports[0].agent_id, AGENT);
}

#[tokio::test]
async fn offline_alteration_refuses_use_and_turn_on_but_allows_turn_off() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    run(
        &install,
        &active(1, "current", std::slice::from_ref(&pin), vec![bytes]),
        "1",
    )
    .await
    .unwrap();
    let (held, version) = row(&install, AGENT);
    seed(&install, held);
    seed(&install, row(&install, "other").0);
    drop(install);
    fs::write(home.copy(&pin).join("module.wasm"), b"altered offline").unwrap();
    let reopened = home.load();
    reopened.set_host_reviewed(true);
    let planes = planes(&home, &reopened);
    let before = reopened.grants.snapshot(AGENT, ROOT).unwrap();
    let invalid_before = crate::ability_catalog::copy_store::health_counts().0;
    let code = "ability_copy_invalid";
    assert_eq!(reply(&invoke(&planes, ROOT, true).await)["outcome"], code);
    assert_eq!(
        grant(&planes, "never-granted", ROOT, &version.reach_digest).await["outcome"],
        code
    );
    assert!(crate::ability_catalog::copy_store::health_counts().0 >= invalid_before + 2);
    assert_eq!(reopened.grants.snapshot(AGENT, ROOT).unwrap(), before);
    assert!(reopened
        .grants
        .snapshot("never-granted", ROOT)
        .unwrap()
        .row
        .is_none());
    assert!(reopened.events.drain_queued_access_changes().is_empty());
    assert!(reopened.reports.queued().is_empty());
    turn_off(&planes, &reopened).await;
}

#[tokio::test]
async fn publisher_revocation_keeps_the_row_until_turn_off_publishes_the_clear() {
    let home = Home::new();
    let install = home.load();
    catalog_io!(apply_card_version(&install, 1, "1.0.0", "inc", false)).await;
    seed(&install, row(&install, AGENT).0);
    seed(&install, row(&install, "other").0);
    catalog_io!(apply_card_version(&install, 2, "1.0.0", "inc", true)).await;
    let planes = planes(&home, &install);
    let before = install.grants.snapshot(AGENT, ROOT).unwrap();
    let reads = install.copies.applied_loads.load(Relaxed);
    assert_eq!(
        reply(&invoke(&planes, ROOT, true).await)["outcome"],
        "ability_version_revoked"
    );
    assert_eq!(install.copies.applied_loads.load(Relaxed), reads);
    assert_eq!(install.grants.snapshot(AGENT, ROOT).unwrap(), before);
    let entries = list(&planes).await;
    let entry = entries.iter().find(|row| row["ability"] == ROOT).unwrap();
    assert_eq!(entry["state"], "granted");
    assert_eq!(entry["durable"], true);
    assert_eq!(entry["unavailable"], "ability_version_revoked");
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert!(install.reports.queued().is_empty());
    turn_off(&planes, &install).await;
}

#[cfg(ability_package_host_reviewed)]
#[tokio::test]
async fn verified_catalog_module_refused_by_host_counts_and_keeps_the_grant() {
    let home = Home::new();
    let install = home.load();
    let mut fixture = calendar_fixture();
    fixture.module = b"not WebAssembly".to_vec();
    let (bytes, pin) = publish_fixture(fixture, ROOT, "1.0.0", "inc", true);
    // Simulate a copy left by a build that checked archive identity but not Wasm admissibility.
    let catalog = Catalog::new(vec![bytes]);
    let mut route = catalog.open().await.unwrap();
    let mut reader =
        crate::ability_catalog::reader::CatalogReader::new(route.as_mut(), untimed_deadline());
    let verified = crate::ability_catalog::verify::read_archived_package(
        &mut reader,
        &serde_json::from_value(pin.clone()).unwrap(),
    )
    .await
    .unwrap();
    let _hold = Arc::clone(&install.copies)
        .stage(verified)
        .unwrap()
        .publish()
        .unwrap();
    run(&install, &active(1, "current", &[pin], vec![]), "1")
        .await
        .unwrap();
    install.set_host_reviewed(true);
    seed(&install, row(&install, AGENT).0);
    let planes = planes(&home, &install);
    let count = || {
        use subc_protocol::session::ModuleControlResponse;
        let ModuleControlResponse::HealthCheck {
            metrics: Some(metrics),
            ..
        } = crate::control::health_report(&planes.health, &planes.routes, Some(&planes))
        else {
            panic!("expected a health report with metrics")
        };
        metrics["ability_module_invalid"].as_u64().unwrap()
    };
    let before = install.grants.snapshot(AGENT, ROOT).unwrap();
    let invalid_before = count();
    let response =
        grant_effects::invoke_with_args(&planes, ROOT, "sample.read", json!({}), true).await;
    assert_eq!(reply(&response)["outcome"], "ability_module_invalid");
    assert!(count() > invalid_before);
    assert_eq!(install.grants.snapshot(AGENT, ROOT).unwrap(), before);
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert!(install.reports.queued().is_empty());
}

#[cfg(target_os = "linux")]
const SAMPLE_CHANGED: &str = "@acme/ability-sample-changed";
#[cfg(target_os = "linux")]
const SAMPLE_REVOKED: &str = "@acme/ability-sample-revoked";
#[cfg(target_os = "linux")]
const SAMPLE_UNLISTED: &str = "@acme/ability-sample-unlisted";
#[cfg(target_os = "linux")]
const SAMPLE_UNENFORCEABLE: &str = "@acme/ability-sample-unenforceable";
const SAMPLE_HOST: &str = "@acme/ability-sample-host";

fn vectors_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/ability-access-v1")
}

// Byte-for-byte check in the style of the management samples test: the file
// ends in an editor newline that is not part of the frame body, and its hash
// must appear in SHA256SUMS.
fn recorded_list_reply(name: &str) -> Vec<u8> {
    let bytes = std::fs::read(vectors_dir().join(format!("management/{name}.reply.json")))
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    let checksum = format!(
        "{:x}  management/{name}.reply.json",
        <sha2::Sha256 as sha2::Digest>::digest(&bytes)
    );
    assert!(
        std::fs::read_to_string(vectors_dir().join("SHA256SUMS"))
            .unwrap()
            .lines()
            .any(|line| line == checksum),
        "{name} does not match SHA256SUMS"
    );
    bytes.strip_suffix(b"\n").expect("vector newline").to_vec()
}

fn linux_list_planes(home: &Home, install: &std::sync::Arc<Reconciler>) -> Planes {
    let mut planes = planes(home, install);
    // Built-in rows must not depend on the host running the test.
    std::sync::Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .abilities
        .pretend(cerebellum_ability::Platform::Linux);
    planes
}

// A saved covering grant for an installed ability, mirroring the
// grant_effects row helper for an arbitrary catalog name. Only the
// Linux-recorded sample uses it.
#[cfg(target_os = "linux")]
fn covering_grant(install: &std::sync::Arc<Reconciler>, agent: &str, name: &str) -> GrantRow {
    let applied = install.applied.get();
    let copy = install.copies.load(&applied.packages[name].copy).unwrap();
    let version = AbilityVersion::from_package(&copy.package);
    GrantRow {
        agent_id: agent.into(),
        ability: name.into(),
        reach: version.reach.clone(),
        reach_digest: version.reach_digest.clone(),
        acts_allowed: version.acts,
        picks: Picks {
            mail_address: None,
            sites: version.reach.sites.clone(),
            apps: version
                .reach
                .apps
                .iter()
                .map(|app| app.title.clone())
                .collect(),
            stores: version
                .reach
                .stores
                .iter()
                .map(|store| (store.clone(), vec!["picked".into()]))
                .collect(),
        },
        granted_at_ms: 10,
        machine_uuid: None,
    }
}

async fn recorded_list_frame(planes: &Planes) -> subc_protocol::Frame {
    let frame = settings(
        planes,
        "ability_access.list",
        serde_json::json!({"agent_id": AGENT}),
    )
    .await;
    assert_eq!(frame.header.ty, FrameType::Response);
    frame
}

fn assert_recorded_desktop_list(bytes: &[u8], reply: &serde_json::Value, sample: &str) {
    assert_eq!(reply["result"]["apple_mail_access"], "none");
    // The catalog samples predate this Desktop-only member. Keep every other byte pinned.
    let legacy =
        std::str::from_utf8(bytes)
            .unwrap()
            .replacen(r#","apple_mail_access":"none""#, "", 1);
    assert_eq!(legacy.as_bytes(), recorded_list_reply(sample));
}

// The reviewed Linux build produces four of the five `unavailable` codes. The
// fifth (`ability_host_unavailable`) masks the other three whenever the host
// review key is unset, so it is recorded separately below.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn unavailable_installed_rows_match_the_recorded_list_sample() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (changed_bytes, changed_pin) = publish_fixture(
        calendar_fixture(),
        SAMPLE_CHANGED,
        "1.0.0",
        "inc-changed",
        true,
    );
    let (revoked_bytes, revoked_pin) = publish_fixture(
        calendar_fixture(),
        SAMPLE_REVOKED,
        "1.0.0",
        "inc-revoked",
        true,
    );
    let mut unlisted = calendar_fixture();
    unlisted.ability["platforms"] = serde_json::json!(["macos"]);
    unlisted.ck["body"]["ability"]["platforms"] = serde_json::json!(["macos"]);
    let (unlisted_bytes, unlisted_pin) =
        publish_fixture(unlisted, SAMPLE_UNLISTED, "1.0.0", "inc-unlisted", true);
    let (unenforceable_bytes, unenforceable_pin) =
        packages(SAMPLE_UNENFORCEABLE, "1.0.0", "inc-unenforceable", true);
    let pins = [changed_pin, revoked_pin, unlisted_pin, unenforceable_pin];
    // The locked register names a different incarnation for the changed
    // ability, which marks exactly that entry unlocked.
    let mut locked = pins.clone();
    locked[0]["incarnation"] = serde_json::json!("elsewhere");
    let mut active = generation("current", "active", &pins);
    active["pinned_status"] = serde_json::json!([{
        "state": "revoked", "name": SAMPLE_REVOKED, "version": "1.0.0",
    }]);
    run(
        &install,
        &Route::new(
            view(1, active, vec![], &locked),
            vec![
                changed_bytes,
                revoked_bytes,
                unlisted_bytes,
                unenforceable_bytes,
            ],
        ),
        "1",
    )
    .await
    .unwrap();
    // The revoked version keeps a saved covering grant: the row reads
    // `granted` and `unavailable` at once.
    seed(&install, covering_grant(&install, AGENT, SAMPLE_REVOKED));

    let planes = linux_list_planes(&home, &install);
    let frame = recorded_list_frame(&planes).await;
    let reply: serde_json::Value = serde_json::from_slice(&frame.body).unwrap();
    assert_recorded_desktop_list(&frame.body, &reply, "list.unavailable");
    let abilities = reply["result"]["abilities"].as_array().unwrap();
    assert_eq!(abilities.len(), 7, "{reply}");
    for (name, code, state, durable) in [
        (SAMPLE_CHANGED, "ability_changed", "none", false),
        (SAMPLE_REVOKED, "ability_version_revoked", "granted", true),
        (SAMPLE_UNLISTED, "platform_unlisted", "none", false),
        (SAMPLE_UNENFORCEABLE, "reach_unenforceable", "none", false),
    ] {
        let row = abilities
            .iter()
            .find(|row| row["ability"] == name)
            .unwrap_or_else(|| panic!("{name} is not listed: {reply}"));
        assert_eq!(row["unavailable"], code, "{name}: {row}");
        assert_eq!(row["state"], state, "{name}: {row}");
        assert_eq!(row["durable"], durable, "{name}: {row}");
    }
    assert!(
        abilities
            .iter()
            .filter(|row| row["ability"]
                .as_str()
                .is_some_and(|ability| ability.starts_with("@cortexkit/")))
            .all(|row| row.get("unavailable").is_none()),
        "built-in rows never carry unavailable: {reply}"
    );
}

#[tokio::test]
async fn host_unreviewed_list_row_matches_the_recorded_sample() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), SAMPLE_HOST, "1.0.0", "inc-host", true);
    run(&install, &active(1, "current", &[pin], vec![bytes]), "1")
        .await
        .unwrap();
    install.set_host_reviewed(false);

    let planes = linux_list_planes(&home, &install);
    let frame = recorded_list_frame(&planes).await;
    let reply: serde_json::Value = serde_json::from_slice(&frame.body).unwrap();
    assert_recorded_desktop_list(&frame.body, &reply, "list.unavailable-host");
    let abilities = reply["result"]["abilities"].as_array().unwrap();
    assert_eq!(abilities.len(), 4, "{reply}");
    let row = abilities
        .iter()
        .find(|row| row["ability"] == SAMPLE_HOST)
        .unwrap_or_else(|| panic!("{SAMPLE_HOST} is not listed: {reply}"));
    assert_eq!(row["unavailable"], "ability_host_unavailable", "{row}");
}
