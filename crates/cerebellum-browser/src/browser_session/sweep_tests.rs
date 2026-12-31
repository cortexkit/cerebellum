use super::*;
use crate::browser::BrowserPlane;
use cerebellum_core::clock::SystemClock;

fn launch(sessions: &BrowserSessions, route: &str) {
    assert!(matches!(
        sessions.acquire_launch_slot(route),
        LaunchSlot::Acquired { .. }
    ));
}

fn config() -> BrowserConfig {
    BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 100,
        termination_grace_period_ms: 100,
        browser_idle_timeout_ms: 30_000,
        browser_exit_observation_deadline_ms: 100,
        navigation_settle_deadline_ms: 100,
    }
}

#[tokio::test(start_paused = true)]
async fn the_sweeper_sleeps_without_a_browser_and_keeps_its_rhythm_with_one() {
    let sessions = BrowserSessions::default();
    let sweeps = || sessions.sweeps.load(Ordering::Relaxed);
    let sweeper = tokio::spawn(Arc::new(BrowserPlane::new()).keep_sweeping(
        sessions.clone(),
        Arc::new(SystemClock::new()),
        config(),
    ));
    for _ in 0..2 {
        let before = sweeps();
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(sweeps(), before, "it swept without a browser");

        launch(&sessions, "route");
        tokio::time::sleep(Duration::from_secs(1)).await;
        let swept = sweeps() - before;
        assert!((15..=20).contains(&swept), "{swept} sweeps in a second");

        sessions.abandon_launch_slot("route");
        // A sweep that was already due may still come.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(sweeps() - before - swept <= 1);
    }
    sweeper.abort();
}

#[tokio::test]
async fn a_launch_between_the_last_look_and_the_sleep_wakes_the_sweeper() {
    let sessions = BrowserSessions::default();
    let mut looks = 0;
    // Should the launch be missed, this waits for ever.
    tokio::time::timeout(
        Duration::from_secs(60),
        sessions.wait_until_active_after(|| {
            looks += 1;
            launch(&sessions, "route");
        }),
    )
    .await
    .expect("the launch woke the sweeper");
    assert_eq!(looks, 1);
}

#[tokio::test]
async fn a_launch_wakes_the_sleeping_sweeper() {
    let sessions = BrowserSessions::default();
    let waiting = sessions.wait_until_active();
    tokio::pin!(waiting);
    let asleep = std::future::poll_fn(|context| {
        let polled = std::future::Future::poll(waiting.as_mut(), context);
        std::task::Poll::Ready(polled.is_pending())
    })
    .await;
    assert!(asleep);
    launch(&sessions, "route");
    tokio::time::timeout(Duration::from_secs(60), waiting)
        .await
        .expect("the launch woke the sweeper");
}
