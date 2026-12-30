use super::{
    fixture_io::catalog_io,
    grant_effects::{row, seed},
    *,
};
use crate::ability_grants::{GuardRefusal, InvocationGuard};

fn selectable(name: &str, version: &str, incarnation: &str) -> (Published, Value) {
    publish_fixture(calendar_fixture(), name, version, incarnation, true)
}

fn selected(install: &Reconciler, name: &str) -> CatalogIdentity {
    let _serving = install.serving().unwrap();
    let selected = install.select(name).unwrap().unwrap();
    install.verify_offer(&selected.identity).unwrap();
    selected.identity
}

fn assert_changed(install: &Reconciler, identity: &CatalogIdentity) {
    let _serving = install.serving().unwrap();
    let Err(error) = install.select(&identity.name) else {
        panic!("{} should not be selectable", identity.name);
    };
    assert_eq!(error.code(), "ability_changed");
    assert_eq!(
        install.verify_offer(identity).unwrap_err().code(),
        "ability_changed"
    );
}

#[tokio::test]
async fn an_empty_catalog_stops_use_but_waits_a_minute_on_the_same_route_to_remove() {
    const BUILTIN: &str = "@cortexkit/ability-calendar";
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (bytes, pin) = selectable(ROOT, "1.0.0", "root");
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&pin), vec![bytes]),
        "install",
    )
    .await
    .unwrap();
    let identity = selected(&install, ROOT);
    // A package from before this name was built in can still appear in the
    // stored catalog, but its retirement must not interrupt the built-in ability.
    let mut shadowed = (*install.applied_snapshot()).clone();
    let old_builtin = shadowed.packages[ROOT].clone();
    shadowed.packages.insert(BUILTIN.into(), old_builtin);
    install.publish(shadowed).unwrap();
    let (grant, version) = row(&install, "agent");
    let mut builtin_grant = grant.clone();
    builtin_grant.ability = BUILTIN.into();
    seed(&install, builtin_grant);
    let builtin_stamp = || install.grants.snapshot("agent", BUILTIN).unwrap().stamp;
    let before = builtin_stamp();
    seed(&install, grant);
    let snapshot = install.grants.snapshot("agent", ROOT).unwrap();
    let guard = InvocationGuard::bind(
        &install.grants,
        snapshot.row.as_ref().unwrap(),
        snapshot.stamp,
        version,
        None,
        None,
    )
    .unwrap();

    let empty = Route::new(view(2, Value::Null, vec![], &[]), vec![]);
    let other_route = Route::new(view(2, Value::Null, vec![], &[]), vec![]);
    run(&install, &empty, "empty").await.unwrap();
    assert!(install.installed(ROOT));
    assert!(home.copy(&pin).is_dir());
    assert!(install
        .grants
        .snapshot("agent", ROOT)
        .unwrap()
        .row
        .is_some());
    assert!(matches!(
        install.select(ROOT),
        Err(SelectionError::Checking)
    ));
    assert!(matches!(
        install.verify_offer(&identity),
        Err(SelectionError::Checking)
    ));
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
    assert_eq!(builtin_stamp(), before);

    tokio::time::pause();
    tokio::time::advance(EMPTY_CONFIRMATION_DELAY - Duration::from_secs(1)).await;
    tokio::time::resume();
    run(&install, &other_route, "early").await.unwrap();
    assert!(install.installed(ROOT));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    run(&install, &other_route, "confirmed").await.unwrap();
    assert_eq!(empty.methods(), [INSTALL; 3]);
    assert!(other_route.methods().is_empty());
    assert!(!install.installed(ROOT));
    assert!(!home.copy(&pin).exists());
    assert_eq!(builtin_stamp(), before);
    assert!(install
        .grants
        .snapshot("agent", ROOT)
        .unwrap()
        .row
        .is_none());
    assert_no_pending(&home);
}

#[tokio::test]
async fn a_missing_active_member_is_not_confirmation_of_an_empty_catalog() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (bytes, pin) = selectable(ROOT, "1.0.0", "root");
    run(&install, &active(1, "old", &[pin], vec![bytes]), "install")
        .await
        .unwrap();
    let agents = ["agent", "other"];
    for agent in agents {
        seed(&install, row(&install, agent).0);
    }
    install.events.drain_queued_access_changes();

    // The catalog sends an explicit null when nothing is active. Repeating
    // an incomplete answer after the usual delay must not make it complete.
    let mut reply = view(2, Value::Null, vec![], &[]);
    assert_eq!(
        reply.as_object_mut().unwrap().remove("active"),
        Some(Value::Null)
    );
    let incomplete = Route::new(reply, vec![]);
    let first = run(&install, &incomplete, "first").await;
    tokio::time::pause();
    tokio::time::advance(EMPTY_CONFIRMATION_DELAY + Duration::from_secs(1)).await;
    tokio::time::resume();
    let second = run(&install, &incomplete, "again").await;
    assert_eq!(incomplete.methods(), [INSTALL, INSTALL]);
    assert_eq!(first.unwrap_err().code, MALFORMED);
    assert_eq!(second.unwrap_err().code, MALFORMED);
    assert!(install.installed(ROOT));
    for agent in agents {
        let saved = install.grants.snapshot(agent, ROOT).unwrap().row;
        assert!(saved.is_some(), "{agent}");
    }
    assert!(install.events.drain_queued_access_changes().is_empty());
}

