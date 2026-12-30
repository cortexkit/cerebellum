//! Decision tables for fronting and exclusion between competing fronts.

use super::fronting::*;
use super::*;
use cerebellum_computer::dispatch::{
    not_fronted_reason, FrontingStop, NotFrontedReason, RestoreStatus,
};
use cerebellum_computer::dispatch::{IdleGateRefusal, OBSERVED_DISPATCH_IDLE_MS};
use cerebellum_core::config::AppUse;
use cerebellum_permissions::cancel_handle::CancelHandle;
use std::time::Duration;

// ---------------------------------------------------------------------------
// The decision table
// ---------------------------------------------------------------------------

fn admission(mode: AppUse, attended: bool, admitted: bool, takeover_held: bool) -> Admission {
    Admission {
        mode,
        attended,
        app_use_fronting_admitted: admitted,
        // A build carrying the app-use review carries the takeover review
        // too; a build without it is tested with the bracket admitted, as
        // today's release builds are.
        bracket_admitted: true,
        takeover_held,
        agent_run: false,
    }
}

/// How mode, attendance and reviews admit one-way fronts, chords and pictures.
#[test]
fn mode_attendance_and_admission_decide_takeover_chords_and_fronting() {
    for mode in [AppUse::Foreground, AppUse::Background] {
        for attended in [true, false] {
            for admitted in [true, false] {
                let without_takeover = admission(mode, attended, admitted, false);
                let case = format!("{mode:?} attended={attended} admitted={admitted}");

                // Fronting outside the takeover bracket: only attended and
                // admitted, and otherwise the reason says which.
                let expected = match (attended, admitted) {
                    (false, _) => Err(FrontingStop::Unattended),
                    (true, false) => Err(FrontingStop::FrontingNotAdmitted),
                    (true, true) => Ok(()),
                };
                assert_eq!(without_takeover.may_front(), expected, "{case}");

                // A Command chord to a background application.
                let route = chord_route(without_takeover, false, true, false);
                let expected = match (attended, admitted) {
                    (false, _) => ChordRoute::Refuse(ChordRefusal::TakeoverNotForFlows),
                    (true, true) => ChordRoute::FrontWithAppGrant,
                    (true, false) => ChordRoute::Refuse(ChordRefusal::ModifierChordNeedsForeground),
                };
                assert_eq!(route, expected, "{case}");
                if attended && admitted {
                    assert_ne!(
                        route,
                        ChordRoute::Refuse(ChordRefusal::ModifierChordNeedsForeground),
                        "an attended, admitted session never answers \
                         modifier_chord_needs_foreground: {case}"
                    );
                }
                // Plain typing and a frontmost target never front.
                assert_eq!(
                    chord_route(without_takeover, false, false, false),
                    ChordRoute::PerProcess
                );
                assert_eq!(
                    chord_route(without_takeover, true, true, false),
                    ChordRoute::PerProcess
                );

                // A picture fronted under the app grant needs the app-use
                // review itself, not only the takeover bracket's review.
                assert_eq!(
                    without_takeover.may_front_image().is_ok(),
                    attended && admitted,
                    "{case}"
                );
                let no_bracket = Admission {
                    bracket_admitted: false,
                    ..without_takeover
                };
                assert!(
                    no_bracket.may_front_image().is_err(),
                    "{case} without bracket review"
                );
                // An older agent run cannot ask a person, so it never fronts
                // a picture, even with a standing app grant and no flow.
                let agent_run = Admission {
                    agent_run: true,
                    ..without_takeover
                };
                assert_eq!(
                    agent_run.may_front_image(),
                    Err(FrontingStop::Unattended),
                    "{case} agent run"
                );
            }
        }
    }
    // A build without the app-use review keeps today's takeover rules.
    let held = admission(AppUse::Background, true, false, true);
    assert_eq!(
        chord_route(held, false, true, false),
        ChordRoute::TakeoverBracket
    );
    let unreviewed = Admission {
        bracket_admitted: false,
        ..held
    };
    assert_eq!(
        chord_route(unreviewed, false, true, false),
        ChordRoute::Refuse(ChordRefusal::KeystrokesNeedForeground)
    );
}

