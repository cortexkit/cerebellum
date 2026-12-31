use cerebellum_browser::for_tests::windows::{
    record_install_writability, record_unseen_job_processes,
};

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
    record_install_writability(Some(true), false);
    let after_writable = health_counts();
    assert!(
        after_writable[0] > before[0],
        "{before:?} {after_writable:?}"
    );
    record_install_writability(None, false);
    let after_unknown = health_counts();
    assert!(
        after_unknown[1] > after_writable[1],
        "{after_writable:?} {after_unknown:?}"
    );
    record_install_writability(Some(false), true);
    let after_bypass = health_counts();
    assert!(
        after_bypass[2] > after_unknown[2],
        "{after_unknown:?} {after_bypass:?}"
    );
}

#[test]
fn windows_job_teardown_unseen_processes_reach_health() {
    let count = || {
        let subc_protocol::session::ModuleControlResponse::HealthCheck {
            metrics: Some(metrics),
            ..
        } = crate::with_process_gauges(crate::HealthState::new().report())
        else {
            panic!("health reports metrics");
        };
        metrics["browserTeardownUnseenJobProcesses"]
            .as_u64()
            .expect("health reports a cumulative count")
    };
    let before = count();
    record_unseen_job_processes();
    // Other tests may also complete drains in this process.
    assert!(count() >= before + 2);
}
