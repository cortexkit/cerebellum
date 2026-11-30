//! Windows install writability is a recorded fact, not a launch condition.

pub use cerebellum_windows::writability::{inspect_install, InstallWritability};
use std::sync::atomic::{AtomicU64, Ordering};

static WRITABLE: AtomicU64 = AtomicU64::new(0);
static UNKNOWN: AtomicU64 = AtomicU64::new(0);
static MACHINE_INSTALL_BYPASSED: AtomicU64 = AtomicU64::new(0);

/// Record once after the journal durably records the verified launch request,
/// including these measurements, and before process creation. Preparation
/// failures and offline probes do not contribute to health.
pub fn record_committed_install_writability(
    writability: InstallWritability,
    machine_install_bypassed: bool,
) {
    match writability {
        InstallWritability::Writable => WRITABLE.fetch_add(1, Ordering::Relaxed),
        InstallWritability::Unknown => UNKNOWN.fetch_add(1, Ordering::Relaxed),
        InstallWritability::NotWritable => 0,
    };
    if machine_install_bypassed {
        MACHINE_INSTALL_BYPASSED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Add the process-lifetime launch counts to a health reply:
/// `browserInstallWritableLaunches` (Chrome launched from an install that
/// programs running as this user can change), `browserInstallWritabilityUnknownLaunches`
/// (the install's access checks could not reach a conclusion), and
/// `browserMachineInstallBypassedLaunches` (a protected Program Files Chrome
/// existed but a different Chrome was launched).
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
        record_committed_install_writability(InstallWritability::Writable, false);
        let after_writable = health_counts();
        assert!(
            after_writable[0] > before[0],
            "{before:?} {after_writable:?}"
        );
        record_committed_install_writability(InstallWritability::Unknown, false);
        let after_unknown = health_counts();
        assert!(
            after_unknown[1] > after_writable[1],
            "{after_writable:?} {after_unknown:?}"
        );
        record_committed_install_writability(InstallWritability::NotWritable, true);
        let after_bypass = health_counts();
        assert!(
            after_bypass[2] > after_unknown[2],
            "{after_unknown:?} {after_bypass:?}"
        );
    }
}
