use super::*;
use cerebellum_browser::for_tests::automatic::{Cleanup, ServiceFixture};
use std::time::Instant;

const MISMATCH: &str = "final_image_mismatch_undisclosed";
async fn update_during_launch(after_first_image: bool, byte_identical: bool) {
    let fixture = ServiceFixture::new(byte_identical);
    let hooks = fixture.with_install_swap(after_first_image);
    let storage = journal(&hooks);
    let plane = plane(hooks);

    assert_eq!(
        launch(&plane).await,
        json!({"outcome": "identity_unverifiable", "reason_code": MISMATCH,
            "stage": if after_first_image { "verify_install" } else { "verify_image" }})
    );
    assert_eq!(
        *fixture.stopped.first_images.lock().unwrap(),
        [after_first_image]
    );
    assert_eq!(fixture.stopped.reaps.load(SeqCst), 1);
    assert_eq!(
        fixture.effects.resolves.load(SeqCst),
        1,
        "never adopt the replacement during the attempt"
    );
    fixture.assert_barred_and_gone();
    assert_rolled_back(&fixture.effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());

    let reply = launch(&plane).await;
    assert_eq!(
        reply["outcome"], "launched",
        "a separate attempt may verify B: {reply}"
    );
    assert_eq!(fixture.effects.resolves.load(SeqCst), 2);
    assert_eq!(fixture.effects.releases.load(SeqCst), 1);
    assert!(fixture.install.ran.exists());
    let _ = handle_browser_control(
        BROWSER_CLOSE,
        &json!({"browser_session_id": reply["browser_session_id"]}),
        &accepted(),
        &plane,
    )
    .await;
}

#[tokio::test]
async fn swap_before_spawn_is_refused_at_the_first_image_then_retry_accepts_b() {
    let _serial = TESTS.lock().await;
    update_during_launch(false, false).await;
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn byte_identical_replacement_is_refused_at_the_first_image() {
    let _serial = TESTS.lock().await;
    update_during_launch(false, true).await;
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn swap_after_first_image_is_refused_by_continuity_then_retry_accepts_b() {
    let _serial = TESTS.lock().await;
    update_during_launch(true, false).await;
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn package_record_change_refuses_even_while_the_verified_image_is_unchanged() {
    let _serial = TESTS.lock().await;
    let fixture = ServiceFixture::new(false);
    let hooks = fixture.with_package_record_change();
    let plane = plane(hooks);
    assert_eq!(
        launch(&plane).await,
        json!({"outcome": "identity_unverifiable", "reason_code": MISMATCH, "stage": "verify_install"})
    );
    assert_eq!(*fixture.stopped.first_images.lock().unwrap(), [true]);
    fixture.assert_barred_and_gone();
    assert_rolled_back(&fixture.effects);
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

async fn cancel_when_native_verifier_returns(cleanup: Cleanup) {
    let fixture = ServiceFixture::new(false);
    let cancelled = crate::CancelHandle::pending();
    let (hooks, cancellations) = fixture.with_cancellation(cleanup, &cancelled);
    let storage = journal(&hooks);
    let plane = plane(hooks);
    let guard = invocation_guard(cancelled.clone());
    let started = Instant::now();
    let reply = crate::grant_enforcement::scope(cancelled, async {
        crate::grant_enforcement::track_invocation(&guard);
        launch(&plane).await
    })
    .await;
    // A refusal before the cancellation hook can also leave no child running.
    // Include the launch reply so a failed prerequisite is distinguishable.
    assert_eq!(
        cancellations.load(SeqCst),
        1,
        "expected one cancellation: reply={reply}, elapsed={:?}, resolutions={}, acquisitions={}, spawns={}",
        started.elapsed(),
        fixture.effects.resolves.load(SeqCst),
        fixture.effects.acquisitions.lock().unwrap().len(),
        fixture.effects.spawns.load(SeqCst),
    );
    fixture.assert_barred_and_gone();

    if matches!(cleanup, Cleanup::UnprovenSpawn) {
        assert!(fixture.stopped.first_images.lock().unwrap().is_empty());
    } else {
        assert_eq!(*fixture.stopped.first_images.lock().unwrap(), [true]);
        assert_eq!(fixture.stopped.reaps.load(SeqCst), 1);
    }
    if matches!(cleanup, Cleanup::Normal) {
        assert_eq!(
            reply,
            json!({"outcome": "launch_cancelled", "stage": "verify_image"})
        );
        assert_rolled_back(&fixture.effects);
        assert!(reopened(&storage)
            .active_launch_record(1)
            .unwrap()
            .is_none());
    } else {
        assert_eq!(
            reply,
            json!({"outcome": "cleanup_failure", "stage": "reap"})
        );
        let acquired = fixture.effects.acquisitions.lock().unwrap();
        assert_eq!(acquired.len(), 1);
        assert!(
            acquired[0].profile.exists(),
            "unproven reap cannot delete a profile"
        );
        assert!(lease_is_held(&acquired[0].holder));
        assert!(reopened(&storage)
            .active_launch_record(1)
            .unwrap()
            .is_some());
    }
}

#[tokio::test]
async fn cancellation_when_the_first_image_verifier_returns_reaps_without_release() {
    let _serial = TESTS.lock().await;
    cancel_when_native_verifier_returns(Cleanup::Normal).await;
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn unproven_reap_retains_custody_even_when_cancellation_is_pending() {
    let _serial = TESTS.lock().await;
    cancel_when_native_verifier_returns(Cleanup::UnprovenReap).await;
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn unproven_spawn_cleanup_retains_custody_even_when_cancellation_is_pending() {
    let _serial = TESTS.lock().await;
    cancel_when_native_verifier_returns(Cleanup::UnprovenSpawn).await;
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn expiry_when_the_first_image_verifier_returns_reaps_without_release() {
    let _serial = TESTS.lock().await;
    let fixture = ServiceFixture::new(false);
    let hooks = fixture.with_expiry();
    let storage = journal(&hooks);
    let plane = plane_with_timing(hooks, short_launch_timing());
    assert_launch_budget_expired(launch(&plane).await, Some("verify_image"));
    assert_eq!(*fixture.stopped.first_images.lock().unwrap(), [true]);
    assert_eq!(fixture.stopped.reaps.load(SeqCst), 1);
    fixture.assert_barred_and_gone();
    assert_rolled_back(&fixture.effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}
