use super::{
    grant_effects::{row, seed},
    lookup::{grant, planes},
    *,
};
use crate::ability_catalog::service_fixture::calls::{invoke, reply};
use crate::ability_catalog::service_fixture::{Home, Loaded};
use crate::ability_grants::{GuardRefusal, InvocationGuard};

const AGENT: &str = "agent";
const REVOKED: &str = "ability_version_revoked";

struct Offline;

impl CatalogOpener for Offline {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(async { Err(CallError::Transport) })
    }
}

pub(in crate::ability_catalog) async fn assert_offline_refusal(install: &Loaded) {
    install.set_host_reviewed(true);
    let mut planes = planes(install);
    Arc::get_mut(planes.catalog.as_mut().unwrap())
        .unwrap()
        .opener = Arc::new(Offline);
    let before = install.grants.snapshot(AGENT, ROOT).unwrap();
    let entry = &install.applied_snapshot().packages[ROOT];
    let loads = install.copies.applied_loads.load(Relaxed);
    assert_eq!(
        reply(&invoke(&planes, ROOT, true).await)["outcome"],
        REVOKED
    );
    assert_eq!(
        grant(&planes, "new-agent", ROOT, &entry.reach_digest).await["outcome"],
        REVOKED
    );
    assert_eq!(install.copies.applied_loads.load(Relaxed), loads);
    assert_eq!(install.grants.snapshot(AGENT, ROOT).unwrap(), before);
    assert!(install
        .grants
        .snapshot("new-agent", ROOT)
        .unwrap()
        .row
        .is_none());
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert!(install.reports.queued().is_empty());
}

#[tokio::test]
async fn degraded_and_ready_blocked_keeps_the_applied_copy_and_grants_without_notices() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    // The Entorhinal catalog-install-target-v1/status.json capture uses a skill.
    // Substitute a real ability pin while leaving both generations and the ack refusal intact.
    let fixture: Value =
        serde_json::from_str(include_str!("catalog-install-target-status.json")).unwrap();
    let mut status = fixture["degraded_and_ready_blocked"]["result"].clone();
    let affected = status["active"]["error"]["name"].clone();
    for path in ["/active", "/ready/0"] {
        let generation = status.pointer_mut(path).unwrap();
        for entry in generation["closure"].as_array_mut().unwrap() {
            if entry["name"] == affected {
                *entry = pin.clone();
            }
        }
        for entry in generation["pinned_status"].as_array_mut().unwrap() {
            if entry["name"] == affected {
                entry["name"] = pin["name"].clone();
            }
        }
    }
    status["active"]["error"]["name"] = pin["name"].clone();
    for entry in status["locked"].as_array_mut().unwrap() {
        if entry["name"] == affected {
            *entry = json!({"name": pin["name"], "incarnation": pin["incarnation"]});
        }
    }
    let mut available = status.clone();
    available["ready"] = json!([]);
    available["active"]["state"] = json!("active");
    let active = available["active"].as_object_mut().unwrap();
    active.remove("error");
    active.remove("pinned_status");
    run(&install, &Route::new(available, vec![bytes]), "install")
        .await
        .unwrap();
    for agent in [AGENT, "other"] {
        seed(&install, row(&install, agent).0);
    }
    let old_grants = fs::read(home.grant_document()).unwrap();
    let old_copy = fs::read(home.copy(&pin).join("module.wasm")).unwrap();
    let mut expected = (*install.applied_snapshot()).clone();
    expected.packages.get_mut(ROOT).unwrap().revoked = true;

    let mut route = Route::new(status, vec![]);
    route.ack = Err(CallError::Refused(
        fixture["ack_blocked"]["error"]["code"]
            .as_str()
            .unwrap()
            .into(),
        None,
    ));
    let records = home.records();
    let expected_at_ack = expected.clone();
    route.before_ack = Some(Arc::new(move || {
        let (applied, pending) = records.load().unwrap();
        assert_eq!(
            applied, expected_at_ack,
            "the pin must be marked durably before the ack"
        );
        assert_eq!(
            pending.unwrap().target.generation_id.as_deref(),
            Some("generation:blocked")
        );
    }));
    assert_eq!(
        run(&install, &route, "status").await.unwrap_err().code,
        BLOCKED
    );
    assert_eq!(route.methods(), [INSTALL, ACK]);
    assert_eq!(
        route.calls.lock().unwrap()[1].1,
        fixture["ack_blocked"]["request"]["params"]
    );
    assert_eq!(*install.applied_snapshot(), expected);
    assert_eq!(fs::read(home.grant_document()).unwrap(), old_grants);
    assert_eq!(
        fs::read(home.copy(&pin).join("module.wasm")).unwrap(),
        old_copy
    );
    assert_no_pending(&home);
    assert_offline_refusal(&install).await;
}