#[tokio::test]
async fn a_nonempty_catalog_restores_use_even_when_its_update_cannot_be_applied() {
    for stale in [false, true] {
        let home = Home::new();
        let install = home.load();
        install.set_host_reviewed(true);
        let (old, pin) = selectable(ROOT, "1.0.0", "root");
        let pins = std::slice::from_ref(&pin);
        run(&install, &active(10, "old", pins, vec![old]), "install")
            .await
            .unwrap();
        let identity = selected(&install, ROOT);
        let mut empty = Route::new(view(11, Value::Null, vec![], &[]), vec![]);
        // Feed both readings on the same reconciliation state, as when the
        // catalog on the open route corrects its empty reply.
        {
            let mut state = install.reconcile_lock.lock().await;
            install
                .reconcile_once(
                    &mut state,
                    &mut empty,
                    None,
                    Instant::now() + Duration::from_secs(10),
                )
                .await
                .unwrap();
        }
        assert!(matches!(
            install.select(ROOT),
            Err(SelectionError::Checking)
        ));

        let corrected = if stale {
            active(9, "old", pins, vec![])
        } else {
            let (mut damaged, pin) = selectable(ROOT, "2.0.0", "root");
            let ready = generation("next", "ready", &[pin]);
            damaged.archive[0] ^= 1;
            Route::new(
                view(12, generation("old", "active", pins), vec![ready], pins),
                vec![damaged],
            )
        };
        let result = run(&install, &corrected, "corrected").await;
        assert_eq!(result.is_ok(), stale);
        assert_eq!(selected(&install, ROOT), identity);
    }
}

#[tokio::test]
async fn lost_ack_and_restart_refuse_staged_removals_and_updates_only() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (old, root) = selectable(ROOT, "1.0.0", "root");
    let (removed, dep) = selectable(DEP, "1.0.0", "dep");
    let kept_name = "@acme/ability-kept";
    let (kept, kept_pin) = selectable(kept_name, "1.0.0", "kept");
    let pins = [root, dep, kept_pin.clone()];
    run(
        &install,
        &active(1, "old", &pins, vec![old, removed, kept]),
        "old",
    )
    .await
    .unwrap();
    let updating = selected(&install, ROOT);
    let removing = selected(&install, DEP);
    let kept = selected(&install, kept_name);

    let (new, updated) = selectable(ROOT, "2.0.0", "root");
    let ready = generation("next", "ready", &[updated, kept_pin]);
    // Keep the old selection locked so this test isolates a staged closure change.
    let mut lost = Route::new(
        view(2, generation("old", "active", &pins), vec![ready], &pins),
        vec![new],
    );
    lost.ack = Err(CallError::Transport);
    assert_eq!(
        run(&install, &lost, "lost").await.unwrap_err().code,
        UNAVAILABLE
    );
    for candidate in [&install, &home.load()] {
        candidate.set_host_reviewed(true);
        assert_changed(candidate, &updating);
        assert_changed(candidate, &removing);
        assert_eq!(selected(candidate, kept_name), kept);
    }
    run(&install, &active(3, "old", &pins, vec![]), "discarded")
        .await
        .unwrap();
    assert_eq!(selected(&install, ROOT), updating);
    assert_eq!(selected(&install, DEP), removing);
    assert_no_pending(&home);
}

