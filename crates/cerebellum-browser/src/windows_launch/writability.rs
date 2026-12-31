//! Windows install writability is a recorded fact, not a launch condition.

pub use cerebellum_windows::writability::{inspect_install, InstallWritability};
use std::sync::atomic::{AtomicU64, Ordering};

static WRITABLE: AtomicU64 = AtomicU64::new(0);
static UNKNOWN: AtomicU64 = AtomicU64::new(0);
static MACHINE_INSTALL_BYPASSED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    pub(super) static TEST_RECORDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count a launch only once its browser is ready. Failed attempts and
/// offline checks do not contribute to health.
pub(super) fn record_ready_install_writability(
    writable: Option<bool>,
    machine_install_bypassed: bool,
) {
    #[cfg(test)]
    TEST_RECORDS.set(TEST_RECORDS.get() + 1);
    match writable {
        Some(true) => WRITABLE.fetch_add(1, Ordering::Relaxed),
        None => UNKNOWN.fetch_add(1, Ordering::Relaxed),
        Some(false) => 0,
    };
    if machine_install_bypassed {
        MACHINE_INSTALL_BYPASSED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Add the process-lifetime counts of launches that reached readiness to health.
/// A bypass means the launch used a different file ID from the first openable
/// native Program Files candidate, and that candidate's ACL snapshot read as
/// not writable to the evaluating token.
pub(crate) fn insert_health_metrics(metrics: &mut serde_json::Map<String, serde_json::Value>) {
    for (name, counter) in [
        ("browserInstallWritableLaunches", &WRITABLE),
        ("browserInstallWritabilityUnknownLaunches", &UNKNOWN),
        (
            "browserMachineInstallBypassedLaunches",
            &MACHINE_INSTALL_BYPASSED,
        ),
    ] {
        metrics.insert(name.into(), counter.load(Ordering::Relaxed).into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health_counts() -> [u64; 3] {
        let subc_protocol::session::ModuleControlResponse::HealthCheck {
            metrics: Some(serde_json::Value::Object(metrics)),
            ..
        } = crate::with_process_gauges(crate::HealthState::new().report())
        else {
            panic!("health reports metrics");
        };
        [
            "browserInstallWritableLaunches",
            "browserInstallWritabilityUnknownLaunches",
            "browserMachineInstallBypassedLaunches",
        ]
        .map(|name| {
            metrics
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_else(|| panic!("health has no {name} count"))
        })
    }

    #[test]
    fn windows_install_launch_counts_reach_health() {
        // Other tests in this process may launch too, and the counts only
        // grow, so each recorded launch must raise its own count by at least one.
        let before = health_counts();
        record_ready_install_writability(Some(true), false);
        let after_writable = health_counts();
        assert!(
            after_writable[0] > before[0],
            "{before:?} {after_writable:?}"
        );
        record_ready_install_writability(None, false);
        let after_unknown = health_counts();
        assert!(
            after_unknown[1] > after_writable[1],
            "{after_writable:?} {after_unknown:?}"
        );
        record_ready_install_writability(Some(false), true);
        let after_bypass = health_counts();
        assert!(
            after_bypass[2] > after_unknown[2],
            "{after_unknown:?} {after_bypass:?}"
        );
    }
}