#[tokio::test]
async fn degraded_tombstone_survives_an_active_without_status_and_a_locked_only_offline_restart() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    let pins = std::slice::from_ref(&pin);
    run(&install, &active(1, "old", pins, vec![bytes]), "install")
        .await
        .unwrap();
    seed(&install, row(&install, AGENT).0);
    let grants = fs::read(home.grant_document()).unwrap();
    let mut degraded = generation("old", "degraded", pins);
    degraded["error"] = json!({"code":"pinned_tombstoned", "name":ROOT, "version":"1.0.0"});
    let degraded = Route::new(view(1, degraded, vec![], pins), vec![]);
    run(&install, &degraded, "status").await.unwrap();
    assert_eq!(degraded.methods(), [INSTALL]);
    let available = active(2, "new-generation-same-pin", pins, vec![]);
    run(&install, &available, "available").await.unwrap();
    assert_eq!(available.methods(), [INSTALL]);
    let locked = Route::new(view(3, Value::Null, vec![], pins), vec![]);
    run(&install, &locked, "locked").await.unwrap();
    assert_eq!(locked.methods(), [INSTALL]);
    assert!(install.events.drain_queued_access_changes().is_empty());
    drop(install);

    let restarted = home.load();
    let applied = restarted.applied_snapshot();
    assert_eq!(applied.revision, 3);
    assert!(applied.generation_id.is_none());
    assert_eq!(applied.packages[ROOT].incarnation, "inc");
    assert!(home.copy(&pin).is_dir());
    assert_eq!(fs::read(home.grant_document()).unwrap(), grants);
    assert_offline_refusal(&restarted).await;
}

#[tokio::test]
async fn terminal_mark_refuses_offline_use_even_when_the_applied_write_fails() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    let pins = std::slice::from_ref(&pin);
    run(&install, &active(1, "old", pins, vec![bytes]), "install")
        .await
        .unwrap();
    seed(&install, row(&install, AGENT).0);

    let applied = home.file(APPLIED_FILE);
    let saved = home.file("saved-applied.json");
    fs::rename(&applied, &saved).unwrap();
    fs::create_dir(&applied).unwrap();
    let mut status = active(1, "old", pins, vec![]);
    status.generation["active"]["pinned_status"] =
        json!([{"state":"revoked","name":ROOT,"version":"1.0.0"}]);
    let failed = FAILED_COUNT.load(Relaxed);
    assert_eq!(
        run(&install, &status, "status").await.unwrap_err().code,
        UNAVAILABLE
    );
    assert!(FAILED_COUNT.load(Relaxed) > failed);
    assert_offline_refusal(&install).await;

    fs::remove_dir(&applied).unwrap();
    fs::rename(&saved, &applied).unwrap();
    run(&install, &active(1, "old", pins, vec![]), "recovered")
        .await
        .unwrap();
    assert_offline_refusal(&home.load()).await;
}

