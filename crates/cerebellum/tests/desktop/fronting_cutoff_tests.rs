//! The bound of an app-use front, run through the real hooks and restore
//! cell. The bracket's own thread is the one owner of the front: nothing
//! restores while it is still busy, it restores exactly once when it comes
//! back, a unit that may hold a key is never restored under, and a front
//! write stalled past the deadline leaves the restore to the late watch.

use super::*;
use cerebellum_computer::dispatch::BracketPlan;
use cerebellum_computer::fronting_clock::{advance, now, FakeClock};
use std::time::Instant;

/// The production bracket bound, in milliseconds.
const BOUND_MS: u64 = cerebellum::computer_capability::budgets::FRONTING_BRACKET_MS;

fn cutoff_screen() -> Screen {
    Screen {
        advances_cutoff: true,
        ..Screen::new(&mail_desk())
    }
}

fn app_use_hooks() -> (CellHooks, Arc<std::sync::atomic::AtomicUsize>) {
    app_use_hooks_under(under_terminal())
}

fn app_use_hooks_under(
    terminal: Arc<cerebellum::TerminalArbiter>,
) -> (CellHooks, Arc<std::sync::atomic::AtomicUsize>) {
    let releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hooks = CellHooks::new(scripted_background_obligation(
        terminal,
        Some(Box::new(CountedLock(Arc::clone(&releases)))),
        "Mail".into(),
        cerebellum::computer_capability::restore::FrontingPurpose::NeedsFront,
        true,
    ));
    (hooks, releases)
}

fn lock_releases(releases: &std::sync::atomic::AtomicUsize) -> usize {
    releases.load(std::sync::atomic::Ordering::SeqCst)
}

fn plan() -> BracketPlan {
    BracketPlan {
        target_pid: TARGET,
        units: 1,
        maximum_interval_ms: BOUND_MS,
        maximum_seize_detection_latency_ms: 50,
    }
}

fn restores(screen: &Screen) -> usize {
    let restore = format!("restore:{PREVIOUS}");
    screen
        .log()
        .iter()
        .filter(|entry| **entry == restore)
        .count()
}

/// Model a read that returns just into the reserve, leaving the owner time
/// to request its restore. Charge the read to the fake screen as well, so
/// its elapsed time would show up if it were included in the restore sample.
fn finish_read_just_inside_reserve(screen: &Screen, hooks: &CellHooks) {
    let reserve = hooks.picture_wait_until().expect("bounded read");
    let wait = reserve.duration_since(now());
    screen.advance(u64::try_from(wait.as_millis()).unwrap() + 2);
}

#[test]
fn a_picture_read_blocked_past_the_reserve_start_is_restored_by_its_owner_exactly_once() {
    let screen = cutoff_screen();
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let reader = screen.clone();
    let blocked = hooks.clone();
    let mut restored_while_reading = None;
    let mut read = || {
        finish_read_just_inside_reserve(&reader, &blocked);
        restored_while_reading = Some(restores(&reader) > 0);
    };
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            Some(&mut read),
        )
    });
    assert_eq!(
        restored_while_reading,
        Some(false),
        "nothing restores while the owner is still in its read: {:?}",
        screen.log()
    );
    assert!(outcome.report.restore_started_by_cutoff);
    assert_eq!(outcome.report.restore, RestoreStatus::Restored);
    assert_eq!(restores(&screen), 1, "one restore: {:?}", screen.log());
    assert_eq!(screen.frontmost(), Some(PREVIOUS));
    let end = hooks.end();
    assert_eq!(
        for_tests::fronting::recorded_restore(&end)
            .and_then(|cell| cell.decided())
            .map(|d| d.restore),
        Some(RestoreStatus::Restored),
        "the cell holds the owner's one decision"
    );
    assert_eq!(lock_releases(&releases), 1, "the lock was released once");
}

#[test]
fn a_unit_that_may_hold_a_key_past_the_bound_is_never_restored_under() {
    let screen = cutoff_screen();
    // The fake chord does not check the cutoff at each of its posts, so the
    // bracket counts the whole unit as holding a key.
    screen.state().post_blocks_ms = 3 * BOUND_MS;
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            None,
        )
    });
    let log = screen.log();
    assert_eq!(
        log,
        [
            format!("front:{TARGET}"),
            "post".to_owned(),
            "post-done".to_owned(),
            format!("restore:{PREVIOUS}"),
        ],
        "the restore waited for the unit"
    );
    // Held through the deadline: the restore follows the release without
    // one, rather than being refused.
    assert!(outcome.report.restore_started_by_cutoff);
    assert_eq!(outcome.report.restore, RestoreStatus::Restored);
    assert_eq!(lock_releases(&releases), 1);
}

