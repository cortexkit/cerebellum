//! The target's focus is read in front, before each unit. The read is part of
//! the bounded interval, and what it leaves no time for isn't posted.

use super::*;

/// How the target answers for its focus.
#[derive(Default)]
pub(super) struct Focus {
    /// How long each answer takes.
    pub(super) takes_ms: u64,
    /// Refuse the check before this unit.
    pub(super) secure_from_unit: Option<usize>,
    /// The person clicks while the application answers.
    pub(super) person_clicks: bool,
    /// When each check was made, and the time it was given.
    pub(super) checks: Vec<(u64, u64)>,
}

pub(super) fn check(desk: &mut FakeDesk, left_ms: u64) -> Result<(), SequencePostFailure> {
    assert_eq!(desk.frontmost, Some(TARGET), "the focus is read in front");
    let now = desk.now;
    let next_unit = desk.posted.len();
    let focus = desk.focus.as_mut().unwrap();
    focus.checks.push((now, left_ms));
    let takes_ms = focus.takes_ms;
    let secure = focus.secure_from_unit.is_some_and(|unit| next_unit >= unit);
    if focus.person_clicks {
        desk.tap_events.push(SourcedInputEvent {
            source_unix_process_id: 0,
            detection_latency_ms: 1,
            platform_delivery_latency_ms: None,
        });
    }
    desk.advance(takes_ms);
    if secure {
        return Err(failure());
    }
    Ok(())
}

fn failure() -> SequencePostFailure {
    SequencePostFailure {
        posts_returned: 0,
        refusal: ProcessEventRefusal::WindowServerUnreadable {
            reason: "secure_field_focused".into(),
        },
        held_state: HeldStateDisposition::NoneHeld,
    }
}

fn desk(focus: Focus) -> FakeDesk {
    FakeDesk {
        focus: Some(focus),
        ..FakeDesk::new()
    }
}

fn checks(desk: &FakeDesk) -> &[(u64, u64)] {
    &desk.focus.as_ref().unwrap().checks
}

fn assert_nothing_posted_and_restored(desk: &FakeDesk, report: &BracketReport) {
    assert!(desk.posted.is_empty(), "{report:?}");
    assert_eq!(report.posts_returned, 0);
    assert_eq!(report.restore, RestoreStatus::Restored, "{report:?}");
    assert_eq!(desk.frontmost, Some(PREVIOUS));
}

#[test]
fn a_password_field_in_front_gets_nothing_and_the_previous_app_comes_back() {
    let mut desk = desk(Focus {
        secure_from_unit: Some(0),
        ..Focus::default()
    });
    let report = run(&mut desk, 1);
    assert_eq!(report.stop, Some(BracketStop::PostFailed(failure())));
    assert_nothing_posted_and_restored(&desk, &report);
}

#[test]
fn an_ordinary_focus_is_read_once_for_a_unit_that_is_then_posted() {
    let mut desk = desk(Focus {
        takes_ms: 3,
        ..Focus::default()
    });
    let report = run(&mut desk, 1);
    assert_eq!(report.stop, None, "{report:?}");
    assert_eq!(desk.posted, [0]);
    assert_eq!(checks(&desk).len(), 1);
}

/// The read may take all the time that the post and the restore don't need, and
/// the front still ends within its bound. An answer that comes later than that
/// makes the front longer by its own delay only, and nothing is posted.
#[test]
fn a_slow_answer_leaves_no_time_to_post_past_the_bound() {
    // A post that takes no time, so that every millisecond is the answer's.
    let desk = |focus| FakeDesk {
        unit_ms: 0,
        ..desk(focus)
    };
    let mut probe = desk(Focus::default());
    run(&mut probe, 1);
    let (_, left) = checks(&probe)[0];
    assert!((1..100).contains(&left), "{left}");

    let mut fits = desk(Focus {
        takes_ms: left,
        ..Focus::default()
    });
    let report = run(&mut fits, 1);
    assert_eq!(fits.posted, [0], "{report:?}");
    assert!(report.longest_fronted_interval_ms <= 100, "{report:?}");

    let mut late = desk(Focus {
        takes_ms: left + 1,
        ..Focus::default()
    });
    let report = run(&mut late, 1);
    assert_eq!(report.stop, Some(BracketStop::BoundExceeded));
    assert_nothing_posted_and_restored(&late, &report);
    assert!(report.longest_fronted_interval_ms <= 101, "{report:?}");
}

/// Text can move the focus itself, and each of its chunks has its own front.
#[test]
fn every_unit_of_a_long_text_has_a_check_of_its_own() {
    let mut long = desk(Focus::default());
    let report = run(&mut long, 60);
    assert_eq!(report.stop, None, "{report:?}");
    assert!(report.chunks > 1, "{report:?}");
    assert!(checks(&long).len() >= 60);
    assert!(long
        .fronted_intervals
        .iter()
        .all(|interval| *interval <= 100));

    let mut moved = desk(Focus {
        secure_from_unit: Some(2),
        ..Focus::default()
    });
    let report = run(&mut moved, 60);
    assert_eq!(moved.posted, [0, 1], "{report:?}");
    assert_eq!(report.stop, Some(BracketStop::PostFailed(failure())));
    assert_eq!(moved.frontmost, Some(PREVIOUS));
}

#[test]
fn only_the_front_that_posts_reads_the_focus() {
    let mut cold = desk(Focus {
        secure_from_unit: Some(0),
        ..Focus::default()
    });
    cold.restore_latencies = latency::RestoreLatencies::new();
    let predictor = RestorePredictor::open(None);
    let report = run_fronting_bracket_with_predictor(
        &mut cold,
        &mut UserIdleEstimator::new(),
        plan(1),
        FrontingAdmission {
            app_use_fronting_admitted: true,
        },
        &|| false,
        Some(&predictor),
    )
    .report;
    assert_eq!(report.chunks, 2, "{report:?}");
    assert_eq!(report.stop, Some(BracketStop::PostFailed(failure())));
    assert_nothing_posted_and_restored(&cold, &report);
    let [(checked_at, _)] = checks(&cold) else {
        panic!("one check: {:?}", checks(&cold));
    };
    assert!(*checked_at > cold.front_request_times[2], "{report:?}");
}

#[test]
fn a_person_or_a_cancel_during_the_check_stops_before_the_post() {
    let mut clicked = desk(Focus {
        person_clicks: true,
        ..Focus::default()
    });
    let report = run(&mut clicked, 1);
    assert!(
        matches!(
            &report.stop,
            Some(BracketStop::Aborted(abort)) if abort.reason == AbortReason::UserSeizedControl
        ),
        "{report:?}"
    );
    assert_nothing_posted_and_restored(&clicked, &report);

    let mut slow = desk(Focus {
        takes_ms: 1,
        ..Focus::default()
    });
    // Asked once before the front, while it lands, and after the check.
    let asked = std::cell::Cell::new(0);
    let mut probe = desk(Focus::default());
    run_fronting_bracket(&mut probe, &mut UserIdleEstimator::new(), plan(1), &|| {
        asked.set(asked.get() + 1);
        false
    });
    let last = asked.replace(0);
    let report = run_fronting_bracket(&mut slow, &mut UserIdleEstimator::new(), plan(1), &|| {
        asked.set(asked.get() + 1);
        asked.get() >= last
    });
    assert_eq!(report.stop, Some(BracketStop::Cancelled), "{report:?}");
    assert_nothing_posted_and_restored(&slow, &report);
}
