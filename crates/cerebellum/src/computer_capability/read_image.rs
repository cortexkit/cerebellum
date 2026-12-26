//! A picture of a covered window brings the app forward the same way an app
//! shortcut does: the app is in front for at most the needs-front time limit,
//! nothing is typed or clicked, and the person's app is put back afterwards.

use cerebellum_computer::app_state::image::{
    ImageDecision, ImageFronting, ImageUnavailable, WindowImageCapture,
};
use cerebellum_computer::app_state::ImageReadEvidence;
use cerebellum_computer::capture::{
    CaptureBackend, CaptureError, ScopedCaptureController, SingleWindowCapture,
    SingleWindowCaptureError,
};
use cerebellum_computer::dispatch::{BracketStop, RestoreStatus};
use cerebellum_computer::platform::{PermissionLiveness, PlatformDriver, ProcessGrant};

use super::image_freshness::{image_freshness_decision, ImageFreshnessSource, WindowVisibility};
use super::image_withholding::ImageWithholding;

pub(super) struct ImageReadTrace {
    pub evidence: std::cell::RefCell<ImageReadEvidence>,
    pub withholding: std::cell::Cell<Option<ImageWithholding>>,
    pub fronting_bound_ms: std::cell::Cell<Option<u64>>,
    pub background_fronting: std::cell::Cell<Option<super::fronting::Fronting>>,
}

#[derive(Default)]
pub(super) struct ImageReadPlan {
    pub requested: bool,
    pub bring_to_front: bool,
    pub cancel: Option<crate::CancelHandle>,
    pub now_ms: u64,
    /// The call's dispatch gate. Fronting the target is a mutation, so it
    /// must still be open immediately before the bracket.
    pub gate: Option<std::sync::Arc<dyn cerebellum_computer::dispatch::MutationGate>>,
    /// Set when the read fronts under the fronting lock and the call's
    /// restore obligation; the driver then runs its bracket through them.
    pub hooks: Option<super::fronting::CellHooks>,
    /// What the read's row records of the front, as known before the image.
    pub fronting: Option<super::fronting::Fronting>,
    pub background_picture: Option<super::read_image_background::PicturePlan>,
}

