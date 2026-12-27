//! A takeover gesture whose first front only measured the restore: it goes on
//! in the same call, and everything that ends the call in between stops it.

use super::*;

const MEASURING: [&str; 2] = ["front:4242", "restore:100"];

/// A desk where the application takes a real front's time to come forward,
/// and no restore was measured since this process started.
async fn cold_fixture(takeover: bool) -> (Rig, String) {
    let (rig, image_id) = fixture_with_grants(takeover, true).await;
    {
        let mut screen = rig.screen.state();
        screen.measured_restore_ms = None;
        screen.front_delay_ms = Some(39);
    }
    let desk = rig.desk.clone();
    rig.screen.state().pointer.before_post = Some(support::DeskHook(Arc::new(move || {
        desk.state().topmost_window = Some(WINDOW);
    })));
    (rig, image_id)
}

fn when_restored(rig: &Rig, hook: impl Fn() + Send + Sync + 'static) {
    rig.screen.state().pointer.after_restore = Some(support::DeskHook(Arc::new(hook)));
}

fn click(image_id: &str) -> Value {
    json!({"image_id": image_id, "x": 10, "y": 20})
}

#[tokio::test]
async fn a_cold_click_and_a_cold_drag_are_carried_out_once_in_the_same_call() {
    for (action, posts) in [
        ("computer.takeover_click", vec!["down", "up"]),
        ("computer.takeover_drag", vec!["down", "move", "up"]),
    ] {
        let (rig, image_id) = cold_fixture(true).await;
        let arguments = if action == "computer.takeover_click" {
            click(&image_id)
        } else {
            json!({"image_id": image_id, "from": {"x": 10, "y": 20}, "to": {"x": 20, "y": 30}})
        };
        let reply = rig.call_under(&under_terminal(), action, arguments).await;
        assert_eq!(reply["outcome"], "completed", "{action}: {reply}");
        assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
        assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
        assert_eq!(
            rig.screen.log(),
            [&MEASURING[..], &["front:4242"], &posts, &["restore:100"]].concat(),
            "{action}"
        );
        assert_eq!(rig.screen.frontmost(), Some(PREVIOUS));
        assert!(!rig.lock.held());
        assert!(rig.plane.result_schema_findings().is_empty());
    }
}

/// The observer can no longer vouch for the time since the idle reading, so
/// there is no second front, and the reply says what the one front was for.
#[tokio::test]
async fn a_call_that_only_measured_says_so() {
    let (rig, image_id) = cold_fixture(true).await;
    let screen = rig.screen.clone();
    when_restored(&rig, move || {
        let mut screen = screen.state();
        screen.coverage_start_ms = screen.now;
    });
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.takeover_click",
            click(&image_id),
        )
        .await;
    assert_only_measured(&rig, &reply);
}

/// What the call was admitted by ends between the two fronts, and nothing is
/// sent. Withdrawing also cancels the call from another task, so the reply
/// names whichever of the two the call saw first.
#[tokio::test]
async fn a_permission_withdrawn_after_measuring_stops_the_call() {
    let (rig, image_id) = cold_fixture(true).await;
    let management = rig.management.clone();
    when_restored(&rig, move || {
        let store = management.apps.computer_grants().agent_grants();
        let withdrawn = store.revoke_matching(store.now_ms(), |_| true).unwrap();
        assert!(!withdrawn.is_empty());
    });
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.takeover_click",
            click(&image_id),
        )
        .await;
    assert_eq!(rig.screen.log(), MEASURING);
    if reply["outcome"] != "cancelled" {
        assert_only_measured(&rig, &reply);
    }
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
}

fn assert_only_measured(rig: &Rig, reply: &Value) {
    assert_eq!(rig.screen.log(), MEASURING);
    assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
    assert_eq!(reply["reason"], "fronting_bound_exceeded", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.starts_with("No click, drag, scroll or pointer move was sent. The app came to the front only to measure")
            && remedy.ends_with("so call this action again."),
        "{remedy}"
    );
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert!(
        reply["fronting"].get("not_fronted_reason").is_none(),
        "{reply}"
    );
    assert!(!rig.lock.held());
    assert!(rig.plane.result_schema_findings().is_empty());
}

