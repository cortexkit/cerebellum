use super::*;
use crate::ability_runtime::{bridge::AFTER_BLOCK_REPLY, test_guest::scripted};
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
        planes.launch_service = Some(Arc::new(launcher.clone()));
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
                    cancel.handle.clone(),
                    Invocation {
                        planes: &planes,
                        facts: &facts,
                        terminal,
                        guard,
                        cancel: Some(cancel.handle.clone()),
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
        assert!(!cancel.handle.is_cancelled());
    }
}

#[tokio::test]
async fn successful_guest_output_is_withheld_after_the_last_block_loses_its_grant() {
    let mut planes = planes();
    let launcher = Arc::new(Launcher::default());
    planes.launch_service = Some(Arc::new(launcher.clone()));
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
                cancel.handle.clone(),
                Invocation {
                    planes: &planes,
                    facts: &facts,
                    terminal: Arc::new(TerminalArbiter::new(request())),
                    guard,
                    cancel: Some(cancel.handle.clone()),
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

#[tokio::test]
async fn revoked_ability_cannot_resume_navigation_from_a_site_card() {
    use crate::cingulate_client::{wire::CONSENT_AWAIT, Reply};

    let consent = crate::tests::ScriptedConsent::new();
    let (planes, launcher) = consent_planes(&consent, true);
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
            .send(json!({"elicitation_id":"revoke-site","state":"answered",
            "answered_choice_id":"allow_30m"}))
            .unwrap();
    };
    let call = crate::call_context::ROUTE_GUARD.scope(
        Arc::new(planes.health.enter_request()),
        crate::grant_enforcement::scope(
            cancel.handle.clone(),
            Invocation {
                planes: &planes,
                facts: &facts,
                terminal,
                guard,
                cancel: Some(cancel.handle.clone()),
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
    assert_eq!(progress.host_calls, 1);
    assert!(launcher.navigations.lock().unwrap().is_empty());
    assert_eq!(launcher.closed.lock().unwrap().len(), 1);
    assert!(!cancel.handle.is_cancelled());
}
