use super::*;
use crate::ability_catalog::reconcile::tests::queued_report_incarnations;
use crate::ability_runtime::test_guest::scripted;
use cerebellum_ability_service::for_tests::runtime::bridge::AFTER_BLOCK_REPLY;

fn two_step_guest() -> Fixture {
    let mut fixture = calendar_fixture();
    fixture.ability["operations"][0]["output"] = json!({
        "type":"object", "properties":{"items":{"type":"array","items":{"type":"string"}}},
        "required":["items"], "additionalProperties":false,
    });
    let read = json!({"token":"cap/calendar.read@1","op":"calendars.list","args":{}});
    fixture.module = scripted(&[("store", read.clone()), ("store", read)]);
    fixture
}

fn guest_success() -> Value {
    json!({"ability":PACKAGE,"version":"2.0.0","action":ACTION,"result":{"items":[]}})
}

async fn make_grant_and_marker(rig: &Rig, expanded: Fixture) -> Value {
    rig.publish(calendar_fixture(), VERSION, "first", 1).await;
    for agent in [ALICE, BOB] {
        rig.turn_on(agent, PACKAGE).await;
    }
    let pin = rig.publish(expanded, "2.0.0", "first", 2).await;
    rig.turn_on(ALICE, PACKAGE).await;
    assert!(grant_store(&rig.install)
        .snapshot(ALICE, PACKAGE)
        .unwrap()
        .row
        .is_some());
    assert!(rig.install.withdrawn(BOB, PACKAGE).unwrap());
    rig.install.events.drain_queued_access_changes();
    pin
}

fn extended(mut fixture: Fixture) -> Fixture {
    fixture.ability["reach"]["sites"] = json!(["https://example.com"]);
    fixture
}

#[tokio::test]
async fn new_incarnation_drops_grants_and_markers_even_if_removal_was_missed() {
    let home = Home::new();
    let rig = Rig::new(&home);
    let pin = make_grant_and_marker(&rig, extended(calendar_fixture())).await;
    let mut replacement = pin.clone();
    replacement["incarnation"] = json!("second");
    run(
        &rig.install,
        &ready(3, &[replacement], vec![]),
        "new-incarnation",
    )
    .await
    .unwrap();
    assert_eq!(
        rig.install.applied_snapshot().packages[PACKAGE].incarnation,
        "second"
    );
    for agent in [ALICE, BOB] {
        assert_eq!(entry(&rig.list(agent).await, PACKAGE)["state"], "none");
        assert!(!rig.install.withdrawn(agent, PACKAGE).unwrap());
        assert_eq!(
            rig.use_package(agent, true).await["outcome"],
            "ability_grant_required"
        );
    }
    assert_eq!(
        rig.install.events.drain_queued_access_changes(),
        [json!({"agent_id":ALICE,"ability":PACKAGE,"state":"none"})]
    );
    assert!(queued_report_incarnations(&rig.install)
        .iter()
        .all(|incarnation| incarnation == "first"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removal_stops_the_next_guest_step_and_deletes_copy_after_call_then_reinstall_raises_card()
{
    remove_between_steps(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identical_reinstall_before_the_old_call_exits_keeps_the_shared_copy_for_offline_use() {
    remove_between_steps(true).await;
}

async fn remove_between_steps(reinstall_while_held: bool) {
    let home = Home::new();
    let rig = Rig::new(&home);
    let pin = make_grant_and_marker(&rig, extended(two_step_guest())).await;
    assert_eq!(rig.use_package(ALICE, true).await, guest_success());
    let mut replacement = pin.clone();
    replacement["incarnation"] = json!("second");
    let copy = home.copy(&pin);
    let steps = Arc::new(AtomicU64::new(0));
    let after_first = {
        let install = Arc::clone(&rig.install);
        let copy = copy.clone();
        let steps = Arc::clone(&steps);
        Box::new(move || {
            assert_eq!(
                steps.fetch_add(1, Relaxed),
                0,
                "second host reply must not be delivered"
            );
            // Hold the real invocation between its two host replies while the
            // reconciler commits on another worker. The invocation itself
            // holds the copy; the test does not hold a separate lease.
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    run(&install, &ready(3, &[], vec![]), "removed")
                        .await
                        .unwrap();
                    assert!(install.applied_snapshot().packages.is_empty());
                    assert!(
                        copy.is_dir(),
                        "the in-flight invocation still holds this copy"
                    );
                    if reinstall_while_held {
                        // This peer supplies no bytes; activation must reuse the held copy.
                        run(
                            &install,
                            &ready(4, std::slice::from_ref(&replacement), vec![]),
                            "reinstalled",
                        )
                        .await
                        .unwrap();
                        assert_eq!(
                            install.applied_snapshot().packages[PACKAGE].incarnation,
                            "second"
                        );
                    }
                })
            });
        })
    };

    let result = AFTER_BLOCK_REPLY
        .scope(after_first, rig.use_package(ALICE, true))
        .await;
    assert_eq!(steps.load(Relaxed), 1);
    assert_eq!(result["outcome"], "ability_grant_required", "{result}");
    assert_eq!(
        result["ability_progress"],
        json!({"host_calls":2,"acted":false})
    );
    assert_eq!(
        rig.install.events.drain_queued_access_changes(),
        [json!({"agent_id":ALICE,"ability":PACKAGE,"state":"none"})]
    );

    if reinstall_while_held {
        assert!(
            copy.is_dir(),
            "the new installation still refers to these bytes"
        );
    } else {
        assert!(!copy.exists(), "last retiring invocation has finished");
        let reinstalled = rig
            .publish(extended(two_step_guest()), "2.0.0", "second", 4)
            .await;
        assert_eq!(reinstalled["archive_sha256"], pin["archive_sha256"]);
    }
    for agent in [ALICE, BOB] {
        assert!(!rig.install.withdrawn(agent, PACKAGE).unwrap());
        assert_eq!(entry(&rig.list(agent).await, PACKAGE)["state"], "none");
    }
    assert_eq!(
        rig.approve_attended(BOB, "el_reinstalled", "2.0.0", "second")
            .await,
        guest_success()
    );
    drop(rig);

    let restarted = Rig::new(&home);
    assert_eq!(restarted.use_package(BOB, true).await, guest_success());
    assert_eq!(restarted.offline_attempts.load(Relaxed), 1);
}
