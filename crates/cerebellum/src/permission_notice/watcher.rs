//! Keeps one watch on the process that shows macOS's permission windows.
//!
//! macOS starts that process with the first question after a login, so it is
//! started here without a window when it isn't there. While the watch runs, no
//! timer does.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc::UnboundedSender, Notify};
use tokio::time::{sleep, sleep_until, Instant};

use super::{Desktop, Report, Watch};

/// The process refuses a watch in its first moments, so one is tried a few
/// times. Each entry is the pause before a try.
const TRIES: [Duration; 5] = [
    Duration::ZERO,
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];
/// The process is started at most this often.
const BETWEEN_STARTS: Duration = Duration::from_secs(60);
/// A process that will not start, or a permission that is still missing, is
/// worth checking again without a person opening Settings.
const SLOW_RETRY: Duration = Duration::from_secs(10 * 60);
const QUICK_ROUNDS: usize = 5;

pub(super) async fn keep_watching(
    desktop: Arc<dyn Desktop>,
    reports: UnboundedSender<Report>,
    look: &Notify,
) {
    let mut last_start: Option<Instant> = None;
    let mut failed = 0;
    loop {
        let round = Instant::now();
        if !on_desktop(&desktop, |desktop| desktop.permitted()).await {
            wait_to_retry(look, round + SLOW_RETRY).await;
            continue;
        }
        let _ = reports.send(Report::Permitted);
        if on_desktop(&desktop, |desktop| desktop.process())
            .await
            .is_none()
            && last_start.is_none_or(|start| start.elapsed() >= BETWEEN_STARTS)
        {
            last_start = Some(Instant::now());
            on_desktop(&desktop, |desktop| desktop.start_process()).await;
        }
        let ended = Arc::new(Notify::new());
        match try_to_watch(&desktop, &reports, &ended).await {
            Some(watch) => {
                failed = 0;
                let _ = reports.send(Report::Watching);
                ended.notified().await;
                drop(watch);
            }
            None => {
                failed = (failed + 1).min(QUICK_ROUNDS);
                let delay = if failed < QUICK_ROUNDS {
                    BETWEEN_STARTS
                } else {
                    SLOW_RETRY
                };
                wait_to_retry(look, last_start.unwrap_or(round).max(round) + delay).await;
            }
        }
    }
}

async fn wait_to_retry(look: &Notify, at: Instant) {
    tokio::select! {
        () = sleep_until(at) => {},
        () = look.notified() => {},
    }
}

async fn try_to_watch(
    desktop: &Arc<dyn Desktop>,
    reports: &UnboundedSender<Report>,
    ended: &Arc<Notify>,
) -> Option<Watch> {
    for pause in TRIES {
        sleep(pause).await;
        let reports = reports.clone();
        let ended = Arc::clone(ended);
        let watch = on_desktop(desktop, move |desktop| {
            let process = desktop.process()?;
            desktop.watch(
                process,
                Arc::new(move |report| {
                    if matches!(report, Report::Ended) {
                        ended.notify_one();
                    }
                    let _ = reports.send(report);
                }),
            )
        })
        .await;
        if watch.is_some() {
            return watch;
        }
    }
    None
}

/// Run `work` where it may block.
pub(super) async fn on_desktop<T: Default + Send + 'static>(
    desktop: &Arc<dyn Desktop>,
    work: impl FnOnce(&dyn Desktop) -> T + Send + 'static,
) -> T {
    let desktop = Arc::clone(desktop);
    tokio::task::spawn_blocking(move || work(desktop.as_ref()))
        .await
        .unwrap_or_default()
}
