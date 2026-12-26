use super::*;
use crate::browser_choice::attempt::LaunchAttempt;
use std::{sync::Mutex, time::Instant};
use tokio::{sync::oneshot, time};

const WAIT: Duration = Duration::from_secs(5);

struct ReadGate {
    entered: oneshot::Receiver<(std::thread::ThreadId, Duration)>,
    release: std::sync::mpsc::Sender<()>,
}

fn gate() -> (
    ReadGate,
    impl FnOnce(ResolutionBudget) -> Result<(), ResolutionFailure>,
) {
    let (release, held) = std::sync::mpsc::channel();
    let (send, entered) = oneshot::channel();
    let read = move |budget: ResolutionBudget| {
        let remaining = budget.remaining_at(Instant::now(), Duration::MAX).unwrap();
        send.send((std::thread::current().id(), remaining)).unwrap();
        held.recv().map_err(|_| ResolutionFailure::Unverified)
    };
    (ReadGate { entered, release }, read)
}

/// Planes started from delivered Automatic settings. The browser start limit
/// is fixed at 20s; `launch_ms` replaces it after startup so a timeout test
/// need not wait that long.
fn applied_planes(launch_ms: Option<u64>) -> Planes {
    let mut startup =
        crate::settings::StartupSettings::from_view(&view(Some("automatic"), ConfigStatus::Active))
            .unwrap();
    if let Some(launch_ms) = launch_ms {
        startup.browser.timing = crate::browser_choice::BrowserTiming::from_config(
            &crate::browser_config::BrowserConfig {
                launch_handshake_deadline_ms: launch_ms,
                ..startup.browser.timing.into_pathless_config()
            },
        );
    }
    #[cfg(not(windows))]
    {
        let launcher =
            crate::browser_launch_service::AutomaticHooks::report_absence_before_profile_setup();
        let state = Planes::with_browser_state_impl(
            Arc::new(HealthState::new()),
            JournalPersistence::Isolated,
            None,
            None,
            PlaneInputs {
                hooks: Some(crate::browser_choice::ConstructionHooks {
                    automatic: Some(launcher),
                    ..Default::default()
                }),
                ..PlaneInputs::new(startup.browser, true)
            },
        );
        state.routes.insert(CHANNEL, 1, desktop());
        state
    }
    #[cfg(windows)]
    planes(startup.browser)
}

async fn recv(rx: &mut mpsc::Receiver<Frame>, corr: u64) -> Frame {
    let frame = time::timeout(WAIT, rx.recv()).await.unwrap().unwrap();
    assert_eq!(frame.header.corr, corr);
    frame
}

