//! A fronted picture of a window under a clear full-screen window of the Dock
//! or of Notification Center: both are sampled before the front request and
//! after the restore, never while the target is in front.

use super::super::image_freshness::{
    FrontedPreparationError, ImageFreshnessSource, WindowVisibility,
};
use super::super::read_image::{capture, ImageReadPlan, ImageReadTrace};
use super::*;
use cerebellum_computer::app_state::image::{ImageDecision, ImageUnavailable};
use cerebellum_computer::capture::*;
use cerebellum_computer::platform::PermissionLiveness;
use cerebellum_macos::SystemOverlay;
use std::time::Instant;

const DOCK: u32 = 37;
const NOTIFICATIONS: u32 = 41;
const WINDOW: u32 = 77;

/// One sample: its pixels, how many are not fully transparent, and the
/// milliseconds after the test began at which it returned.
type Sample = Option<(usize, usize, u64)>;

#[derive(Clone, Copy)]
struct Scene {
    /// The Dock window found over the target while preparing.
    prepared: Option<u32>,
    /// The Dock window over the target while it is in front.
    in_front: Option<u32>,
    before: Sample,
    after: Sample,
    /// The two samples of Notification Center's window, if it lies over the
    /// target all the time.
    notifications: Option<[Sample; 2]>,
    /// The call is cancelled once the person's app is back.
    cancelled_after_restore: bool,
}

const COVERED_BY_CLEAR_DOCK: Scene = Scene {
    prepared: Some(DOCK),
    in_front: Some(DOCK),
    before: Some((100, 0, 0)),
    after: Some((100, 0, 300)),
    notifications: None,
    cancelled_after_restore: false,
};

struct DockFreshness {
    screen: Screen,
    scene: Scene,
    began: Instant,
}

impl ImageFreshnessSource for DockFreshness {
    fn inspect(&self, _: &ProcessGrant, _: Option<&str>) -> (bool, WindowVisibility) {
        (false, WindowVisibility::Covered)
    }

    fn prepare_fronted(
        &self,
        target: &ProcessGrant,
        window_id: &str,
    ) -> Result<Option<cerebellum_macos::PreparedFrontedVisibility>, FrontedPreparationError> {
        let (scene, began) = (self.scene, self.began);
        let (listed, sampled) = (self.screen.clone(), self.screen.clone());
        let samples = std::cell::RefCell::new([scene.before, scene.after].into_iter());
        let notifications = std::cell::RefCell::new(scene.notifications.into_iter().flatten());
        let with_notifications = move |dock: Option<u32>| -> Vec<(SystemOverlay, u32)> {
            let notifications = scene.notifications.map(|_| NOTIFICATIONS);
            dock.map(|id| (SystemOverlay::Dock, id))
                .into_iter()
                .chain(notifications.map(|id| (SystemOverlay::NotificationCenter, id)))
                .collect()
        };
        Ok(Some(
            cerebellum_macos::ScriptedVisibility {
                pid: target.pid,
                window_id: window_id.parse().unwrap(),
                overlays: with_notifications(scene.prepared),
                overlays_in_list: Box::new(move || {
                    listed.state().log.push("window list".into());
                    with_notifications(scene.in_front)
                }),
                sample: Box::new(move |owner| {
                    let (name, sample) = match owner {
                        SystemOverlay::Dock => ("dock sample", samples.borrow_mut().next()),
                        SystemOverlay::NotificationCenter => {
                            ("notification sample", notifications.borrow_mut().next())
                        }
                    };
                    sampled.state().log.push(name.into());
                    let sample = sample.expect("at most two samples");
                    sample.map(|(total, nonzero, at_ms)| {
                        (total, nonzero, began + Duration::from_millis(at_ms))
                    })
                }),
            }
            .prepared(),
        ))
    }
}

struct PreparedBackend(Screen);

