use super::*;
use cerebellum::CancelHandle;
use cerebellum_computer::app_state::source::InstalledApp;
use cerebellum_computer::{app_state::source::RunningAppInstance, platform::TargetResolution};
use cerebellum_core::clock::FakeClock;
use cerebellum_desktop::computer_capability::*;
#[cfg(target_os = "macos")]
use cerebellum_desktop::for_tests::root::ComputerPlaneFixture;
use cerebellum_desktop::for_tests::{
    quarantine::{CallWork, CallWorkFixture},
    root::{scripted_screen_watch, serve_open_app},
};
use cerebellum_permissions::test_support::HANG_GUARD;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[allow(dead_code)]
mod support {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/it/support/computer.rs"
    ));
}

async fn verify_reopen_refused_at_effect(lock: bool) {
    let app = InstalledApp {
        name: "Fixture".into(),
        bundle_identity: support::TARGET_BUNDLE_ID.into(),
        path: "/Applications/Fixture.app".into(),
        version: None,
        build_version: None,
    };
    for resolved in [false, true] {
        let desk = support::Desk::new(Vec::new());
        {
            let mut state = desk.state();
            state.installed.apps.push(app.clone());
            if resolved {
                let mut other = app.clone();
                other.path = "/Applications/OtherCopy.app".into();
                state.installed.apps.push(other);
            }
            state.running_instances = vec![RunningAppInstance {
                process: support::grant(),
                executable_path: app.path.join("Contents/MacOS/Fixture"),
            }];
            state.opened.has_window = false;
            state.reopen = Some(support::ReopenScript::default());
        }
        let plane =
            ComputerPlane::<support::RefusingBackend>::new().with_app_state_source(desk.source());
        #[cfg(target_os = "macos")]
        let plane = plane.with_session_lock_for_test(Some(false));
        let management =
            support::management_with(Arc::new(support::Fixed(TargetResolution::NotRunning)));
        let carrier = support::ScriptedCarrier::answering(&["allow_30m"]);
        let cancel = CancelHandle::pending();
        let context = ServeContext {
            grantee: support::GRANTEE,
            cancel: cancel.clone(),
            identity: support::identity(),
            apps: &management.apps,
            consent: support::relayed(&carrier),
            clock: &FakeClock::new(),
            now_ms: 1,
        };
        let locked = Arc::new(AtomicBool::new(false));
        let read_lock = locked.clone();
        let work = CallWork::new(None, HANG_GUARD, None, None).with_screen(scripted_screen_watch(
            Arc::new(move || Some(read_lock.load(Ordering::SeqCst))),
        ));
        let boundary = Arc::new(AtomicBool::new(false));
        let at_boundary = boundary.clone();
        let args = json!({"target":support::TARGET_BUNDLE_ID});
        let reply = BEFORE_OPEN_APP_EFFECT
            .scope(
                Arc::new(move || {
                    at_boundary.store(true, Ordering::SeqCst);
                    if lock {
                        locked.store(true, Ordering::SeqCst);
                    } else {
                        cancel.cancel();
                    }
                }),
                work.scope(serve_open_app(&plane, &args, context)),
            )
            .await;
        assert!(boundary.load(Ordering::SeqCst), "{reply}");
        assert_eq!(
            reply["outcome"],
            if lock {
                "action_deadline_exceeded"
            } else {
                "cancelled"
            },
            "{reply}"
        );
        assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
        assert!(desk.state().reopen.as_ref().unwrap().requests.is_empty());
    }
}

#[tokio::test]
async fn running_app_reopen_cancelled_before_the_effect_sends_nothing() {
    verify_reopen_refused_at_effect(false).await;
}

#[tokio::test]
async fn running_app_reopen_locked_before_the_effect_sends_nothing() {
    verify_reopen_refused_at_effect(true).await;
}