pub(super) fn capture<B: CaptureBackend, D: PlatformDriver>(
    backend: B,
    driver: &mut D,
    freshness: &dyn ImageFreshnessSource,
    grant: &ProcessGrant,
    plan: &ImageReadPlan,
    trace: &ImageReadTrace,
    after_fronting: &mut dyn FnMut(),
) -> Result<WindowImageCapture, ImageUnavailable> {
    let now_ms = plan.now_ms;
    if !plan.bring_to_front {
        let stopped = || plan.gate.as_ref().is_some_and(|gate| gate.stopped());
        if stopped() {
            return Err(ImageUnavailable::CaptureFailed);
        }
        let captured = capture_visible(backend, freshness, grant, trace, now_ms)?;
        // Capture can wait for the system's picture. One that finished across
        // a screen lock, or after the call was answered, is not returned.
        return if stopped() {
            Err(ImageUnavailable::CaptureFailed)
        } else {
            Ok(captured)
        };
    }
    let (_, _, decision) = freshness.inspect_decision(grant, None);
    trace.evidence.borrow_mut().decision = Some(decision);
    let hooks = plan
        .hooks
        .as_ref()
        .ok_or(ImageUnavailable::FrontingUnavailable)?;
    let bound = crate::budgets::FRONTING_BRACKET_MS;
    if backend.screen_recording_liveness() != PermissionLiveness::Live {
        return Err(ImageUnavailable::ScreenRecordingNotLive);
    }
    let mut controller = ScopedCaptureController::with_v1_bounds(backend, grant.clone())
        .map_err(|_| ImageUnavailable::CaptureUnavailable)?;
    // Resolve ScreenCaptureKit resources before taking the person's focus.
    // Inside the bracket only current window facts and pixels are needed.
    #[cfg(target_os = "macos")]
    let mut prepared = controller
        .prepare_fronted_vision(now_ms)
        .map_err(image_capture_error)?;
    #[cfg(target_os = "macos")]
    let mut prepared_visibility = match &prepared {
        Some(window) => {
            use super::image_freshness::FrontedPreparationError;
            match freshness.prepare_fronted(grant, window.window_id()) {
                Ok(Some(visibility)) => Some(visibility),
                Ok(None) => return Err(ImageUnavailable::FrontingUnavailable),
                Err(FrontedPreparationError::Unavailable(reason)) => return Err(reason),
                Err(FrontedPreparationError::Visibility(error)) => {
                    trace
                        .withholding
                        .set(Some(ImageWithholding::PrepareFailed(error)));
                    return Err(ImageUnavailable::WindowCoveredMayBeStale);
                }
            }
        }
        None => None,
    };
    // Whether the call still wants the picture: it was neither cancelled nor
    // stopped, which a locked screen does too.
    let active: cerebellum_computer::capture::AcquisitionFence = {
        let cancel = plan.cancel.clone();
        let gate = plan.gate.clone();
        std::sync::Arc::new(move || {
            !cancel.as_ref().is_some_and(|cancel| cancel.is_cancelled())
                && !gate.as_ref().is_some_and(|gate| gate.stopped())
        })
    };
    // Reading whether the windows that macOS itself keeps over the target are
    // transparent can take most of the time the app may be in front, so it is
    // read here, before the front request, and again after the restore. If
    // they don't show the target now, the app doesn't come forward at all.
    #[cfg(target_os = "macos")]
    if let Some(visibility) = &mut prepared_visibility {
        if let Err(refusal) = visibility.sample_before_front(&active) {
            let stage = ImageWithholding::SampleBeforeFront(refusal.owner);
            record_native_visibility(trace, stage, refusal.decision)?;
            return Err(ImageUnavailable::WindowCoveredMayBeStale);
        }
    }
    let mut captured = Err(ImageUnavailable::FrontingUnavailable);
    // Bringing the target forward changes which application has the person's
    // focus, so it is a mutation: the call's gate must still be open.
    let gate = plan.gate.as_deref();
    if gate.is_some_and(|gate| !gate.begin_mutation()) {
        return Err(ImageUnavailable::FrontingUnavailable);
    }
    if !driver.accept_fronted_dispatch_hooks(super::fronting::boxed_hooks(hooks)) {
        return Err(ImageUnavailable::FrontingUnavailable);
    }
    // Whether this read may still acquire pixels: the fronting bracket's picture
    // cutoff (the point after which nothing new may be captured before the
    // person's app is put back) has not fired and its absolute deadline has not
    // passed, no cleanup has taken over restoring the person's application, and
    // the call has not been stopped. Shared with the platform's capture
    // completion, which may run after the request.
    let fence: cerebellum_computer::capture::AcquisitionFence = {
        let hooks = hooks.clone();
        let active = active.clone();
        std::sync::Arc::new(move || hooks.picture_may_acquire() && active())
    };
    trace.fronting_bound_ms.set(Some(bound));
    let bracket = driver.read_fronted(
        grant,
        bound,
        &|| {
            plan.cancel.as_ref().is_some_and(|c| c.is_cancelled())
                || gate.is_some_and(|gate| gate.stopped())
        },
        &mut || {
            // Even without a focus switch, a read needs both an open fence
            // and a watchdog-bounded hold on the fronting lock.
            if !fence() {
                captured = Err(ImageUnavailable::FrontingBoundExceeded);
                return;
            }
            let Some(_lock_hold) = hooks.hold_lock_for_read() else {
                captured = Err(ImageUnavailable::FrontingUnavailable);
                return;
            };
            if !fence() {
                captured = Err(ImageUnavailable::FrontingBoundExceeded);
                return;
            }
            // Even a backend panic must return through the bracket's restore.
            captured = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(target_os = "macos")]
                let cutoff = hooks.cutoff().and_then(|gate| gate.reserve_start());
                #[cfg(target_os = "macos")]
                let mut capture_proof = None;
                let before_picture = || {
                    #[cfg(target_os = "macos")]
                    if let Some(visibility) = &mut prepared_visibility {
                        let (decision, proof) = visibility.check_before();
                        capture_proof = proof;
                        for exemption in visibility.exemptions() {
                            use cerebellum_macos::SystemOverlay;
                            let mut evidence = trace.evidence.borrow_mut();
                            let recorded = match exemption.owner {
                                SystemOverlay::Dock => &mut evidence.dock_overlay_exemption,
                                SystemOverlay::NotificationCenter => {
                                    &mut evidence.notification_center_exemption
                                }
                            };
                            *recorded = Some(cerebellum_computer::app_state::OverlayExemption {
                                window_id: exemption.window_id,
                                sample_count: exemption.sample_count,
                            });
                        }
                        return record_native_visibility(
                            trace,
                            ImageWithholding::BeforeCapture,
                            decision,
                        );
                    }
                    check_visibility(freshness, grant, trace, None, false)
                };
                #[cfg(all(feature = "desk-probe", target_os = "macos"))]
                crate::desk_probe::observe_picture_overlap(before_picture, cutoff, &fence)?;
                #[cfg(all(target_os = "macos", not(feature = "desk-probe")))]
                let mut before_picture = before_picture;
                #[cfg(not(all(feature = "desk-probe", target_os = "macos")))]
                before_picture()?;
                // The visibility check and the window lookup can block. The
                // fence is asked again immediately before the pixels are
                // requested, and by the completion before any are copied:
                // once it has closed, no pixels are requested, and none are
                // copied or returned even if ScreenCaptureKit completes a
                // request already made.
                #[cfg(target_os = "macos")]
                let pending = match &mut prepared {
                    Some(window) => {
                        let proof = capture_proof.ok_or(ImageUnavailable::FrontingUnavailable)?;
                        controller.capture_prepared_fronted_vision(window, proof, cutoff, &fence)
                    }
                    None => controller
                        .capture_frontmost_window_unencoded_for_vision_fenced(now_ms, &fence),
                };
                #[cfg(not(target_os = "macos"))]
                let pending =
                    controller.capture_frontmost_window_unencoded_for_vision_fenced(now_ms, &fence);
                let pending = match pending {
                    Ok(pending) => pending,
                    Err(_) if !fence() => return Err(ImageUnavailable::FrontingBoundExceeded),
                    Err(error) => return Err(image_capture_error(error)),
                };
                if !fence() {
                    return Err(ImageUnavailable::FrontingBoundExceeded);
                }
                let window_id = Some(pending.window.window_id.as_str());
                #[cfg(target_os = "macos")]
                let checked_native = if let Some(visibility) = &prepared_visibility {
                    record_native_visibility(
                        trace,
                        ImageWithholding::AfterCapture,
                        visibility.check_after(&fence),
                    )?;
                    true
                } else {
                    false
                };
                #[cfg(not(target_os = "macos"))]
                let checked_native = false;
                if !checked_native {
                    check_visibility(freshness, grant, trace, window_id, false)?;
                }
                // Last, after the second visibility check: pixels acquired as
                // the fence closed are not returned.
                if !fence() {
                    return Err(ImageUnavailable::FrontingBoundExceeded);
                }
                Ok(pending)
            }))
            .unwrap_or(Err(ImageUnavailable::CaptureFailed));
        },
    );
    // The heartbeat's own-input bookkeeping must not hide input that arrives
    // while the previous app is back in front and the JPEG is being encoded.
    after_fronting();
    let report = bracket.map_err(|_| ImageUnavailable::FrontingUnavailable)?;
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    crate::desk_probe::note_picture_bracket_probe(|probe| {
        probe.bracket = Some(report.clone());
        if let Some(gate) = hooks.cutoff() {
            probe.cutoff = gate.reserve_start();
            probe.deadline = gate.deadline();
        }
    });
    trace.evidence.borrow_mut().fronting = Some(ImageFronting::from(&report));
    if let Some(hooks) = &plan.hooks {
        // The bracket ran the call's restore decision through the hooks, so
        // the row can say how the front ended before it is finalized.
        let mode = plan
            .fronting
            .map_or(cerebellum_core::config::AppUse::Background, |fronting| {
                fronting.mode
            });
        trace.evidence.borrow_mut().fronting_record = super::fronting::hooked_fronting(
            mode,
            super::fronting::Purpose::NeedsFront,
            &hooks.peek(),
        )
        .row_record();
    }
    if matches!(report.restore, RestoreStatus::Failed { .. }) {
        return Err(ImageUnavailable::RestoreFailed);
    }
    // An explicit veto: a picture whose front the cutoff ended is never
    // returned, whatever the measured interval says.
    if hooks.cutoff_fired()
        || report.restore_started_by_cutoff
        || report.longest_fronted_interval_ms > bound
        || report.stop == Some(BracketStop::BoundExceeded)
    {
        return Err(ImageUnavailable::FrontingBoundExceeded);
    }
    if !report.held(bound) {
        return Err(ImageUnavailable::FrontingUnavailable);
    }
    let pending = captured?;
    // The person's app is back, so slow samples cost them nothing. If the
    // check in front relied on the first samples, the picture is returned only
    // when these agree with them.
    #[cfg(target_os = "macos")]
    if let Some(visibility) = &prepared_visibility {
        if let Err(refusal) = visibility.sample_after_restore(&active) {
            let stage = ImageWithholding::SampleAfterRestore(refusal.owner);
            record_native_visibility(trace, stage, refusal.decision)?;
            return Err(ImageUnavailable::WindowCoveredMayBeStale);
        }
    }
    // The app is restored before any scaling or JPEG encoding. Encoding never
    // recaptures: pixels remain the snapshot certified while the app was visible.
    let captured = controller
        .encode_window_for_vision(pending)
        .map_err(image_capture_error)?;
    if report.previous_frontmost != Some(grant.pid) {
        trace.evidence.borrow_mut().decision = Some(ImageDecision::FrontedThenVisible);
    }
    Ok(window_image(captured))
}