#[tokio::test]
async fn detection_timeout_and_cancel_leave_both_readers_held_and_later_calls_wait_out_their_limit()
{
    if !crate::browser_build_admits() {
        return;
    }
    let _serial = TEST_LOCK.lock().await;
    let pool = ResolutionWorkers::shared();
    let starts = Arc::new(AtomicUsize::new(0));
    let (first, first_read) = gate();
    let (second, second_read) = gate();
    let mut planes = applied_planes(Some(700));
    inject(&mut planes, true, {
        let starts = starts.clone();
        let first = Mutex::new(Some(first_read));
        let second = Mutex::new(Some(second_read));
        move |_, budget| match starts.fetch_add(1, SeqCst) {
            0 => first.lock().unwrap().take().unwrap()(budget),
            1 => second.lock().unwrap().take().unwrap()(budget),
            _ => Ok(()),
        }
    });
    let (tx, mut rx) = mpsc::channel(16);
    let start = Instant::now();
    crate::handle_frame(query(1), &tx, &planes).await.unwrap();
    let (reader, budget) = time::timeout(WAIT, first.entered).await.unwrap().unwrap();
    assert_ne!(reader, std::thread::current().id());
    assert!(budget <= Duration::from_millis(700));

    let health = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        0,
        0,
        42,
        br#"{"op":"health.check"}"#.to_vec(),
    )
    .unwrap();
    crate::handle_frame(health, &tx, &planes).await.unwrap();
    assert_eq!(recv(&mut rx, 42).await.header.ty, FrameType::Response);
    planes
        .routes
        .insert(CHANNEL, 1, facts(Principal::Direct, &target()));
    crate::handle_frame(query(43), &tx, &planes).await.unwrap();
    assert_eq!(
        body(&recv(&mut rx, 43).await),
        json!({"outcome":"operator_authority_required"})
    );
    planes.routes.insert(CHANNEL, 1, desktop());

    let reply = recv(&mut rx, 1).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(body(&reply), status("unverified"));
    assert!(start.elapsed() >= Duration::from_millis(690));
    assert!(rx.try_recv().is_err());

    crate::handle_frame(query(2), &tx, &planes).await.unwrap();
    time::timeout(WAIT, second.entered).await.unwrap().unwrap();
    let cancel = Frame::build(
        FrameType::Cancel,
        crate::control_flags(),
        CHANNEL,
        1,
        2,
        vec![],
    )
    .unwrap();
    crate::handle_frame(cancel, &tx, &planes).await.unwrap();
    let cancelled = recv(&mut rx, 2).await;
    assert_eq!(cancelled.header.ty, FrameType::Response);
    assert_eq!(body(&cancelled), json!({"outcome":"cancelled"}));

    // Both worker permits are still held, even though neither caller is
    // waiting. A later call waits for one until its own limit.
    let start = Instant::now();
    crate::handle_frame(query(3), &tx, &planes).await.unwrap();
    assert_eq!(body(&recv(&mut rx, 3).await), status("unverified"));
    assert!(start.elapsed() >= Duration::from_millis(690));
    assert_eq!(starts.load(SeqCst), 2);

    let config = planes.browser_config.as_ref().unwrap();
    assert_eq!(config.launch_handshake_deadline_ms, 700);
    #[cfg(not(windows))]
    let launch = planes
        .launch_service
        .as_ref()
        .unwrap()
        .launch(&desktop(), "saturated")
        .err()
        .unwrap();
    #[cfg(windows)]
    let launch = {
        use crate::browser_choice::windows::tests::{automatic_choice, service_fixture, Fixture};
        let fixture = Fixture::new();
        let launch_reads = Arc::new(AtomicUsize::new(0));
        let (planes, _, trace) = service_fixture(
            &fixture.0,
            fixture.roots(),
            automatic_choice(),
            crate::browser_launch_service::AutomaticHooks {
                before_discovery: Some(Arc::new({
                    let launch_reads = launch_reads.clone();
                    move || {
                        launch_reads.fetch_add(1, SeqCst);
                    }
                })),
                ..Default::default()
            },
            Some(true),
        );
        let reply = planes
            .launch_service
            .as_ref()
            .unwrap()
            .launch(&desktop(), "saturated")
            .err()
            .unwrap();
        assert!(trace.events.lock().unwrap().is_empty());
        assert_eq!(launch_reads.load(SeqCst), 0);
        reply
    };
    assert_eq!(
        launch,
        json!({"outcome":"identity_unverifiable","reason_code":"executable_probe_failed"})
    );

    first.release.send(()).unwrap();
    second.release.send(()).unwrap();
    time::timeout(WAIT, pool.wait_until_idle()).await.unwrap();
    assert_eq!(body(&query_reply(&planes).await), status("detected"));
    assert_eq!(starts.load(SeqCst), 3);
    assert!(
        rx.try_recv().is_err(),
        "late readers must not write a second terminal frame"
    );
    time::timeout(WAIT, pool.wait_until_idle()).await.unwrap();
}

#[tokio::test]
async fn detection_caps_20000_ms_without_shortening_the_launch_config() {
    if !crate::browser_build_admits() {
        return;
    }
    let _serial = TEST_LOCK.lock().await;
    let (gated, read) = gate();
    let mut planes = applied_planes(None);
    let config = planes.browser_config.as_ref().unwrap();
    assert_eq!(config.launch_handshake_deadline_ms, 20_000);
    let now = Instant::now();
    let clock = || now;
    let attempt = LaunchAttempt::new(config, &|| false, Some(&clock));
    assert_eq!(attempt.deadline() - now, Duration::from_secs(20));
    let read = Mutex::new(Some(read));
    inject(&mut planes, true, move |_, budget| {
        read.lock().unwrap().take().unwrap()(budget)
    });
    let (tx, mut rx) = mpsc::channel(8);
    crate::handle_frame(query(1), &tx, &planes).await.unwrap();
    let (_, remaining) = time::timeout(WAIT, gated.entered).await.unwrap().unwrap();
    assert!(remaining <= Duration::from_secs(10));
    assert!(remaining > Duration::from_secs(9));
    time::pause();
    time::advance(Duration::from_secs(9)).await;
    assert!(rx.try_recv().is_err());
    time::advance(Duration::from_millis(1_001)).await;
    assert_eq!(body(&recv(&mut rx, 1).await), status("unverified"));
    time::resume();
    gated.release.send(()).unwrap();
    time::timeout(WAIT, ResolutionWorkers::shared().wait_until_idle())
        .await
        .unwrap();
    assert!(rx.try_recv().is_err());
}
