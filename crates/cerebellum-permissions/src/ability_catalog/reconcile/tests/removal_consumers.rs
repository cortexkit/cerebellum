use super::{
    grant_effects::{row, seed},
    *,
};
use sha2::{Digest, Sha256};

const VECTORS: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../cerebellum/test-vectors/catalog-install-consumers-v1/consumers.json"
));

fn sample(case: &str) -> Value {
    let vectors: Vec<Value> = serde_json::from_slice(VECTORS).unwrap();
    let vector = vectors
        .iter()
        .find(|vector| vector["case"] == case)
        .unwrap();
    let reply: Value = serde_json::from_str(vector["reply_bytes"].as_str().unwrap()).unwrap();
    reply["result"].clone()
}

#[test]
fn catalog_consumers_vectors_are_the_bytes_entorhinal_published() {
    assert_eq!(
        format!("{:x}", Sha256::digest(VECTORS)),
        "54db6edd24435643697e90749adcb3f5bbef8c39fdf011eb9755c7d4cc809118"
    );
    let legacy = GenerationRead::parse(sample("legacy")).unwrap();
    assert_eq!(legacy.active.unwrap().consumers, None);
    let ready = GenerationRead::parse(sample("ready")).unwrap();
    assert_eq!(
        ready.ready().unwrap().consumers.as_ref().unwrap(),
        &["prefrontal", "zeta"]
    );
    let mut reply = sample("active");
    let active = GenerationRead::parse(reply.clone())
        .unwrap()
        .active
        .unwrap();
    assert_eq!(active.consumers.unwrap(), ["prefrontal", "zeta"]);
    reply["active"]["consumers"] = json!([]);
    assert_eq!(
        GenerationRead::parse(reply.clone())
            .unwrap()
            .active
            .unwrap()
            .consumers,
        Some(vec![])
    );
    reply["active"]["consumers"] = Value::Null;
    assert!(GenerationRead::parse(reply).is_none());
}

async fn installed_with_grants(install: &Arc<Reconciler>) -> Value {
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    run(
        install,
        &active(1, "old", std::slice::from_ref(&pin), vec![bytes]),
        "1",
    )
    .await
    .unwrap();
    for agent in ["first", "second"] {
        seed(install, row(install, agent).0);
    }
    pin
}

fn has_grants(install: &Reconciler) -> [bool; 2] {
    ["first", "second"].map(|agent| install.grants.snapshot(agent, ROOT).unwrap().row.is_some())
}

fn omitting(case: &str, revision: u64, id: &str, pin: &Value) -> Value {
    let mut reply = sample(case);
    reply["generation"] = json!(revision);
    reply["active"]["generation_id"] = json!(id);
    reply["locked"] = json!([{"name": ROOT, "incarnation": pin["incarnation"]}]);
    reply
}