#[tokio::test]
async fn the_persons_input_or_a_cancel_after_measuring_stops_the_call() {
    for cancelled in [false, true] {
        let (rig, image_id) = cold_fixture(true).await;
        let cancel = crate::CancelHandle::pending();
        let (screen, handle) = (rig.screen.clone(), cancel.clone());
        when_restored(&rig, move || {
            if cancelled {
                handle.cancel();
            } else {
                screen.state().person_key_pending = true;
            }
        });
        let reply = crate::CALL_TERMINAL
            .scope(
                under_terminal(),
                rig.serve("computer.takeover_click", click(&image_id), cancel),
            )
            .await;
        assert_eq!(rig.screen.log(), MEASURING, "cancelled {cancelled}");
        let expected = if cancelled {
            "cancelled"
        } else {
            "user_seized_control"
        };
        assert_eq!(reply["outcome"], expected, "{reply}");
        assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
        assert!(!rig.lock.held());
    }
}

/// The application did come to the front, so the reply must not say that it
/// did not.
#[tokio::test]
async fn a_click_refused_for_slow_restores_says_the_app_came_to_the_front() {
    let (rig, image_id) = cold_fixture(true).await;
    rig.screen.state().measured_restore_ms = Some(290);
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.takeover_click",
            click(&image_id),
        )
        .await;
    assert_eq!(rig.screen.log(), MEASURING);
    assert_eq!(reply["reason"], "fronting_bound_exceeded", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("The app came to the front, but the person's app has lately been slow"),
        "{remedy}"
    );
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert!(rig.plane.result_schema_findings().is_empty());

    // Slower still, no front is asked for, and the reply says that.
    let (rig, image_id) = cold_fixture(true).await;
    rig.screen.state().measured_restore_ms = Some(301);
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.takeover_click",
            click(&image_id),
        )
        .await;
    assert!(rig.screen.log().is_empty());
    assert_eq!(reply["outcome"], "not_fronted", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("no app was brought to the front"),
        "{remedy}"
    );
    assert!(!remedy.contains("did not come to the front"), "{remedy}");
}

/// The second front never lands. As for any front that may still land, the
/// restore stays unresolved, and the reply must still say that the application
/// was in front once.
#[tokio::test]
async fn a_second_front_that_does_not_land_is_reported_as_an_unresolved_front() {
    let (rig, image_id) = cold_fixture(true).await;
    let screen = rig.screen.clone();
    when_restored(&rig, move || {
        screen.state().front_delay_ms = Some(100_000);
    });
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.takeover_click",
            click(&image_id),
        )
        .await;
    assert_eq!(
        rig.screen.log()[..3],
        ["front:4242", "restore:100", "front:4242"]
    );
    assert!(!rig.screen.log().iter().any(|step| step == "down"));
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(
        reply["fronting"]["not_fronted_reason"], "front_failed",
        "{reply}"
    );
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(rig.screen.frontmost(), Some(PREVIOUS));
    assert!(rig.plane.result_schema_findings().is_empty());
}

/// A 30-minute approval that ends between the fronts admits no second one,
/// although the token its first check minted was never spent.
#[cfg(takeover_timed_approval_reviewed)]
#[tokio::test]
async fn a_timed_approval_that_ended_after_measuring_sends_nothing() {
    use subc_protocol::scope::{ScopeKind, ScopeStamp};
    for ends in [false, true] {
        let (rig, image_id) = cold_fixture(false).await;
        rig.management
            .apps
            .computer_grants()
            .set_takeover_timed(true);
        if ends {
            let management = rig.management.clone();
            when_restored(&rig, move || {
                management.apps.computer_grants().set_takeover_timed(false);
            });
        }
        let carrier = support::ScriptedCarrier::answering(&["allow_once"]);
        let mut consent = support::relayed(&carrier.clone().with_scope_epoch(1));
        consent.caller.scope = Some(crate::scope_watch::ScopeKey::from_stamp(&ScopeStamp::new(
            subc_protocol::Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "computer-test",
            1,
            ScopeKind::Head,
        )));
        // The answer is given at 1 ms, where the grants' own clock stands.
        let mut clock = cerebellum_core::clock::FakeClock::new();
        clock.advance(std::time::Duration::from_millis(1));
        let arguments = click(&image_id);
        let reply = crate::CALL_TERMINAL
            .scope(
                under_terminal(),
                rig.plane.serve(
                    servable("computer.takeover_click").unwrap(),
                    &arguments,
                    ServeContext {
                        cancel: crate::CancelHandle::pending(),
                        grantee: support::GRANTEE,
                        identity: support::identity(),
                        management: &rig.management,
                        consent,
                        clock: &clock,
                        now_ms: 10,
                    },
                    |_| InMemoryCaptureBackend::default(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(carrier.questions().len(), 1);
        if ends {
            assert_only_measured(&rig, &reply);
        } else {
            assert_eq!(reply["outcome"], "completed", "{reply}");
            assert_eq!(
                rig.screen.log(),
                [
                    "front:4242",
                    "restore:100",
                    "front:4242",
                    "down",
                    "up",
                    "restore:100"
                ]
            );
        }
    }
}