/// A system shortcut, which acts outside the application, takes the
/// takeover route in every case: frontmost or not, and whether or not this
/// build fronts under the app grant. A chord acting inside the application,
/// destructive or not, keeps the app grant's route.
#[test]
fn system_wide_chords_take_the_takeover_route_and_in_app_chords_keep_the_app_grant() {
    for mode in [AppUse::Foreground, AppUse::Background] {
        for admitted in [true, false] {
            for frontmost in [true, false] {
                let case = format!("{mode:?} admitted={admitted} frontmost={frontmost}");
                let without = admission(mode, true, admitted, false);
                let held = admission(mode, true, admitted, true);
                assert_eq!(
                    chord_route(without, frontmost, true, true),
                    ChordRoute::Refuse(ChordRefusal::ModifierChordNeedsForeground),
                    "a system shortcut without takeover: {case}"
                );
                assert_eq!(
                    chord_route(held, frontmost, true, true),
                    ChordRoute::TakeoverBracket,
                    "a system shortcut with takeover: {case}"
                );
                assert_eq!(
                    chord_route(
                        Admission {
                            bracket_admitted: false,
                            ..held
                        },
                        frontmost,
                        true,
                        true
                    ),
                    ChordRoute::Refuse(ChordRefusal::KeystrokesNeedForeground),
                    "a system shortcut in a build without the takeover review: {case}"
                );
                assert_eq!(
                    chord_route(
                        admission(mode, false, admitted, true),
                        frontmost,
                        true,
                        true
                    ),
                    ChordRoute::Refuse(ChordRefusal::TakeoverNotForFlows),
                    "a system shortcut in an unattended session: {case}"
                );
                // An in-app chord, such as Command-Q, keeps today's route.
                let in_app = if frontmost {
                    ChordRoute::PerProcess
                } else if admitted {
                    ChordRoute::FrontWithAppGrant
                } else {
                    ChordRoute::Refuse(ChordRefusal::ModifierChordNeedsForeground)
                };
                assert_eq!(
                    chord_route(without, frontmost, true, false),
                    in_app,
                    "{case}"
                );
            }
        }
    }
}

/// Each `fronting.restore` value and every reason the reply can carry
/// appear on the wire as the vocabulary names them.
#[test]
fn every_restore_value_and_reason_reaches_the_reply() {
    let cases = [
        (
            Fronting::untouched(AppUse::Background),
            "not_needed",
            "none",
        ),
        (
            Fronting::untouched(AppUse::Foreground),
            "not_needed",
            "foreground_mode",
        ),
        (
            Fronting::one_way(AppUse::Foreground),
            "left_in_front",
            "foreground_mode",
        ),
        (
            Fronting::temporary(
                AppUse::Background,
                Purpose::NeedsFront,
                RestoreStatus::Restored,
                true,
            ),
            "restored",
            "needs_front",
        ),
        (
            Fronting::temporary(
                AppUse::Background,
                Purpose::NeedsFront,
                RestoreStatus::SkippedPerson { now_front: Some(3) },
                true,
            ),
            "skipped_person",
            "needs_front",
        ),
        (
            Fronting::temporary(
                AppUse::Background,
                Purpose::NeedsFront,
                RestoreStatus::Failed {
                    left_in_front: Some(4),
                },
                false,
            ),
            "failed",
            "needs_front",
        ),
    ];
    for (fronting, restore, purpose) in cases {
        let value = fronting.to_value();
        assert_eq!(value["restore"], restore, "{value}");
        assert_eq!(value["purpose"], purpose, "{value}");
    }
    let stops = [
        FrontingStop::HeldInputUnconfirmed,
        FrontingStop::PersonChangedTarget,
        FrontingStop::ObserverUnavailable,
        FrontingStop::AdministratorWindow,
        FrontingStop::IdleGateRefused(IdleGateRefusal::BelowThreshold {
            threshold_ms: OBSERVED_DISPATCH_IDLE_MS,
            hid_idle_ms: 1,
            user_idle_ms: 1,
        }),
        FrontingStop::PreviousUnknown,
        FrontingStop::FrontFailed,
        FrontingStop::Cancelled,
        FrontingStop::FrontingLockTimedOut,
        FrontingStop::Unattended,
        FrontingStop::FrontingNotAdmitted,
        FrontingStop::TargetNotRead,
    ];
    let mut seen = std::collections::BTreeSet::new();
    for stop in stops {
        let value = Fronting::stopped(AppUse::Foreground, Purpose::ForegroundMode, stop).to_value();
        assert_eq!(value["fronted"], false);
        seen.insert(value["not_fronted_reason"].as_str().unwrap().to_owned());
    }
    let all: std::collections::BTreeSet<_> = NotFrontedReason::ALL
        .iter()
        .map(|reason| reason.as_str().to_owned())
        .collect();
    assert_eq!(seen, all, "every reason has a stop that produces it");
}