#[tokio::test]
async fn active_without_cerebellum_retains_omitted_grants_but_adopts_new_packages() {
    let home = Home::new();
    let pin = installed_with_grants(&home.load()).await;
    let install = home.load();
    let (bytes, addition) = packages(DEP, "2.0.0", "dep", true);
    let mut read = omitting("active", 8, "unacked", &pin);
    read["active"]["closure"]
        .as_array_mut()
        .unwrap()
        .push(addition.clone());
    read["locked"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": DEP, "incarnation": "dep"}));
    let route = Route::new(read.clone(), vec![bytes]);
    run(&install, &route, "unacked").await.unwrap();
    assert_eq!(has_grants(&install), [true; 2]);
    assert!(install.applied.get().packages.contains_key(ROOT));
    assert!(install.applied.get().packages.contains_key(DEP));
    assert!(home.copy(&pin).exists());
    assert!(install.events.drain_queued_access_changes().is_empty());
    let mut metrics = Map::new();
    add_health_metrics(&mut metrics);
    assert!(metrics["ability_install_removal_unacked"].as_u64().unwrap() > 0);

    let install = home.load();
    tokio::time::pause();
    tokio::time::advance(LEGACY_REMOVAL_GRACE).await;
    tokio::time::resume();
    read["active"]["generation_id"] = json!("recorded-empty");
    read["active"]["consumers"] = json!([]);
    read["generation"] = json!(9);
    run(&install, &Route::new(read.clone(), vec![]), "empty")
        .await
        .unwrap();
    assert_eq!(has_grants(&install), [true; 2]);

    read["generation"] = json!(10);
    read["active"]["generation_id"] = json!("acked");
    read["active"]["consumers"] = json!(["cerebellum", "prefrontal"]);
    run(&install, &Route::new(read, vec![]), "acked")
        .await
        .unwrap();
    assert_eq!(has_grants(&install), [false; 2]);
    assert!(!install.applied.get().packages.contains_key(ROOT));
    assert!(install.applied.get().packages.contains_key(DEP));
    assert_eq!(
        install.events.drain_queued_access_changes(),
        ["first", "second"].map(|agent| CommittedChange {
            agent_id: agent.into(),
            ability: ROOT.into(),
            state: crate::ability_grants::AccessState::None,
            row_removed: true,
        })
    );
}

#[tokio::test]
async fn legacy_startup_omission_needs_a_different_generation_not_a_new_revision() {
    let home = Home::new();
    let pin = installed_with_grants(&home.load()).await;
    let install = home.load();
    let mut metrics = Map::new();
    add_health_metrics(&mut metrics);
    let before = metrics["ability_install_removal_unacked"].as_u64().unwrap();
    for (revision, id) in [
        (7, "first-legacy"),
        (8, "first-legacy"),
        (9, "second-legacy"),
    ] {
        let route = Route::new(omitting("legacy", revision, id, &pin), vec![]);
        run(&install, &route, id).await.unwrap();
        assert_eq!(
            has_grants(&install),
            [id == "first-legacy"; 2],
            "{id} at revision {revision}"
        );
    }
    add_health_metrics(&mut metrics);
    assert!(metrics["ability_install_removal_unacked"].as_u64().unwrap() >= before + 2);
}

#[tokio::test]
async fn grace_expiry_requires_rereading_the_active_generation() {
    let home = Home::new();
    let pin = installed_with_grants(&home.load()).await;
    let install = home.load();
    let route = Route::new(omitting("legacy", 7, "legacy", &pin), vec![]);
    run(&install, &route, "startup").await.unwrap();
    assert_eq!(has_grants(&install), [true; 2]);

    tokio::time::pause();
    tokio::time::advance(LEGACY_REMOVAL_GRACE).await;
    tokio::time::resume();
    assert_eq!(has_grants(&install), [true; 2]);
    run(&install, &route, "reread").await.unwrap();
    assert_eq!(has_grants(&install), [false; 2]);
    assert_eq!(route.methods(), [INSTALL, INSTALL]);
}

#[tokio::test]
async fn legacy_active_after_lost_ack_does_not_commit_a_staged_removal_early() {
    let home = Home::new();
    let pin = installed_with_grants(&home.load()).await;
    let install = home.load();
    let mut ready = Route::new(sample("ready"), vec![]);
    let mut target = ready.generation["ready"][0].clone();
    target.as_object_mut().unwrap().remove("consumers");
    ready.generation["ready"][0] = target.clone();
    ready.ack = Err(CallError::Transport);
    run(&install, &ready, "lost").await.unwrap_err();
    assert_eq!(
        home.records().load().unwrap().1.unwrap().effects.remove,
        [ROOT]
    );

    let install = home.load();
    let mut reply = omitting("legacy", 9, target["generation_id"].as_str().unwrap(), &pin);
    reply["active"]["closure"] = target["closure"].clone();
    run(&install, &Route::new(reply, vec![]), "active")
        .await
        .unwrap();
    assert_eq!(has_grants(&install), [true; 2]);
    assert_no_pending(&home);
}

#[tokio::test]
async fn unacked_revision_reset_does_not_delete_grants_on_final_lock_loss() {
    let home = Home::new();
    let install = home.load();
    let pin = installed_with_grants(&install).await;
    run(&install, &active(10, "old", &[pin], vec![]), "advance")
        .await
        .unwrap();
    let route = Route::new(sample("active"), vec![]);
    run(&install, &route, "reset").await.unwrap();
    assert_eq!(has_grants(&install), [true; 2]);
    assert!(install.applied.get().packages[ROOT].unlocked);
    assert!(install.events.drain_queued_access_changes().is_empty());
}

#[tokio::test]
async fn a_ready_generation_that_excludes_cerebellum_is_not_acked() {
    let home = Home::new();
    let pin = installed_with_grants(&home.load()).await;
    let install = home.load();
    let mut reply = sample("ready");
    reply["active"]["generation_id"] = json!("old");
    reply["active"]["closure"] = json!([pin]);
    reply["locked"] = json!([{"name": ROOT, "incarnation": "inc"}]);
    let route = Route::new(reply, vec![]);
    run(&install, &route, "ready").await.unwrap();
    assert_eq!(route.methods(), [INSTALL]);
    assert_eq!(has_grants(&install), [true; 2]);
}

#[tokio::test]
async fn an_unacked_reinstall_cannot_inherit_grants_but_an_unrelated_update_applies() {
    let home = Home::new();
    let install = home.load();
    let (old, mut pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    let (dependency, dep_pin) = packages(DEP, "1.0.0", "dep", false);
    run(
        &install,
        &active(1, "old", &[pin.clone(), dep_pin], vec![old, dependency]),
        "1",
    )
    .await
    .unwrap();
    for agent in ["first", "second"] {
        seed(&install, row(&install, agent).0);
    }

    pin["incarnation"] = json!("reinstalled");
    let (update, dep_pin) = packages(DEP, "2.0.0", "dep", false);
    let mut route = active(8, "unacked", &[pin, dep_pin], vec![update]);
    route.generation["active"]["consumers"] = sample("active")["active"]["consumers"].clone();
    run(&install, &route, "unacked").await.unwrap();
    let applied = install.applied.get();
    assert_eq!(applied.packages[DEP].copy.pin.version, "2.0.0");
    assert_eq!(applied.packages[ROOT].incarnation, "inc");
    assert!(applied.packages[ROOT].unlocked);
    assert_eq!(has_grants(&install), [true; 2]);
}