#[test]
fn a_bracket_inside_its_bound_restores_itself_and_nothing_restores_after_it() {
    let screen = cutoff_screen();
    let terminal = under_terminal();
    let (hooks, _releases) = app_use_hooks_under(Arc::clone(&terminal));
    let mut boxed = boxed_hooks(&hooks);
    let clock = FakeClock::frozen();
    let outcome = clock.run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            None,
        )
    });
    assert!(!outcome.report.restore_started_by_cutoff);
    assert_eq!(outcome.report.units_posted, 1);
    assert_eq!(restores(&screen), 1);
    clock.run(|| {
        assert!(advance(Duration::from_millis(2 * BOUND_MS)));
        let cell = hooks.cell().expect("registered");
        assert!(
            !cell.late_watch_pending(),
            "the owner left no second restore to run"
        );
        terminal.start_late_fronting(Some(&cell));
    });
    assert_eq!(restores(&screen), 1, "nothing restored after the bracket");
}

/// When the restore was first requested, measured from `started`.
fn first_restore_after(screen: &Screen, started: Instant) -> Duration {
    screen
        .state()
        .restore_requested_at
        .first()
        .map(|at| at.saturating_duration_since(started))
        .expect("a restore was requested")
}

#[test]
fn a_slow_registration_does_not_move_the_cutoff_past_the_bound() {
    let screen = cutoff_screen();
    // Registration takes 80 ms of the 200 ms bound. The reserve counts from the
    // stamp made before it, not from when registration returned.
    screen.state().register_blocks_ms = BOUND_MS * 2 / 5;
    let (hooks, _releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let blocked = hooks.clone();
    let mut read = || finish_read_just_inside_reserve(&screen, &blocked);
    let clock = FakeClock::frozen();
    let started = clock.now();
    let outcome = clock.run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            Some(&mut read),
        )
    });
    assert_eq!(
        hooks.cutoff().and_then(|gate| gate.deadline()),
        Some(started + Duration::from_millis(BOUND_MS)),
        "the deadline is stamped before registration"
    );
    let restored_after = first_restore_after(&screen, started);
    assert!(
        restored_after <= Duration::from_millis(BOUND_MS),
        "the restore was requested {restored_after:?} after the bracket began, past the bound"
    );
    assert!(outcome.report.restore_started_by_cutoff);
    assert_eq!(restores(&screen), 1, "{:?}", screen.log());
}

#[test]
fn a_registration_that_outlasts_the_bound_fronts_nothing() {
    let screen = cutoff_screen();
    screen.state().register_blocks_ms = BOUND_MS * 3 / 2;
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            None,
        )
    });
    assert!(
        !screen.log().iter().any(|entry| entry.starts_with("front:")),
        "the bound passed before the front was requested: {:?}",
        screen.log()
    );
    assert_eq!(outcome.report.units_posted, 0);
    assert_eq!(outcome.report.restore, RestoreStatus::NotNeeded);
    assert_eq!(lock_releases(&releases), 1);
}

#[test]
fn a_front_write_stalled_past_the_deadline_hands_the_restore_to_the_late_watch() {
    let screen = cutoff_screen();
    // The activation request blocks well past the bound, as a native stall
    // the cap on the target's messages cannot cut short.
    screen.state().front_blocks_ms = 2 * BOUND_MS;
    screen.state().front_ignores_cap = true;
    let terminal = under_terminal();
    let (hooks, releases) = app_use_hooks_under(Arc::clone(&terminal));
    let mut boxed = boxed_hooks(&hooks);
    let expired = cerebellum::computer_capability::restore::restore_preparation::expired_writes();
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            None,
        )
    });
    let log = screen.log();
    assert_eq!(
        log,
        [format!("front:{TARGET}"), "front-returned".to_owned()],
        "the owner, back past the deadline, writes no restore of its own"
    );
    assert!(matches!(
        outcome.report.restore,
        RestoreStatus::Failed { .. }
    ));
    assert!(
        cerebellum::computer_capability::restore::restore_preparation::expired_writes() > expired
    );
    assert!(outcome.report.restore_started_by_cutoff);
    assert_eq!(outcome.report.units_posted, 0);
    // The late watch is owed the restore, and keeps the fronting lock until
    // it has run.
    let cell = hooks.cell().expect("registered");
    assert!(cell.late_watch_pending(), "{log:?}");
    assert_eq!(lock_releases(&releases), 0);

    // In production the terminal's cleanup starts the late watch as the
    // call's reply goes out; here `terminal.start_late_fronting` starts it
    // by hand. The watch restores through the platform handle the restore
    // obligation kept, using the previous application's identity as bound
    // before the front, never a fresh lookup.
    screen.state().restore_needs_remembered_previous = true;
    terminal.start_late_fronting(Some(&cell));
    let give_up = Instant::now() + HANG_GUARD;
    while lock_releases(&releases) == 0 && Instant::now() < give_up {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(lock_releases(&releases), 1, "the watch ran and ended");
    assert_eq!(
        restores(&screen),
        1,
        "the watch restored: {:?}",
        screen.log()
    );
    let state = screen.state();
    assert_eq!(state.remembered_previous, Some(PREVIOUS));
    assert_eq!(state.remember_calls, 1, "bound once, before the front");
}

