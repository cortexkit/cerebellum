//! A shutdown that meets a close of the same browser which is still waiting.

use super::*;

#[test]
fn shutdown_cuts_another_terminalizers_huge_grace_and_joins_it() {
    shutdown_cuts_another_terminalizer_within(short_budget());
}

/// A stalled computer can wake the shutdown only after its deadline.
#[test]
fn a_shutdown_that_is_already_too_late_still_ends_another_terminalizers_browser() {
    shutdown_cuts_another_terminalizer_within(ShutdownBudget {
        total: Duration::ZERO,
        in_flight_wait_max: Duration::ZERO,
        cleanup_reserve: Duration::ZERO,
    });
}

fn shutdown_cuts_another_terminalizer_within(budget: ShutdownBudget) {
    let sessions = BrowserSessions::default();
    let mut clock = FakeClock::new();
    let switch = Arc::new(KillSwitch::default());
    let session = establish_test_browser(&sessions, "route", &clock, Gate::opened(), |browser| {
        browser.killer = Some(Arc::new(SwitchKiller(Arc::clone(&switch))));
        browser.exit_on_kill = Some(Arc::clone(&switch));
    });
    clock.advance(Duration::from_millis(config().browser_idle_timeout_ms));
    let mut huge_grace = config();
    // The 600s fake grace is ten HANG_GUARDs; the test checks that shutdown
    // cuts and joins it, not that host scheduling meets a short duration.
    huge_grace.termination_grace_period_ms = 600_000;
    let expiring = sessions.clone();
    let expiry = in_thread(move || expiring.expire_idle("route", &clock, &huge_grace));
    let deadline = Instant::now() + HANG_GUARD;
    while !session.events().contains(&"grace_wait") {
        assert!(
            Instant::now() < deadline,
            "the idle expiry never reached its grace wait"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    let sessions_for_shutdown = sessions.clone();
    let config_for_shutdown = config();
    let switch_for_timeout = Arc::clone(&switch);
    let (_, elapsed) = finish_before_guard(
        move || sessions_for_shutdown.teardown_all_within(&config_for_shutdown, budget),
        move || kill(&switch_for_timeout),
        "shutdown joining an existing terminalizer",
    );
    assert!(
        elapsed < HANG_GUARD,
        "shutdown exceeded its hang guard: {elapsed:?}"
    );
    let expiry_result = match expiry.recv_timeout(HANG_GUARD) {
        Ok(result) => result,
        Err(error) => {
            kill(&switch);
            panic!("the existing grace wait outlived shutdown's hang guard: {error}");
        }
    };
    assert!(expiry_result);
    assert_eq!(switch.fired.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(session.events(), ["graceful", "grace_wait", "reap"]);
    assert_eq!(session.released(), 1);
    assert_eq!(
        sessions.status("route", &FakeClock::new(), UNIX_EPOCH)["terminal_outcome"],
        "idle_expired"
    );
}