fn capture_visible<B: CaptureBackend>(
    backend: B,
    freshness: &dyn ImageFreshnessSource,
    grant: &ProcessGrant,
    trace: &ImageReadTrace,
    now_ms: u64,
) -> Result<WindowImageCapture, ImageUnavailable> {
    if backend.screen_recording_liveness() != PermissionLiveness::Live {
        return Err(ImageUnavailable::ScreenRecordingNotLive);
    }
    check_visibility(freshness, grant, trace, None, true)?;
    let mut controller = ScopedCaptureController::with_v1_bounds(backend, grant.clone())
        .map_err(|_| ImageUnavailable::CaptureUnavailable)?;
    let captured = controller
        .capture_frontmost_window_for_vision(now_ms)
        .map_err(image_capture_error)?;
    // Selection and capture can race a cover; certify the exact captured window.
    check_visibility(
        freshness,
        grant,
        trace,
        Some(&captured.window.window_id),
        true,
    )?;
    Ok(window_image(captured))
}

fn check_visibility(
    freshness: &dyn ImageFreshnessSource,
    grant: &ProcessGrant,
    trace: &ImageReadTrace,
    window_id: Option<&str>,
    allow_covered_repainting: bool,
) -> Result<(), ImageUnavailable> {
    let stage = if window_id.is_some() {
        ImageWithholding::AfterCapture
    } else {
        ImageWithholding::BeforeCapture
    };
    record_visibility(
        trace,
        stage,
        allow_covered_repainting,
        freshness.inspect_decision(grant, window_id),
    )
}