#[test]
fn a_hung_target_front_write_is_capped_at_the_reserve_start_and_the_restore_is_made_by_the_deadline(
) {
    let screen = cutoff_screen();
    // The target does not answer its front write for far longer than the
    // bound; its messaging timeout is what ends the wait.
    screen.state().front_blocks_ms = 30 * BOUND_MS;
    let (hooks, _releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let clock = FakeClock::frozen();
    let started = clock.now();
    let outcome = clock.run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            None,
        )
    });
    assert_eq!(
        screen.log(),
        [
            format!("front:{TARGET}"),
            "front-timed-out".to_owned(),
            format!("restore:{PREVIOUS}"),
        ],
        "the hung write gave up at the cap, then the owner restored"
    );
    let restored_after = first_restore_after(&screen, started);
    assert!(
        restored_after <= Duration::from_millis(BOUND_MS),
        "restore requested {restored_after:?} after the bracket began, past the deadline"
    );
    assert_eq!(outcome.report.units_posted, 0);
    assert!(
        screen.state().target_wait_until.is_none(),
        "the cap is lifted once the restore begins"
    );
}

#[test]
fn an_already_frontmost_picture_runs_with_a_fence_and_a_bounded_hold() {
    let screen = cutoff_screen();
    screen.desk.state().frontmost = Some(TARGET);
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let mut read_ran = false;
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            Some(&mut || {
                read_ran = true;
                assert!(
                    hooks.picture_may_acquire(),
                    "an in-time picture is admitted"
                );
                let cell = hooks.cell().expect("a no-switch read owns a cell");
                let (_hold, expire) = cell.hold_read_with_manual_watchdog().unwrap();
                let expires_at = now() + Duration::from_millis(2 * BOUND_MS);
                finish_read_just_inside_reserve(&screen, &hooks);
                assert!(!hooks.picture_may_acquire(), "native acquisition is fenced");
                assert_eq!(
                    lock_releases(&releases),
                    0,
                    "held while capture is still within its lifetime"
                );
                assert!(advance(expires_at.duration_since(now())));
                expire();
                assert_eq!(
                    lock_releases(&releases),
                    1,
                    "the watchdog lets another front proceed"
                );
            }),
        )
    });
    assert!(read_ran);
    assert!(hooks.cutoff_fired(), "the read ended past its cutoff");
    assert_eq!(outcome.report.restore, RestoreStatus::NotNeeded);
    assert!(!outcome.report.restore_started_by_cutoff);
    assert!(
        screen.log().is_empty(),
        "neither a front nor a restore was requested"
    );
    assert_eq!(screen.frontmost(), Some(TARGET));
    assert_eq!(lock_releases(&releases), 1);
}

#[test]
fn a_picture_read_past_admission_when_the_cutoff_passes_keeps_the_lock_and_acquires_nothing() {
    let screen = cutoff_screen();
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let reader = hooks.clone();
    let mut released_during_read = None;
    let mut acquired = true;
    // As a fronted picture read does: hold the lock, pass admission, block
    // in the visibility inspection, then ask the fence right before the
    // pixels would be requested.
    let mut read = || {
        let cell = reader.cell().expect("registered");
        let (_hold, _watchdog) = cell.hold_read_with_manual_watchdog().expect("bounded hold");
        assert!(reader.picture_may_acquire(), "the read passed admission");
        finish_read_just_inside_reserve(&screen, &reader);
        released_during_read = Some(lock_releases(&releases));
        acquired = reader.picture_may_acquire();
    };
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            Some(&mut read),
        )
    });
    assert!(outcome.report.restore_started_by_cutoff);
    assert_eq!(restores(&screen), 1, "{:?}", screen.log());
    assert_eq!(
        released_during_read,
        Some(0),
        "the fronting lock is not released under a read in flight"
    );
    assert!(!acquired, "no pixels are acquired once the reserve started");
    assert_eq!(
        lock_releases(&releases),
        1,
        "released once the read returned and the restore was decided"
    );
}