#[tokio::test]
async fn tombstone_invalidates_running_and_not_yet_bound_guards_without_changing_rows() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    let pins = std::slice::from_ref(&pin);
    run(&install, &active(1, "old", pins, vec![bytes]), "install")
        .await
        .unwrap();
    let (first, version) = row(&install, AGENT);
    seed(&install, first);
    seed(&install, row(&install, "other").0);
    let stored = fs::read(home.grant_document()).unwrap();
    drop(install);

    let install = home.load();
    let bind = |snapshot: &crate::ability_grants::Snapshot| {
        InvocationGuard::bind(
            &install.grants,
            snapshot.row.as_ref().unwrap(),
            snapshot.stamp,
            version.clone(),
            None,
            None,
        )
        .unwrap()
    };
    let guard = bind(&install.grants.snapshot(AGENT, ROOT).unwrap());
    let awaiting_bind = install.grants.snapshot("other", ROOT).unwrap();
    let waiter = guard.wait_for_refusal();
    tokio::pin!(waiter);
    std::future::poll_fn(|cx| {
        assert!(std::future::Future::poll(waiter.as_mut(), cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;

    let mut status = active(1, "old", pins, vec![]);
    status.generation["active"]["pinned_status"] =
        json!([{"state":"tombstoned","name":ROOT,"version":"1.0.0"}]);
    run(&install, &status, "status").await.unwrap();
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
    assert_eq!(
        bind(&awaiting_bind).check(),
        Err(GuardRefusal::GrantChanged)
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(30), waiter)
            .await
            .unwrap(),
        GuardRefusal::GrantChanged
    );
    assert_eq!(fs::read(home.grant_document()).unwrap(), stored);
}

#[tokio::test]
async fn status_marks_at_the_applied_revision_even_with_a_newer_unresolved_ack() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    let pins = std::slice::from_ref(&pin);
    run(&install, &active(1, "old", pins, vec![bytes]), "install")
        .await
        .unwrap();
    seed(&install, row(&install, AGENT).0);
    let mut replacement = Route::new(
        view(2, Value::Null, vec![generation("next", "ready", &[])], pins),
        vec![],
    );
    replacement.ack = Err(CallError::Transport);
    assert_eq!(
        run(&install, &replacement, "replacement")
            .await
            .unwrap_err()
            .code,
        UNAVAILABLE
    );
    let pending = fs::read(home.file(PENDING_FILE)).unwrap();

    let mut status = active(1, "old", pins, vec![]);
    status.generation["active"]["pinned_status"] =
        json!([{"state":"tombstoned","name":ROOT,"version":"1.0.0"}]);
    run(&install, &status, "status").await.unwrap();
    assert_eq!(status.methods(), [INSTALL]);
    assert_eq!(fs::read(home.file(PENDING_FILE)).unwrap(), pending);
    assert!(install.events.drain_queued_access_changes().is_empty());
    drop(install);

    let restarted = home.load();
    assert!(restarted
        .grants
        .snapshot(AGENT, ROOT)
        .unwrap()
        .row
        .is_some());
    assert_offline_refusal(&restarted).await;
}

#[tokio::test]
async fn withdrawn_stale_and_other_version_rows_do_not_revoke_a_pin() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = packages(ROOT, "1.0.0", "inc", true);
    let pins = std::slice::from_ref(&pin);
    run(&install, &active(1, "old", pins, vec![bytes]), "install")
        .await
        .unwrap();
    let before = install.applied_snapshot();
    let mut status = active(1, "old", pins, vec![]);
    status.generation["active"]["pinned_status"] = json!([
        {"state":"withdrawn", "name":ROOT, "version":"1.0.0"},
        {"state":"revoked", "name":ROOT, "version":"1.0.0", "stale_since_ms":0},
        {"state":"tombstoned", "name":ROOT, "version":"1.0.0", "stale_since_ms":150},
        {"state":"revoked", "name":ROOT, "version":"0.9.0"}
    ]);
    run(&install, &status, "status").await.unwrap();
    assert_eq!(status.methods(), [INSTALL]);
    assert_eq!(install.applied_snapshot(), before);
    assert_eq!(home.records().load().unwrap().0, *before);
}

#[tokio::test]
async fn a_fixed_version_replaces_the_mark_and_narrows_the_grant() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let mut broad = calendar_fixture();
    broad.ability["reach"]["sites"] = json!(["https://example.com"]);
    let (old, pin) = publish_fixture(broad, ROOT, "1.0.0", "inc", true);
    let mut revoked = active(1, "old", std::slice::from_ref(&pin), vec![old]);
    revoked.generation["active"]["pinned_status"] =
        json!([{"state":"revoked","name":ROOT,"version":"1.0.0"}]);
    run(&install, &revoked, "install").await.unwrap();
    seed(&install, row(&install, AGENT).0);
    let before = install.grants.snapshot(AGENT, ROOT).unwrap();
    assert_eq!(before.row.unwrap().picks.sites, ["https://example.com"]);
    assert!(install.applied_snapshot().packages[ROOT].revoked);

    let (fixed, fixed_pin) = publish_fixture(calendar_fixture(), ROOT, "2.0.0", "inc", true);
    let replacement = next(2, std::slice::from_ref(&fixed_pin), vec![fixed]);
    run(&install, &replacement, "fixed").await.unwrap();
    assert_eq!(replacement.methods().last(), Some(&ACK));
    let selected = install.select(ROOT).unwrap().unwrap();
    assert_eq!(selected.identity.version, "2.0.0");
    assert_eq!(selected.identity.incarnation, "inc");
    let after = install.grants.snapshot(AGENT, ROOT).unwrap();
    let narrowed = after.row.unwrap();
    assert_ne!(before.stamp, after.stamp);
    assert!(narrowed.reach.sites.is_empty() && narrowed.picks.sites.is_empty());
    assert_eq!(narrowed.picks.stores["cap/calendar.read@1"], ["picked"]);
    assert_eq!(
        narrowed.reach_digest,
        install.applied_snapshot().packages[ROOT].reach_digest
    );
    assert!(!home.copy(&pin).exists());
    assert!(home.copy(&fixed_pin).is_dir());
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert!(install.reports.queued().is_empty());
}
