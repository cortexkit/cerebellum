use super::{ReadLockHold, RestoreCell, RestoreDecided};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub trait RestoreFixture {
    fn late_watch_pending(&self) -> bool;
    fn with_each_picture_restore_blocker(&self, check: impl FnMut(&'static str));
    fn decide_after_release(
        &self,
        confirmed: bool,
        settled: Instant,
        entered: Instant,
    ) -> RestoreDecided;
}

impl RestoreFixture for RestoreCell {
    fn late_watch_pending(&self) -> bool {
        self.late_watch_pending()
    }
    fn with_each_picture_restore_blocker(&self, check: impl FnMut(&'static str)) {
        self.with_each_picture_restore_blocker(check);
    }
    fn decide_after_release(
        &self,
        confirmed: bool,
        settled: Instant,
        entered: Instant,
    ) -> RestoreDecided {
        self.decide_after_release(confirmed, settled, entered)
    }
}

pub trait ReadHoldFixture {
    fn hold_read_with_watchdog(
        &self,
        lifetime: Duration,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> bool,
    ) -> Option<ReadLockHold>;
    fn hold_read_with_manual_watchdog(&self) -> Option<(ReadLockHold, impl FnOnce() + use<Self>)>;
}

impl ReadHoldFixture for Arc<RestoreCell> {
    fn hold_read_with_watchdog(
        &self,
        lifetime: Duration,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> bool,
    ) -> Option<ReadLockHold> {
        RestoreCell::hold_read_with_watchdog(self, lifetime, spawn)
    }

    fn hold_read_with_manual_watchdog(&self) -> Option<(ReadLockHold, impl FnOnce() + use<>)> {
        RestoreCell::hold_read_with_manual_watchdog(self)
    }
}
use cerebellum_computer::dispatch::RestoreOutcome;

pub fn restore_is_deciding(cell: &RestoreCell) -> bool {
    cell.inner().deciding.is_some()
}

pub fn restore_watch_holds(cell: &RestoreCell) -> bool {
    cell.inner().watch_holds
}

pub fn restore_watch_stopped(cell: &RestoreCell) -> bool {
    cell.pending_watch.stopped()
}

pub fn claim_restore_decision(cell: &RestoreCell) -> impl FnOnce() + '_ {
    let (claim, confirmed, host) = cell.take_host_to_decide().ok().unwrap();
    move || {
        let _claim = claim;
        cell.finish_decision(
            RestoreOutcome {
                restore: cell.failed().restore,
                input_coverage_unavailable: false,
                person_input_during_fronting: false,
                finished_at_ms: 0,
                restore_ms: None,
            },
            true,
            confirmed,
            0,
            host,
        );
    }
}

#[cfg(target_os = "linux")]
pub fn x11_restore_decision(
    cell: &RestoreCell,
    unavailable: bool,
    confirmed: bool,
    remedy: &str,
) -> RestoreDecided {
    use cerebellum_computer::platform::linux::input::bracket::X11RestoreDecision;

    let (_claim, _, host) = cell.take_host_to_decide().ok().unwrap();
    cell.complete_x11(
        X11RestoreDecision {
            outcome: RestoreOutcome {
                restore: cell.failed().restore,
                input_coverage_unavailable: unavailable,
                person_input_during_fronting: false,
                finished_at_ms: 0,
                restore_ms: None,
            },
            late: true,
            return_sent: confirmed,
            remedy: Some(remedy.into()),
        },
        Some(host),
    )
}