#[test]
fn a_picture_read_inside_the_bound_may_acquire() {
    let screen = cutoff_screen();
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let reader = hooks.clone();
    let mut acquired = false;
    let mut read = || {
        let cell = reader.cell().expect("registered");
        let (_hold, _watchdog) = cell.hold_read_with_manual_watchdog().expect("bounded hold");
        acquired = reader.picture_may_acquire();
    };
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            Some(&mut read),
        )
    });
    assert!(acquired);
    assert!(!outcome.report.restore_started_by_cutoff);
    assert_eq!(outcome.report.restore, RestoreStatus::Restored);
    assert_eq!(lock_releases(&releases), 1);
}

#[test]
fn a_restore_after_a_long_read_is_sampled_at_its_own_cost_not_the_readers_wait() {
    let screen = cutoff_screen();
    {
        // The first request to put the previous application back is ignored,
        // so the restore takes its fallback after the fallback delay.
        let mut state = screen.state();
        state.restores_ignored = 1;
        state.fallback_works = true;
    }
    let (hooks, _releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let blocked = hooks.clone();
    let mut read_returned_at = None;
    let mut read = || {
        finish_read_just_inside_reserve(&screen, &blocked);
        read_returned_at = Some(now());
    };
    let clock = FakeClock::frozen();
    let outcome = clock.run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            Some(&mut read),
        )
    });
    assert!(outcome.report.restore_started_by_cutoff);
    assert_eq!(outcome.report.restore, RestoreStatus::Restored);
    let sampled = screen.state().measured_restore_ms;
    assert!(
        sampled >= Some(cerebellum_computer::dispatch::RESTORE_FALLBACK_AFTER_MS),
        "the restore took at least the fallback delay, but was sampled at {sampled:?}"
    );
    assert_eq!(
        sampled.map(Duration::from_millis),
        Some(clock.now() - read_returned_at.expect("the picture read returned")),
        "the sample starts after the read's wait"
    );
}