#[tokio::test]
async fn lock_loss_refuses_running_and_new_use_even_when_ready_is_blocked() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (bytes, pin) = selectable(ROOT, "1.0.0", "root");
    let pins = std::slice::from_ref(&pin);
    run(&install, &active(10, "old", pins, vec![bytes]), "install")
        .await
        .unwrap();
    let identity = selected(&install, ROOT);
    let (grant, version) = row(&install, "agent");
    seed(&install, grant);
    let snapshot = install.grants.snapshot("agent", ROOT).unwrap();
    let guard = InvocationGuard::bind(
        &install.grants,
        snapshot.row.as_ref().unwrap(),
        snapshot.stamp,
        version,
        None,
        None,
    )
    .unwrap();
    let old_grants = fs::read(home.grant_document()).unwrap();

    let mut blocked = next(11, &[], vec![]);
    blocked.generation["active"] = generation("old", "active", pins);
    blocked.ack = Err(CallError::Refused(BLOCKED.into(), None));
    assert_eq!(
        run(&install, &blocked, "blocked").await.unwrap_err().code,
        BLOCKED
    );
    assert_no_pending(&home);
    assert_changed(&install, &identity);
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
    assert_eq!(fs::read(home.grant_document()).unwrap(), old_grants);
    assert!(home.copy(&pin).is_dir());
    assert!(install.events.drain_queued_access_changes().is_empty());
    let restarted = home.load();
    restarted.set_host_reviewed(true);
    assert_changed(&restarted, &identity);
    run(&restarted, &active(11, "old", pins, vec![]), "restored")
        .await
        .unwrap();
    assert_eq!(selected(&restarted, ROOT), identity);
    assert!(!home.records().load().unwrap().0.packages[ROOT].unlocked);
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
}

#[tokio::test]
async fn an_older_lock_list_does_not_stop_use() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (bytes, pin) = selectable(ROOT, "1.0.0", "root");
    let pins = std::slice::from_ref(&pin);
    run(&install, &active(10, "old", pins, vec![bytes]), "install")
        .await
        .unwrap();
    let identity = selected(&install, ROOT);
    let stale = Route::new(
        view(9, generation("old", "active", pins), vec![], &[]),
        vec![],
    );
    run(&install, &stale, "delayed").await.unwrap();
    assert_eq!(selected(&install, ROOT), identity);
    assert!(!home.records().load().unwrap().0.packages[ROOT].unlocked);
}

#[tokio::test]
async fn active_closure_cannot_start_a_pin_from_an_unlocked_incarnation() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (bytes, old) = selectable(ROOT, "1.0.0", "removed");
    let (_, replacement) = selectable(ROOT, "1.0.0", "replacement");
    let read = Route::new(
        view(
            1,
            generation("old", "active", &[old]),
            vec![],
            &[replacement],
        ),
        vec![bytes],
    );
    run(&install, &read, "install").await.unwrap();
    assert_changed(
        &install,
        &CatalogIdentity {
            name: ROOT.into(),
            version: "1.0.0".into(),
            incarnation: "removed".into(),
        },
    );
}

#[tokio::test]
async fn reset_to_lower_revision_drops_old_set_and_applies_new_ready_generation() {
    let home = Home::new();
    let install = home.load();
    install.set_host_reviewed(true);
    let (bytes, old) = selectable(ROOT, "1.0.0", "old-store");
    catalog_io!(run(
        &install,
        &active(20, "old", std::slice::from_ref(&old), vec![bytes]),
        "old",
    ))
    .await
    .unwrap();
    let identity = selected(&install, ROOT);
    seed(&install, row(&install, "agent").0);

    let (replacement, pin) = selectable(DEP, "1.0.0", "new-store");
    let reset = next(1, &[pin], vec![replacement]);
    catalog_io!(run(&install, &reset, "reset")).await.unwrap();
    assert_eq!(selected(&install, DEP).incarnation, "new-store");
    assert!(install.select(ROOT).unwrap().is_none());
    assert_eq!(
        install.verify_offer(&identity).unwrap_err().code(),
        "ability_changed"
    );
    assert!(install
        .grants
        .snapshot("agent", ROOT)
        .unwrap()
        .row
        .is_none());
    assert!(!home.copy(&old).exists());
    assert_eq!(install.applied_snapshot().revision, 1);
    assert_eq!(reset.methods().last(), Some(&ACK));
    assert_no_pending(&home);
}

#[tokio::test]
async fn applied_record_without_unlocked_mark_round_trips_byte_identically() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = packages(ROOT, "1.0.0", "root", true);
    run(&install, &active(1, "old", &[pin], vec![bytes]), "install")
        .await
        .unwrap();
    let path = home.file(APPLIED_FILE);
    let before = fs::read(&path).unwrap();
    let document: Value = serde_json::from_slice(&before).unwrap();
    let entry = document["record"]["packages"][ROOT].as_object().unwrap();
    assert!(!entry.contains_key("unlocked"));
    let (read, _) = home.records().load().unwrap();
    assert!(!read.packages[ROOT].unlocked);
    home.records().write_applied(&read).unwrap();
    assert_eq!(fs::read(path).unwrap(), before);
}