impl CaptureBackend for PreparedBackend {
    fn fronted_vision_preparer(&self) -> Option<FrontedVisionPreparer> {
        let screen = self.0.clone();
        Some(Box::new(
            move |request: &WindowCaptureRequest| -> Result<PreparedVisionCapture, BackendError> {
                let request = request.clone();
                Ok(Box::new(move |_, _, may_acquire| {
                    assert!(may_acquire());
                    screen.state().log.push("pixels".into());
                    Ok(PendingVisionWindowFrame {
                        frame: VisionWindowFrame {
                            owner_identity: request.target.clone(),
                            owner_identity_verified: true,
                            owner_pid_at_capture: request.target.pid,
                            captured_width_px: 8,
                            captured_height_px: 8,
                            jpeg: vec![1],
                            captured_at_ms: request.captured_at_ms,
                        },
                        bgra: None,
                    })
                }))
            },
        ))
    }
    fn screen_recording_liveness(&self) -> PermissionLiveness {
        PermissionLiveness::Live
    }
    fn enumerate_windows(
        &mut self,
        grant: &ProcessGrant,
    ) -> Result<Vec<EnumeratedWindow>, BackendError> {
        Ok(vec![EnumeratedWindow {
            window_id: WINDOW.to_string(),
            owner_identity: grant.clone(),
            owner_identity_verified: true,
            frame: WindowFrame {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            accessibility_root: None,
        }])
    }
    fn frontmost_window_id(&mut self, _: &ProcessGrant) -> Result<Option<String>, BackendError> {
        Ok(Some(WINDOW.to_string()))
    }
    fn poll_window_change(
        &mut self,
        _: &ProcessGrant,
    ) -> Result<Option<WindowChange>, BackendError> {
        Ok(None)
    }
    fn capture_window(
        &mut self,
        _: &WindowCaptureRequest,
    ) -> Result<WindowCaptureFrame, BackendError> {
        panic!("only the prepared window is captured")
    }
    fn capture_display(
        &mut self,
        _: &BroadDisplayCaptureRequest,
    ) -> Result<CaptureArtifact, BackendError> {
        panic!("only the prepared window is captured")
    }
    fn begin_teardown(&mut self) -> Result<BackendTeardownProgress, BackendError> {
        Ok(BackendTeardownProgress::Complete)
    }
    fn poll_teardown(&mut self, _: u64) -> Result<BackendTeardownProgress, BackendError> {
        Ok(BackendTeardownProgress::Complete)
    }
}

struct Taken {
    /// The captured window, or why there is no picture.
    picture: Result<String, ImageUnavailable>,
    stage: Option<Value>,
    /// The sentence the reply's text adds.
    note: Option<&'static str>,
    decision: Option<ImageDecision>,
    /// Every sample, window list, pixel request, front and restore, in order.
    log: Vec<String>,
}

async fn take(scene: Scene) -> Taken {
    let screen = Screen::new(&mail_desk());
    let cancel = crate::CancelHandle::pending();
    if scene.cancelled_after_restore {
        let (screen_then, cancel) = (screen.clone(), cancel.clone());
        screen.state().after_picture_bracket = Some(support::DeskHook(Arc::new(move || {
            assert_eq!(screen_then.frontmost(), Some(PREVIOUS));
            cancel.cancel();
        })));
    }
    let lock = FrontingLock::isolated();
    let plan = ImageReadPlan {
        requested: true,
        bring_to_front: true,
        cancel: Some(cancel),
        hooks: Some(CellHooks::new(restore_parts(&lock).await)),
        ..Default::default()
    };
    let trace = ImageReadTrace {
        evidence: Default::default(),
        withholding: Default::default(),
        fronting_bound_ms: Default::default(),
        background_fronting: Default::default(),
    };
    let picture = capture(
        PreparedBackend(screen.clone()),
        &mut FakeDriver {
            screen: screen.clone(),
            hooks: None,
            pointer_guard: None,
            typed_text_guard: None,
        },
        &DockFreshness {
            screen: screen.clone(),
            scene,
            began: Instant::now(),
        },
        &support::grant(),
        &plan,
        &trace,
        &mut || {},
    )
    .map(|picture| picture.window_id);
    assert_eq!(screen.frontmost(), Some(PREVIOUS));
    let decision = trace.evidence.borrow().decision;
    Taken {
        picture,
        stage: trace.withholding.get().map(|stage| stage.detail()),
        note: trace.withholding.get().and_then(|stage| stage.note()),
        decision,
        log: screen.log(),
    }
}

/// What happens from the front request to the restore, with no Dock sample.
const IN_FRONT: [&str; 6] = [
    "front:4242",
    "read",
    "window list",
    "pixels",
    "window list",
    "restore:100",
];

fn around(before: &[&str], after: &[&str]) -> Vec<String> {
    [before, &IN_FRONT, after]
        .concat()
        .into_iter()
        .map(String::from)
        .collect()
}

#[track_caller]
fn assert_withheld(taken: &Taken, stage: &str) {
    assert_eq!(
        taken.picture,
        Err(ImageUnavailable::WindowCoveredMayBeStale)
    );
    assert_eq!(taken.stage, Some(json!({"stage": stage})));
}

#[tokio::test]
async fn the_dock_is_sampled_only_before_the_front_and_after_the_restore() {
    let taken = take(COVERED_BY_CLEAR_DOCK).await;
    assert_eq!(taken.picture, Ok(WINDOW.to_string()));
    assert_eq!(taken.decision, Some(ImageDecision::FrontedThenVisible));
    assert_eq!(taken.log, around(&["dock sample"], &["dock sample"]));
}

#[tokio::test]
async fn a_failed_or_opaque_first_sample_never_brings_the_app_forward() {
    for before in [None, Some((100, 100, 0))] {
        let taken = take(Scene {
            before,
            ..COVERED_BY_CLEAR_DOCK
        })
        .await;
        assert_withheld(&taken, "dock_witness");
        assert_eq!(taken.note, None, "closing notifications wouldn't help");
        assert_eq!(taken.decision, Some(ImageDecision::FullyOverlaid));
        assert_eq!(taken.log, ["dock sample"], "no front request, no pixels");
    }
}

#[tokio::test]
async fn a_failed_opaque_or_late_second_sample_withholds_the_picture_after_the_restore() {
    for after in [None, Some((100, 100, 300)), Some((100, 0, 1_501))] {
        let taken = take(Scene {
            after,
            ..COVERED_BY_CLEAR_DOCK
        })
        .await;
        assert_withheld(&taken, "covered_after_capture");
        assert_eq!(taken.log, around(&["dock sample"], &["dock sample"]));
    }
}

#[tokio::test]
async fn a_dock_window_that_was_not_sampled_withholds_the_picture() {
    for (prepared, before) in [(None, &[][..]), (Some(DOCK), &["dock sample"][..])] {
        let taken = take(Scene {
            prepared,
            in_front: Some(DOCK + 1),
            ..COVERED_BY_CLEAR_DOCK
        })
        .await;
        assert_withheld(&taken, "covered_before_capture");
        let in_front = ["front:4242", "read", "window list", "restore:100"];
        assert_eq!(taken.log, [before, &in_front].concat());
    }
}

#[tokio::test]
async fn a_target_the_dock_does_not_cover_takes_no_sample() {
    let taken = take(Scene {
        prepared: None,
        in_front: None,
        ..COVERED_BY_CLEAR_DOCK
    })
    .await;
    assert_eq!(taken.picture, Ok(WINDOW.to_string()));
    assert_eq!(taken.log, around(&[], &[]));
}

#[tokio::test]
async fn a_call_cancelled_after_the_restore_takes_no_second_sample() {
    let taken = take(Scene {
        cancelled_after_restore: true,
        ..COVERED_BY_CLEAR_DOCK
    })
    .await;
    assert_withheld(&taken, "covered_after_capture");
    assert_eq!(taken.log, around(&["dock sample"], &[]));
}

const NOTE: &str =
    "Notification Center lies over this window. Close the notifications and try again.";
const BOTH_SAMPLES: [&str; 2] = ["dock sample", "notification sample"];

#[tokio::test]
async fn a_window_under_a_standing_banner_still_gives_a_picture() {
    // A tenth of the target lies under the banner.
    let clear = Some([Some((100, 10, 0)), Some((100, 10, 300))]);
    for prepared in [None, Some(DOCK)] {
        let taken = take(Scene {
            prepared,
            in_front: prepared,
            notifications: clear,
            ..COVERED_BY_CLEAR_DOCK
        })
        .await;
        assert_eq!(taken.picture, Ok(WINDOW.to_string()));
        assert_eq!(taken.note, None);
        let samples = match prepared {
            Some(_) => &BOTH_SAMPLES[..],
            None => &BOTH_SAMPLES[1..],
        };
        assert_eq!(taken.log, around(samples, samples));
    }
}

#[tokio::test]
async fn a_window_wholly_under_notification_center_is_refused_with_a_way_out() {
    let opaque = Some((100, 100, 0));
    let taken = take(Scene {
        notifications: Some([opaque, None]),
        ..COVERED_BY_CLEAR_DOCK
    })
    .await;
    assert_withheld(&taken, "dock_witness");
    assert_eq!(taken.note, Some(NOTE));
    assert_eq!(taken.log, BOTH_SAMPLES, "no front request, no pixels");

    let taken = take(Scene {
        notifications: Some([Some((100, 0, 0)), opaque]),
        ..COVERED_BY_CLEAR_DOCK
    })
    .await;
    assert_withheld(&taken, "covered_after_capture");
    assert_eq!(taken.note, Some(NOTE));
    assert_eq!(taken.log, around(&BOTH_SAMPLES, &BOTH_SAMPLES));
}

/// The structured reply keeps its closed list of stages, so only the text can
/// say which window is in the way.
#[tokio::test]
async fn a_served_read_says_in_its_text_to_close_the_notifications() {
    let screen = Screen::new(&mail_desk());
    let driver_screen = screen.clone();
    let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        support::audit(),
        ResultSchemaEnforcement::Withhold,
        move || FakeDriver {
            screen: driver_screen.clone(),
            hooks: None,
            pointer_guard: None,
            typed_text_guard: None,
        },
    )
    .with_permission_liveness(support::live_permissions())
    .with_app_state_source(mail_desk().source())
    .with_app_use(super::super::app_use::LiveAppUse::approved_for_test(
        AppUse::Background,
    ))
    .with_app_use_fronting_admitted(true)
    .with_fronting_bracket_admitted(true)
    .with_fronting_lock(FrontingLock::isolated())
    .with_image_freshness_source(Arc::new(DockFreshness {
        screen: screen.clone(),
        scene: Scene {
            notifications: Some([Some((100, 100, 0)), None]),
            ..COVERED_BY_CLEAR_DOCK
        },
        began: Instant::now(),
    }));
    let management = support::granted_management().await;
    let clock = cerebellum_core::clock::FakeClock::new();
    let arguments = json!({
        "target": support::TARGET_BUNDLE_ID, "include_image": true, "bring_to_front": true,
    });
    let who = Who::fixture();
    let encoded: Value = crate::tool_result::APP_USE_NOTE
        .scope(std::cell::RefCell::new(None), async {
            let serve = Box::pin(plane.serve(
                servable("computer.read_state").unwrap(),
                &arguments,
                ServeContext {
                    cancel: crate::CancelHandle::pending(),
                    grantee: support::GRANTEE,
                    identity: who.identity.clone(),
                    management: &management,
                    consent: who.consent(),
                    clock: &clock,
                    now_ms: 10,
                },
                |_| PreparedBackend(screen.clone()),
            ));
            let reply = crate::CALL_TERMINAL
                .scope(under_terminal(), serve)
                .await
                .expect("the reply keeps its schema");
            serde_json::from_slice(&crate::tool_result::encode(reply).unwrap()).unwrap()
        })
        .await;
    let unavailable = &encoded["structuredContent"]["image_unavailable"];
    assert_eq!(
        *unavailable,
        json!({"reason": "window_covered_may_be_stale", "detail": {"stage": "dock_witness"}})
    );
    let said = encoded["content"].as_array().unwrap().iter().any(|part| {
        part["text"]
            .as_str()
            .is_some_and(|text| text.contains(NOTE))
    });
    assert!(said, "{encoded}");
    assert_eq!(screen.log(), BOTH_SAMPLES, "the app never came forward");
}