#[test]
fn a_picture_may_not_acquire_once_the_reserve_starts_whatever_the_owner_is_doing() {
    let screen = cutoff_screen();
    let (hooks, _releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    FakeClock::frozen().run(|| {
        let gate = Arc::new(cerebellum_computer::dispatch::CutoffGate::new());
        let started = now();
        gate.set_bound(
            started + Duration::from_millis(50),
            started + Duration::from_millis(BOUND_MS),
        );
        assert!(boxed.register(
            PREVIOUS,
            TARGET,
            Box::new(FakeRestore(screen.clone())),
            &gate
        ));
        assert!(hooks.picture_may_acquire(), "inside the bound");
        // The owner is busy elsewhere; the clock alone closes the fence.
        assert!(advance(Duration::from_millis(50)));
        assert!(!hooks.picture_may_acquire());
    });
}

#[test]
fn definitive_native_denial_completes_the_obligation_without_a_late_watch() {
    let screen = cutoff_screen();
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let gate = Arc::new(cerebellum_computer::dispatch::CutoffGate::new());
    assert!(boxed.register(
        PREVIOUS,
        TARGET,
        Box::new(FakeRestore(screen.clone())),
        &gate
    ));
    assert!(boxed
        .begin_front_attempt(0, boxed.front_permission().unwrap())
        .is_some());
    boxed.front_attempt_denied();
    boxed.front_attempt_returned();
    assert_eq!(boxed.decide_restore().restore, RestoreStatus::NotNeeded);
    assert_eq!(
        for_tests::fronting::was_front_refused(&hooks.peek()),
        Some(FrontingStop::FrontFailed)
    );
    assert!(!hooks.cell().unwrap().late_watch_pending());
    assert_eq!(lock_releases(&releases), 1);
    assert_eq!(restores(&screen), 0);
}

#[test]
fn accepted_but_unconfirmed_native_request_keeps_pending_activation_cleanup() {
    let screen = cutoff_screen();
    FakeClock::frozen().run(|| {
        let (hooks, releases) = app_use_hooks();
        let mut boxed = boxed_hooks(&hooks);
        let gate = Arc::new(cerebellum_computer::dispatch::CutoffGate::new());
        let deadline = now() + Duration::from_millis(BOUND_MS);
        gate.set_bound(deadline, deadline);
        assert!(boxed.register(
            PREVIOUS,
            TARGET,
            Box::new(FakeRestore(screen.clone())),
            &gate
        ));
        assert!(boxed
            .begin_front_attempt(0, boxed.front_permission().unwrap())
            .is_some());
        boxed.front_attempt_returned();
        assert!(advance(Duration::from_millis(BOUND_MS + 1)));
        assert!(matches!(
            boxed.decide_restore().restore,
            RestoreStatus::Failed { .. }
        ));
        assert!(hooks.cell().unwrap().late_watch_pending());
        assert_eq!(lock_releases(&releases), 0);
        assert_eq!(restores(&screen), 0);
    });
}

/// A picture of window 77, as a read that retained window 77 would release.
fn picture_of_window_77() -> cerebellum_computer::app_state::image::ReleasedImage {
    use cerebellum_computer::app_state::image::{ImageMapping, ReleasedImage};
    ReleasedImage {
        window_id: "77".into(),
        window_frame: [0.0, 0.0, 8.0, 8.0],
        jpeg: Vec::new(),
        width_px: 8,
        height_px: 8,
        mapping: ImageMapping::for_window((0.0, 0.0), (8.0, 8.0), (8, 8), (8, 8)).unwrap(),
    }
}

fn may_recognize(end: &HookedEnd) -> bool {
    cerebellum_desktop::for_tests::picture_text::released_picture_is_eligible(
        &picture_of_window_77(),
        77,
        Some(end),
        None,
    )
}

/// When the target is already frontmost, the picture read switches nothing
/// and restores nothing. That picture holds nobody else's application
/// behind the target, so it may be recognized, and the reply reports that
/// no front was needed, not that one was cancelled.
#[test]
fn an_already_frontmost_picture_may_be_recognized_and_reports_no_front() {
    let screen = cutoff_screen();
    screen.desk.state().frontmost = Some(TARGET);
    let (hooks, releases) = app_use_hooks();
    let mut boxed = boxed_hooks(&hooks);
    let mut read_ran = false;
    let outcome = FakeClock::frozen().run(|| {
        cerebellum_computer::platform::run_hooked_fronted(
            &mut FakeBracket(screen.clone()),
            &mut UserIdleEstimator::new(),
            plan(),
            &|| false,
            boxed.as_mut(),
            Some(&mut || read_ran = true),
        )
    });
    assert!(read_ran);
    assert_eq!(outcome.report.restore, RestoreStatus::NotNeeded);
    assert!(screen.log().is_empty(), "{:?}", screen.log());
    let end = hooks.end();
    let decided =
        for_tests::fronting::decided_fronting(&end).expect("the no-switch obligation was decided");
    assert_eq!(decided.restore, RestoreStatus::NotNeeded);
    assert!(!decided.front_requested);
    assert_eq!(lock_releases(&releases), 1);
    assert!(
        may_recognize(&end),
        "an already-frontmost picture qualifies"
    );
    let fronting = hooked_fronting(AppUse::Background, Purpose::NeedsFront, &end);
    let mut expected = Fronting::untouched(AppUse::Background);
    expected.purpose = Purpose::NeedsFront;
    assert_eq!(fronting, expected);
    assert!(fronting.to_value().get("not_fronted_reason").is_none());
}

/// A `not_needed` decision qualifies only when nothing was switched. The
/// same decision for an obligation registered over another application
/// (cleanup took it before the front) still withholds recognition and still
/// reports the front as cancelled.
#[test]
fn a_not_needed_decision_qualifies_only_when_the_target_was_already_frontmost() {
    let screen = cutoff_screen();
    let decided_end = |previous: u32| {
        let (hooks, releases) = app_use_hooks();
        let mut boxed = boxed_hooks(&hooks);
        let gate = Arc::new(cerebellum_computer::dispatch::CutoffGate::new());
        assert!(boxed.register(
            previous,
            TARGET,
            Box::new(FakeRestore(screen.clone())),
            &gate
        ));
        assert_eq!(boxed.decide_restore().restore, RestoreStatus::NotNeeded);
        assert_eq!(lock_releases(&releases), 1);
        hooks.end()
    };
    let switched = decided_end(PREVIOUS);
    assert_eq!(for_tests::fronting::was_front_refused(&switched), None);
    assert!(!may_recognize(&switched), "a switch must be restored");
    assert_eq!(
        for_tests::fronting::refusal_reason(&hooked_fronting(
            AppUse::Background,
            Purpose::NeedsFront,
            &switched
        )),
        Some(cerebellum_computer::dispatch::NotFrontedReason::Cancelled)
    );
    let unswitched = decided_end(TARGET);
    assert_eq!(for_tests::fronting::was_front_refused(&unswitched), None);
    assert!(may_recognize(&unswitched), "nothing was switched");
    assert_eq!(restores(&screen), 0);
}