#[cfg(target_os = "macos")]
fn record_native_visibility(
    trace: &ImageReadTrace,
    stage: ImageWithholding,
    decision: (
        cerebellum_macos::WindowVisibility,
        cerebellum_macos::VisibilityRule,
    ),
) -> Result<(), ImageUnavailable> {
    let (state, decision) = super::image_freshness::map_native_visibility(Some(decision));
    record_visibility(trace, stage, false, (false, state, decision))
}

fn record_visibility(
    trace: &ImageReadTrace,
    stage: ImageWithholding,
    allow_covered_repainting: bool,
    (repaints, visibility, decision): (bool, WindowVisibility, ImageDecision),
) -> Result<(), ImageUnavailable> {
    trace.evidence.borrow_mut().decision = Some(decision);
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    if !allow_covered_repainting {
        crate::desk_probe::note_picture_bracket_probe(|probe| {
            if matches!(stage, ImageWithholding::AfterCapture) {
                probe.after_capture = Some(decision);
            } else {
                probe.before_capture = Some(decision);
            }
        });
    }
    // Fronted reads never capture a still-covered window, even for a measured engine.
    image_freshness_decision(repaints && allow_covered_repainting, visibility).inspect_err(|_| {
        trace.withholding.set(Some(stage));
    })
}

fn image_capture_error(error: SingleWindowCaptureError) -> ImageUnavailable {
    match error {
        SingleWindowCaptureError::NoWindow => ImageUnavailable::NoWindowCaptured,
        SingleWindowCaptureError::Capture(
            CaptureError::PermissionUnavailable | CaptureError::PermissionPendingRelaunch,
        ) => ImageUnavailable::ScreenRecordingNotLive,
        SingleWindowCaptureError::Capture(CaptureError::UnsupportedOnPlatform) => {
            ImageUnavailable::CaptureUnavailable
        }
        SingleWindowCaptureError::Capture(_) => ImageUnavailable::CaptureFailed,
    }
}

fn window_image(captured: SingleWindowCapture) -> WindowImageCapture {
    WindowImageCapture {
        window_id: captured.window.window_id.clone(),
        owning_pid: captured.frame.owner_pid_at_capture,
        window_origin: (
            f64::from(captured.window.frame.x),
            f64::from(captured.window.frame.y),
        ),
        window_points: (
            f64::from(captured.window.frame.width),
            f64::from(captured.window.frame.height),
        ),
        captured_px: (
            captured.frame.captured_width_px,
            captured.frame.captured_height_px,
        ),
        exact_axes: false,
        jpeg: captured.frame.jpeg,
    }
}
