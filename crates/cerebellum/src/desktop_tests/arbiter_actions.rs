use super::*;
use cerebellum_desktop::for_tests::actions::{require_app_grant, wait_for_badge};
use cerebellum_permissions::cancel_handle::CancelHandle;

/// A call whose work deadline passes, or whose dispatch gate closes (its
/// route envelope ran out), while its badge is still on the way is not
/// sent: the reply is the usual before-dispatch deadline one, never an
/// unknown outcome.
#[tokio::test(start_paused = true)]
async fn a_deadline_during_the_badge_wait_replies_before_dispatch() {
    let before_dispatch = json!({
        "outcome": "action_deadline_exceeded",
        "detail": {"dispatched": false, "step": "dispatch"},
    });

    // The call's work budget ends 100 ms in; the badge lands at 1 s.
    let work = CallWork::new(None, Duration::from_millis(100), None, None);
    let start = tokio::time::Instant::now();
    let reply = work
        .scope(wait_for_badge(
            tokio::time::Instant::now() + Duration::from_secs(1),
            &CancelHandle::pending(),
        ))
        .await
        .expect_err("a call out of time is not sent");
    assert_eq!(reply, before_dispatch);
    assert!(tokio::time::Instant::now() - start < Duration::from_secs(1));

    // The route's envelope runs out at 200 ms and closes the gate.
    let request = subc_protocol::Frame::build_with_version(
        crate::PROTOCOL_VERSION,
        subc_protocol::FrameType::Request,
        crate::control_flags(),
        1,
        1,
        1,
        serde_json::to_vec(&json!({"name": "computer_use"})).unwrap(),
    )
    .unwrap();
    let terminal = Arc::new(crate::TerminalArbiter::new(request));
    let work = CallWork::new(Some(terminal.clone()), Duration::from_secs(60), None, None);
    let cancel = CancelHandle::pending();
    let (reply, ()) = tokio::join!(
        work.scope(wait_for_badge(
            tokio::time::Instant::now() + Duration::from_secs(1),
            &cancel
        )),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            terminal.stop(crate::TerminalCause::Deadline);
        }
    );
    assert_eq!(
        reply.expect_err("a stopped call is not sent"),
        before_dispatch
    );
}

#[tokio::test]
async fn process_approval_selected_for_takeover_is_checked_at_dispatch() {
    use crate::computer_grants_wire_tests::process::{approve_writable_app, writable_app_planes};
    use cerebellum_permissions::computer_grants::tests::cards::{writable_code, PROCESS_BUNDLE};
    use std::sync::atomic::Ordering::Relaxed;

    for generation in [Some(0), Some(2), None] {
        let code = writable_code();
        let planes = writable_app_planes(&code);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        approve_writable_app(&planes, &tx, &mut rx).await;
        let facts = planes.routes.get(1, 1).unwrap();
        let consent = crate::consent_context(&planes, &facts, &tx, 1, 1);
        let target = planes
            .management
            .apps
            .resolve_process(PROCESS_BUNDLE)
            .unwrap();
        let executable: ExecutableReader = Arc::new(|_| Err(Default::default()));
        let terminal = Arc::new(crate::TerminalArbiter::new(
            crate::computer_grants_wire_tests::app_request(99),
        ));
        let cancel = cerebellum_permissions::cancel_handle::CancelHandle::pending();
        crate::terminal_arbiter::scope_call(
            terminal.clone(),
            cerebellum_permissions::grant_enforcement::scope(cancel, async {
                require_app_grant(
                    &planes.management.apps,
                    &executable,
                    &consent.caller,
                    &target,
                )
                .unwrap();
                assert!(terminal.gate.begin_mutation());
                if let Some(generation) = generation {
                    code.generation.store(generation, Relaxed);
                } else {
                    planes
                        .management
                        .apps
                        .computer_grants()
                        .revoke_process_scopes(|scope| {
                            Some(scope) == consent.caller.scope.as_ref()
                        });
                }
                assert!(
                    !terminal.gate.begin_mutation(),
                    "no post after exit, PID reuse or revocation"
                );
            }),
        )
        .await;
    }
}