/// A `not_fronted` refusal, and replies carrying each kind of `fronting`,
/// pass every listed action's frozen result schema as withholding
/// enforcement checks it.
#[test]
fn fronting_replies_pass_the_frozen_result_schemas() {
    let refused = not_fronted_reply(Fronting::stopped(
        AppUse::Foreground,
        Purpose::ForegroundMode,
        FrontingStop::FrontingLockTimedOut,
    ));
    for capability in [
        "computer.read_state",
        "computer.press_element",
        "computer.press_point",
        "computer.write_text",
        "computer.open_app",
    ] {
        cerebellum_computer::platform::vocabulary::validate_capability_result(capability, &refused)
            .unwrap_or_else(|error| panic!("{capability}: {error:?}"));
    }
    let mut completed = json!({"outcome": "completed"});
    Fronting::temporary(
        AppUse::Background,
        Purpose::NeedsFront,
        RestoreStatus::SkippedPerson { now_front: None },
        true,
    )
    .apply(&mut completed);
    completed["fronting_bound_exceeded"] = json!(true);
    cerebellum_computer::platform::vocabulary::validate_capability_result(
        "computer.press_element",
        &completed,
    )
    .unwrap();
}

// ---------------------------------------------------------------------------
// The fronting lock
// ---------------------------------------------------------------------------

/// A caller queued behind a front takes the lock as soon as that front's
/// restore decision releases it, and one queued behind a front that holds
/// it past the limit stops `fronting_busy` at exactly the limit.
#[tokio::test(start_paused = true)]
async fn the_fronting_lock_serializes_fronts_and_stops_busy_at_its_limit() {
    let lock = FrontingLock::isolated();
    let cancel = CancelHandle::pending();

    let held = lock.take(&cancel).await.unwrap();
    let release_at = tokio::time::Instant::now() + Duration::from_millis(600);
    tokio::spawn(async move {
        tokio::time::sleep_until(release_at).await;
        drop(held);
    });
    let queued = tokio::time::Instant::now();
    let taken = lock.take(&cancel).await;
    assert!(taken.is_ok(), "taken once the first front released it");
    assert_eq!(queued.elapsed(), Duration::from_millis(600));
    drop(taken);

    let _held = lock.take(&cancel).await.unwrap();
    let queued = tokio::time::Instant::now();
    assert_eq!(
        lock.take(&cancel).await.err(),
        Some(FrontingStop::FrontingLockTimedOut)
    );
    assert_eq!(
        queued.elapsed(),
        Duration::from_millis(crate::computer_capability::budgets::FRONTING_LOCK_WAIT_MS)
    );
    assert_eq!(
        not_fronted_reason(FrontingStop::FrontingLockTimedOut),
        NotFrontedReason::FrontingBusy
    );
}

/// A cancel while waiting for the lock stops the wait at once.
#[tokio::test(start_paused = true)]
async fn a_cancel_while_waiting_for_the_lock_stops_at_once() {
    let lock = FrontingLock::isolated();
    let cancel = CancelHandle::pending();
    let _held = lock.take(&cancel).await.unwrap();
    let waiter = {
        let lock = lock.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { lock.take(&cancel).await.err() })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = tokio::time::Instant::now();
    cancel.cancel();
    assert_eq!(waiter.await.unwrap(), Some(FrontingStop::Cancelled));
    assert_eq!(started.elapsed(), Duration::ZERO);
}
