use super::*;
use crate::browser_choice::BrowserTiming;
use std::{
    future::Future,
    pin::pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    task::{Context, Poll, Waker},
    thread,
};

const TEST_WAIT: Duration = Duration::from_secs(5);

fn automatic() -> DetectionChoice {
    DetectionChoice::Automatic {
        product: BrowserProduct::ChromeStable,
    }
}

fn hooks(workers: &'static ResolutionWorkers, supported: bool) -> Option<DetectionHooks> {
    Some(DetectionHooks { supported, workers })
}

fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
    pin!(future).poll(&mut Context::from_waker(Waker::noop()))
}

#[cfg(windows)]
#[tokio::test]
async fn windows_disabled_is_off_and_unadmitted_automatic_is_unsupported() {
    let _serial = crate::browser_choice::resolution::TEST_LOCK.lock().await;
    let config = BrowserTiming::default().into_pathless_config();
    assert_eq!(
        poll_once(detect_windows(DetectionChoice::Disabled, &config)),
        Poll::Ready(Detection::Off)
    );
    #[cfg(not(windows_agent_browser_reviewed))]
    assert_eq!(
        poll_once(detect_windows(automatic(), &config)),
        Poll::Ready(Detection::Unsupported)
    );
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn disabled_precedes_build_support_and_unsupported_never_probes() {
    static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
    let config = BrowserTiming::default().into_pathless_config();
    for (choice, supported, expected) in [
        (DetectionChoice::Disabled, false, Detection::Off),
        (DetectionChoice::Disabled, true, Detection::Off),
        (automatic(), false, Detection::Unsupported),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let probe_calls = Arc::clone(&calls);
        let verdict = poll_once(detect(
            choice,
            &config,
            move |_, _| {
                probe_calls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            hooks(&WORKERS, supported),
        ));
        assert_eq!(verdict, Poll::Ready(expected));
        time::timeout(TEST_WAIT, WORKERS.wait_until_idle())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn projects_confirmed_absence_rejections_and_only_the_selected_product_name() {
    static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
    let config = BrowserTiming::default().into_pathless_config();
    for (product, name) in [
        (BrowserProduct::ChromeStable, "Google Chrome"),
        #[cfg(target_os = "linux")]
        (BrowserProduct::DebianChromium, "Chromium"),
    ] {
        for (proof, expected) in [
            (
                Ok("private executable evidence"),
                Detection::Detected {
                    name: DetectedName(name),
                },
            ),
            (
                Err(ResolutionFailure::NotInstalled),
                Detection::NotInstalled,
            ),
            (Err(ResolutionFailure::Unverified), Detection::Unverified),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let probe_calls = Arc::clone(&calls);
            let selected = product.clone();
            let runtime_thread = thread::current().id();
            let verdict = detect(
                DetectionChoice::Automatic {
                    product: product.clone(),
                },
                &config,
                move |actual, _| {
                    assert_ne!(thread::current().id(), runtime_thread);
                    assert_eq!(actual, selected);
                    probe_calls.fetch_add(1, Ordering::Relaxed);
                    proof
                },
                hooks(&WORKERS, true),
            )
            .await;
            assert_eq!(verdict, expected);
            if let Detection::Detected { name: actual } = verdict {
                assert_eq!(actual.as_str(), name);
            }
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            time::timeout(TEST_WAIT, WORKERS.wait_until_idle())
                .await
                .unwrap();
        }
    }
}

#[test]
fn detection_budget_is_capped_by_the_applied_launch_deadline_and_ten_seconds() {
    let start = Instant::now();
    for (launch_ms, expected_ms) in [
        (0, None),
        (400, Some(400)),
        (10_000, Some(10_000)),
        (30_000, Some(10_000)),
    ] {
        assert_eq!(
            detection_budget(start, launch_ms).remaining_at(start, Duration::MAX),
            expected_ms.map(Duration::from_millis)
        );
    }
}

struct Proof(Option<oneshot::Sender<thread::ThreadId>>);

impl Drop for Proof {
    fn drop(&mut self) {
        if let Some(discarded) = self.0.take() {
            let _ = discarded.send(thread::current().id());
        }
    }
}

async fn time_out_while_reader_is_blocked(
    workers: &'static ResolutionWorkers,
) -> (
    mpsc::Sender<()>,
    oneshot::Receiver<thread::ThreadId>,
    thread::ThreadId,
) {
    let (release, hold) = mpsc::channel();
    let (entered, entered_rx) = oneshot::channel();
    let (discarded, mut discarded_rx) = oneshot::channel();
    let runtime_thread = thread::current().id();
    let caller = tokio::spawn(async move {
        let config = BrowserTiming::default().into_pathless_config();
        detect(
            automatic(),
            &config,
            move |_, _| {
                assert_ne!(thread::current().id(), runtime_thread);
                let _ = entered.send(thread::current().id());
                let _ = hold.recv();
                Ok(Proof(Some(discarded)))
            },
            hooks(workers, true),
        )
        .await
    });
    let reader_thread = time::timeout(TEST_WAIT, entered_rx).await.unwrap().unwrap();
    assert_ne!(reader_thread, thread::current().id());

    time::pause();
    time::advance(MAX_DETECTION_BUDGET + Duration::from_millis(1)).await;
    assert_eq!(
        time::timeout(TEST_WAIT, caller).await.unwrap().unwrap(),
        Detection::Unverified
    );
    time::resume();
    assert_eq!(
        discarded_rx.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    (release, discarded_rx, reader_thread)
}

#[tokio::test]
async fn timed_out_readers_hold_their_permits_until_they_finish() {
    static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
    let first = time_out_while_reader_is_blocked(&WORKERS).await;
    // The first reader has not finished, but a further attempt can still run.
    let second = time_out_while_reader_is_blocked(&WORKERS).await;

    let config = BrowserTiming::default().into_pathless_config();
    let calls = Arc::new(AtomicUsize::new(0));
    let probe_calls = Arc::clone(&calls);
    // A third caller waits for a place until its own limit, and not longer.
    let mut third = pin!(detect(
        automatic(),
        &config,
        move |_, _| {
            probe_calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
        hooks(&WORKERS, true)
    ));
    let mut context = Context::from_waker(Waker::noop());
    time::pause();
    assert_eq!(third.as_mut().poll(&mut context), Poll::Pending);
    time::advance(MAX_DETECTION_BUDGET - Duration::from_secs(1)).await;
    assert_eq!(third.as_mut().poll(&mut context), Poll::Pending);
    time::advance(Duration::from_millis(1_001)).await;
    assert_eq!(
        third.as_mut().poll(&mut context),
        Poll::Ready(Detection::Unverified)
    );
    time::resume();

    // A caller that is still waiting when a read ends gets its place.
    let next = detect(automatic(), &config, |_, _| Ok(()), hooks(&WORKERS, true));
    let mut next = pin!(next);
    assert_eq!(next.as_mut().poll(&mut context), Poll::Pending);

    for (release, discarded, reader_thread) in [first, second] {
        release.send(()).unwrap();
        assert_eq!(
            time::timeout(TEST_WAIT, discarded).await.unwrap().unwrap(),
            reader_thread
        );
    }
    assert_eq!(
        time::timeout(TEST_WAIT, next).await.unwrap(),
        Detection::Detected {
            name: DetectedName("Google Chrome")
        }
    );
    time::timeout(TEST_WAIT, WORKERS.wait_until_idle())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    let verdict = detect(automatic(), &config, |_, _| Ok(()), hooks(&WORKERS, true)).await;
    assert_eq!(
        verdict,
        Detection::Detected {
            name: DetectedName("Google Chrome")
        }
    );
}
