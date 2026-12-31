//! A wait on the production plane whose screen locks between two readings.

use cerebellum_computer::capture::InMemoryCaptureBackend;
use cerebellum_core::activity::ActivityLog;
use cerebellum_core::clock::FakeClock;
use cerebellum_desktop::computer_capability::{
    servable, ComputerPlane, ResultSchemaEnforcement, ServeContext,
};
use cerebellum_desktop::for_tests::{permissions, root::ComputerPlaneFixture};
use serde_json::{json, Value};

#[allow(dead_code)]
mod support {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/it/support/computer.rs"
    ));
}

async fn wait_with_locks(states: Vec<Option<bool>>, timeout_ms: u64) -> (Value, Vec<Value>) {
    wait_for("element_absent Identifier=ready", states, timeout_ms).await
}

async fn wait_for(
    predicate: &str,
    states: Vec<Option<bool>>,
    timeout_ms: u64,
) -> (Value, Vec<Value>) {
    let activity = ActivityLog::in_memory();
    let plane: ComputerPlane<InMemoryCaptureBackend> =
        ComputerPlane::with_result_schema_enforcement(ResultSchemaEnforcement::Withhold)
            .with_activity(activity.clone())
            .with_permission_liveness(permissions::live_for_test())
            .with_session_locks_for_test(states);
    let management = support::granted_management().await;
    let clock = FakeClock::new();
    let reply = plane
        .serve(
            servable("computer.wait").unwrap(),
            &json!({
                "app": support::TARGET_BUNDLE_ID,
                "predicate": predicate,
                "timeout_ms": timeout_ms,
            }),
            ServeContext {
                cancel: cerebellum::CancelHandle::for_uninterruptible_probe(),
                grantee: support::GRANTEE,
                identity: support::identity(),
                apps: &management.apps,
                consent: support::no_relay(),
                clock: &clock,
                now_ms: 10,
            },
            |_| InMemoryCaptureBackend::default(),
        )
        .await
        .unwrap();
    assert!(activity.flush(std::time::Duration::from_secs(1)));
    let lines = activity
        .lines()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (reply, lines)
}

/// The first reading admits the call and the next ones are taken around the
/// wait's reads of the application. A wait whose screen locks ends at once,
/// is recorded, and says that it had been waiting.
#[tokio::test]
async fn a_wait_ends_when_the_screen_locks_between_or_during_its_reads() {
    let unlocked = Some(false);
    for (states, attempts) in [
        (vec![unlocked, Some(true)], 0),
        (vec![unlocked, unlocked, Some(true)], 1),
        (vec![unlocked, unlocked, unlocked, Some(true)], 1),
    ] {
        let (reply, rows) = wait_with_locks(states, 20_000).await;
        assert_eq!(reply["outcome"], "screen_locked", "{reply}");
        assert_eq!(reply["attempts"], attempts, "{reply}");
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .contains("this wait was running"),
            "{reply}"
        );
        assert!(reply.get("evidence").is_none(), "{reply}");
        assert_eq!(rows.last().unwrap()["how"], "screen_locked", "{rows:?}");
        if rows[0]["do"] == "begin" {
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert_eq!(rows[1]["id"], rows[0]["id"], "{rows:?}");
        } else {
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0]["do"], "note", "{rows:?}");
        }
    }
}

/// A state that cannot be read does not end the wait, as it does not refuse a
/// call that starts. The reply says that the lock state was unknown.
#[tokio::test]
async fn a_wait_goes_on_while_the_lock_state_is_unknown() {
    let (reply, _) = wait_with_locks(vec![None], 0).await;
    assert_ne!(reply["outcome"], "screen_locked", "{reply}");
    assert_eq!(reply["screen_lock_state"], "unknown", "{reply}");
}

/// Windows answers a wait on an element's value without polling, because this
/// reader never exposes values. On a locked screen it names the lock instead,
/// like every other call.
#[cfg(windows)]
#[tokio::test]
async fn windows_a_wait_on_a_value_names_the_lock_before_the_missing_reader() {
    let predicate = "element_value_equals Identifier=ready => done";
    for (state, outcome) in [(true, "screen_locked"), (false, "indeterminate")] {
        let (reply, rows) = wait_for(predicate, vec![Some(state)], 0).await;
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["do"], "note", "nothing was dispatched: {rows:?}");
        assert_eq!(rows[0]["how"], outcome, "{rows:?}");
    }
}
