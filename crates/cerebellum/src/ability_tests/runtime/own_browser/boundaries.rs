use super::*;
use crate::{ability_grants::GuardRefusal, terminal_arbiter::TerminalCause};
use cerebellum_ability_service::for_tests::runtime::{
    bridge::AFTER_BLOCK_REPLY, test_guest::scripted,
};
use cortexkit_test_support::ScratchDir;
use tokio::sync::oneshot;

const AGENT: &str = "fixture-ability-agent";
const ABILITY: &str = "@fixture/read-test";

#[derive(Clone, Copy)]
enum Change {
    Revoke,
    Regrant,
    Unreadable,
}

#[tokio::test]
async fn every_guest_block_checks_the_original_grant_before_dispatch() {
    for (change, expected) in [
        (Change::Revoke, "ability_grant_required"),
        (Change::Regrant, "ability_grant_required"),
        (Change::Unreadable, "ability_grants_unavailable"),
    ] {
        let home = ScratchDir::new("packaged-block-grant-change");
        let mut planes = planes();
        let launcher = Arc::new(Launcher::default());
        planes.launch_service = Some(Arc::new(SharedLauncher(launcher.clone())));
        let facts = attended_facts();
        planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
        let store = Arc::new(AbilityGrants::at_data_home(
            home.path(),
            Some("fixture".into()),
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        let guard = bind_site_guard(&store, Some(deadline));
        let cancel = planes.cancellations.register(REQUEST);
        let terminal = Arc::new(TerminalArbiter::new(request()));
        let mut progress = Progress::default();
        let path = home
            .path()
            .join("cortexkit/cerebellum/journal/ability-grants.json");
        let changed = Arc::new(AtomicUsize::new(0));
        let after_reply = {
            let changed = changed.clone();
            Box::new(move || {
                assert_eq!(changed.fetch_add(1, Ordering::SeqCst), 0);
                if matches!(change, Change::Unreadable) {
                    // A directory in the file's place fails even for privileged test users.
                    std::fs::remove_file(&path).unwrap();
                    std::fs::create_dir(&path).unwrap();
                } else {
                    let row = store.snapshot(AGENT, ABILITY).unwrap().row.unwrap();
                    assert!(store.revoke(AGENT, ABILITY).unwrap().unwrap().row_removed);
                    if matches!(change, Change::Regrant) {
                        store
                            .compare_and_write(row, store.snapshot(AGENT, ABILITY).unwrap().stamp)
                            .unwrap()
                            .unwrap();
                    }
                }
            })
        };
        let result = AFTER_BLOCK_REPLY
            .scope(
                after_reply,
                crate::grant_enforcement::scope(
                    cancel.handle().clone(),
                    Invocation {
                        services: planes.ability_invocation(),
                        facts: &facts,
                        terminal,
                        guard,
                        cancel: Some(cancel.handle().clone()),
                        deadline,
                        request: REQUEST,
                        acts: false,
                    }
                    .run(
                        scripted(&[
                            ("browser", navigate(ORIGIN, 1)),
                            ("browser", navigate("https://example.com/second", 1)),
                        ]),
                        "echo".into(),
                        json!({}),
                        &mut progress,
                    ),
                ),
            )
            .await;
        let Err(Failure::Reply(mut reply)) = result else {
            panic!("expected a grant refusal, got {result:?}");
        };
        progress.annotate_failure(&mut reply);
        assert_eq!(reply["outcome"], expected, "{reply}");
        assert_eq!(
            reply["ability_progress"],
            json!({"host_calls":2,"acted":false})
        );
        assert_eq!(changed.load(Ordering::SeqCst), 1);
        assert_eq!(launcher.navigations.lock().unwrap().len(), 1);
        assert!(!cancel.handle().is_cancelled());
    }
}

#[tokio::test]
async fn successful_guest_output_is_withheld_after_the_last_block_loses_its_grant() {
    let mut planes = planes();
    let launcher = Arc::new(Launcher::default());
    planes.launch_service = Some(Arc::new(SharedLauncher(launcher.clone())));
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let (guard, store) = guard_with_store();
    let cancel = planes.cancellations.register(REQUEST);
    let mut progress = Progress::default();
    let result = AFTER_BLOCK_REPLY
        .scope(
            Box::new(move || {
                assert!(store.revoke(AGENT, ABILITY).unwrap().unwrap().row_removed);
            }),
            crate::grant_enforcement::scope(
                cancel.handle().clone(),
                Invocation {
                    services: planes.ability_invocation(),
                    facts: &facts,
                    terminal: Arc::new(TerminalArbiter::new(request())),
                    guard,
                    cancel: Some(cancel.handle().clone()),
                    deadline: Instant::now() + Duration::from_secs(5),
                    request: REQUEST,
                    acts: false,
                }
                .run(
                    scripted(&[("browser", navigate(ORIGIN, 1))]),
                    "echo".into(),
                    json!({}),
                    &mut progress,
                ),
            ),
        )
        .await;
    let Err(Failure::Reply(mut reply)) = result else {
        panic!("expected a grant refusal instead of the guest output, got {result:?}");
    };
    progress.annotate_failure(&mut reply);
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert_eq!(
        reply["ability_progress"],
        json!({"host_calls":1,"acted":false})
    );
    assert_eq!(launcher.navigations.lock().unwrap().len(), 1);
}

async fn stop_after_aborted_navigation(cause: TerminalCause, reason: &str) {
    let mut planes = planes();
    let navigation_gate = Arc::new(Semaphore::new(0));
    let launcher = Arc::new(Launcher {
        navigation_gate: Some(navigation_gate.clone()),
        ..Launcher::default()
    });
    planes.launch_service = Some(Arc::new(SharedLauncher(launcher.clone())));
    let terminal = Arc::new(TerminalArbiter::new(request()));
    let mut facts = attended_facts();
    facts.identity.witness = terminal.witness.clone();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    let store = Arc::new(AbilityGrants::in_memory());
    let guard = bind_site_guard(&store, Some(deadline));
    let cancellation = planes.cancellations.register(REQUEST);
    let cancel = cancellation.handle().clone();
    let (writer, mut replies) = tokio::sync::mpsc::channel(4);
    let (_proxy, worker_rx) = tokio::sync::mpsc::channel(4);
    let worker_planes = planes.clone();
    let worker_terminal = terminal.clone();
    let worker_guard = guard.clone();
    let worker_launcher = launcher.clone();
    let worker = async move {
        worker_terminal.register_packaged_invocation();
        let mut progress = Progress::default();
        let result = crate::grant_enforcement::scope(
            cancel.clone(),
            Invocation {
                services: worker_planes.ability_invocation(),
                facts: &facts,
                terminal: worker_terminal.clone(),
                guard: worker_guard,
                cancel: Some(cancel.clone()),
                deadline,
                request: REQUEST,
                acts: true,
            }
            .run(
                BROWSER_GUEST.to_vec(),
                "echo".into(),
                navigate(ORIGIN, 1),
                &mut progress,
            ),
        )
        .await;
        assert!(
            matches!(result, Err(Failure::Reply(ref reply)) if reply["outcome"] == "ability_grant_required"),
            "{result:?}"
        );
        assert_eq!(progress.host_calls(), 1);
        assert!(!progress.acted());
        assert_eq!(worker_launcher.closed.lock().unwrap().len(), 1);
        // The bridge has joined the worker and closed the browser. Choose the
        // outer stop now, before the grant-refusal reply can win.
        if matches!(cause, TerminalCause::Cancelled) {
            cancel.cancel();
        } else {
            assert!(worker_terminal.stop(cause));
        }
        Ok(())
    };
    let route = crate::terminal_arbiter::run_arbitrated_route(
        worker,
        worker_rx,
        writer,
        planes.clone(),
        cancellation,
        Arc::new(planes.health.enter_request()),
        terminal,
        deadline,
        deadline + Duration::from_secs(10),
    );
    let revoke = async {
        let aborted = tokio::time::timeout(Duration::from_secs(5), async {
            launcher.navigating.notified().await;
            assert!(store.revoke(AGENT, ABILITY).unwrap().unwrap().row_removed);
            // While the driver is parked, only the bridge can end the guard
            // for the changed grant and abort the waiting guest slot.
            while guard.check() != Err(GuardRefusal::Ended("ability_grant_required")) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        navigation_gate.add_permits(1);
        aborted.expect("the bridge must abort the slot before navigation returns");
    };
    tokio::join!(route, revoke);
    assert_eq!(launcher.navigations.lock().unwrap()[0].1, ORIGIN);
    let reply: Value = serde_json::from_slice(&replies.recv().await.unwrap().body).unwrap();
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
    assert_eq!(reply["detail"]["dispatched"], true, "{reply}");
    assert_eq!(reply["detail"]["reason"], reason, "{reply}");
}

#[tokio::test]
async fn cancel_keeps_dispatch_evidence_after_navigation_slot_is_aborted() {
    stop_after_aborted_navigation(TerminalCause::Cancelled, "cancelled").await;
}

#[tokio::test]
async fn deadline_keeps_dispatch_evidence_after_navigation_slot_is_aborted() {
    stop_after_aborted_navigation(TerminalCause::Deadline, "action_deadline_exceeded").await;
}

#[tokio::test]
async fn revoked_ability_cannot_resume_navigation_from_a_site_card() {
    let consent = crate::tests::ScriptedConsent::new();
    let (planes, launcher) = consent_planes(&consent);
    consent.raises("revoke-site");
    let (called, awaiting) = oneshot::channel();
    let (approve, reply) = oneshot::channel();
    consent
        .script
        .then(CONSENT_AWAIT, Reply::Controlled { called, reply });
    let facts = attended_facts();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let cancel = planes.cancellations.register(REQUEST);
    let deadline = Instant::now() + Duration::from_secs(5);
    let store = Arc::new(AbilityGrants::in_memory());
    let guard = bind_site_guard(&store, Some(deadline));
    let terminal = Arc::new(TerminalArbiter::new(request()));
    let mut progress = Progress::default();
    let change = async {
        tokio::time::timeout(Duration::from_secs(3), awaiting)
            .await
            .unwrap()
            .unwrap();
        store.revoke(AGENT, ABILITY).unwrap().unwrap();
        approve
            .send(accepted_website_answer(&planes, "revoke-site", "allow_30m"))
            .unwrap();
    };
    let call = crate::call_context::ROUTE_GUARD.scope(
        Arc::new(planes.health.enter_request()),
        crate::grant_enforcement::scope(
            cancel.handle().clone(),
            Invocation {
                services: planes.ability_invocation(),
                facts: &facts,
                terminal,
                guard,
                cancel: Some(cancel.handle().clone()),
                deadline,
                request: REQUEST,
                acts: false,
            }
            .run(
                BROWSER_GUEST.to_vec(),
                "echo".into(),
                navigate(ORIGIN, 3),
                &mut progress,
            ),
        ),
    );
    let (result, ()) = tokio::join!(call, change);
    assert!(
        matches!(result, Err(Failure::Reply(ref reply)) if reply["outcome"] == "ability_grant_required"),
        "{result:?}"
    );
    assert_eq!(progress.host_calls(), 1);
    assert!(launcher.navigations.lock().unwrap().is_empty());
    assert_eq!(launcher.closed.lock().unwrap().len(), 1);
    assert!(!cancel.handle().is_cancelled());
}
