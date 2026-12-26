//! Certify one prepared window before and after a fronted picture.
//!
//! macOS keeps clear windows over a whole display: the Dock's, and Notification
//! Center's while a banner stands or its list is open. A target under one of them
//! counts as uncovered only while that window is transparent over the target.
//! Its transparency doesn't depend on which app is in front, and sampling it
//! takes most of the time a target may stay there. So it is sampled before the
//! target comes forward and again after the person's app is back; in front,
//! only cheap window lists are compared with the first sample.

use std::time::{Duration, Instant};

use super::dock_overlay::{OverlayWindow, OverlayWitness, SystemOverlay, WitnessFence};
use crate::window_image::VisibilityScope;
use crate::window_visibility::{
    fronted_frame_matches, visibility_from_windows, visibility_through, visibility_without_overlap,
    Rect, VisibilityRule, Window, WindowVisibility,
};

pub type VisibilityDecision = (WindowVisibility, VisibilityRule);
type Snapshot = (Vec<Window>, Vec<Rect>);

const UNKNOWN: VisibilityDecision = (WindowVisibility::Unknown, VisibilityRule::MissingData);
const VISIBLE: VisibilityDecision = (
    WindowVisibility::FullyVisible,
    VisibilityRule::NoLayerZeroOverlap,
);
const COVERED: VisibilityDecision = (
    WindowVisibility::Covered,
    VisibilityRule::HigherLayerUnionCoverage,
);

/// How long the samples outside the front may take. Two windows are sampled at
/// the same time.
const SAMPLE_LIMIT: Duration = Duration::from_millis(400);
/// How far apart the samples of one window before and after the picture may
/// return. Over a longer time they say too little about that window while the
/// pixels were taken.
const SAMPLES_APART: Duration = Duration::from_millis(1_500);

/// A system window that the picture was allowed to lie under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayExemption {
    pub owner: SystemOverlay,
    pub window_id: u32,
    pub sample_count: usize,
}

/// No sample showed the target through each system window over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayRefusal {
    pub decision: VisibilityDecision,
    /// The one window whose sample was missing or showed no transparent
    /// pixel. `None` if that was both, or if the call had ended.
    pub owner: Option<SystemOverlay>,
}

/// The target's pixels in a system window: how many there are and how many of
/// them are not fully transparent.
type OverlayPixels = (usize, usize);

#[derive(Clone, Copy)]
struct OverlaySample {
    pixels: OverlayPixels,
    returned_at: Instant,
}

/// A sample that showed the target through this exact system window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct OverlayEvidence {
    window: OverlayWindow,
    exemption: OverlayExemption,
    returned_at: Instant,
}

impl OverlayWindow {
    fn is_sole_cover(self, windows: &[Window], displays: &[Rect], cover: &[usize]) -> bool {
        let [slot] = cover else {
            return false;
        };
        self.is(&windows[*slot]) && displays.contains(&self.bounds)
    }

    fn exemption(self, sample: Option<OverlayPixels>) -> Option<OverlayExemption> {
        // A fully opaque raster is a real cover, not a clear system window.
        let (total, _) = sample.filter(|(total, nonzero)| nonzero < total)?;
        Some(OverlayExemption {
            owner: self.owner,
            window_id: self.id,
            sample_count: total,
        })
    }
}

/// Sample each of these windows once, at the same time. Refused when the call
/// has ended, or when for one of them its process restarted before or during
/// the sample, the sample failed, or no target pixel is fully transparent.
fn sample_each(
    windows: &[OverlayWindow],
    fence: &WitnessFence,
    current: impl Fn(SystemOverlay) -> Option<OverlayWindow>,
    sample: impl FnOnce() -> Vec<Option<OverlaySample>>,
) -> Result<Vec<OverlayEvidence>, OverlayRefusal> {
    let refusal = |owner| OverlayRefusal {
        decision: COVERED,
        owner,
    };
    if windows.is_empty() {
        return Ok(Vec::new());
    }
    if !fence() {
        return Err(refusal(None));
    }
    let unchanged = |window: &OverlayWindow| current(window.owner) == Some(*window);
    let before: Vec<bool> = windows.iter().map(unchanged).collect();
    let mut samples = sample().into_iter();
    let mut evidence = Vec::new();
    let mut failed = Vec::new();
    for (window, before) in windows.iter().zip(before) {
        let shown = samples
            .next()
            .flatten()
            .filter(|_| before && unchanged(window))
            .and_then(|sample| {
                Some(OverlayEvidence {
                    window: *window,
                    exemption: window.exemption(Some(sample.pixels))?,
                    returned_at: sample.returned_at,
                })
            });
        match shown {
            Some(shown) => evidence.push(shown),
            None => failed.push(window.owner),
        }
    }
    match failed.as_slice() {
        [] => Ok(evidence),
        [owner] => Err(refusal(fence().then_some(*owner))),
        _ => Err(refusal(None)),
    }
}

/// Sample the same windows again after the person's app is back. The picture
/// stands only if every one shows the target again and returned soon enough
/// after its first sample.
fn sample_again(
    first: &[OverlayEvidence],
    fence: &WitnessFence,
    current: impl Fn(SystemOverlay) -> Option<OverlayWindow>,
    sample: impl FnOnce(&[OverlayWindow]) -> Vec<Option<OverlaySample>>,
) -> Result<(), OverlayRefusal> {
    let windows: Vec<_> = first.iter().map(|evidence| evidence.window).collect();
    let second = sample_each(&windows, fence, current, || sample(&windows))?;
    let mut late = first.iter().zip(second).filter(|(first, second)| {
        second
            .returned_at
            .saturating_duration_since(first.returned_at)
            > SAMPLES_APART
    });
    match (late.next(), late.next()) {
        (None, _) => Ok(()),
        (Some((late, _)), None) => Err(OverlayRefusal {
            decision: COVERED,
            owner: Some(late.window.owner),
        }),
        (Some(_), Some(_)) => Err(OverlayRefusal {
            decision: COVERED,
            owner: None,
        }),
    }
}

struct FrontedWindow {
    pid: u32,
    id: u32,
    bounds: Rect,
}

/// The window certified for this acquisition. `PreparedWindowCapture` must
/// match its cached ScreenCaptureKit filter's owner, window ID and frame to
/// this proof before requesting pixels.
pub struct FrontedWindowProof {
    pid: u32,
    generation: u64,
    id: u32,
    bounds: Rect,
}

impl FrontedWindowProof {
    pub(super) fn matches(&self, pid: u32, id: u32, frame: [f64; 4]) -> bool {
        self.pid == pid
            && self.id == id
            && self.bounds == Rect::from_frame(frame)
            && crate::process_start_time_micros(pid) == Some(self.generation)
    }
}

impl FrontedWindow {
    /// Check the target in front before its pixels are requested. Quartz only
    /// has to list the windows down to the target.
    fn observe_before(
        &self,
        snapshot: impl FnOnce(VisibilityScope) -> Option<Snapshot>,
        current: impl Fn(SystemOverlay) -> Option<OverlayWindow>,
        evidence: &[OverlayEvidence],
    ) -> (VisibilityDecision, Vec<OverlayEvidence>) {
        self.observe(snapshot(VisibilityScope::ThroughTarget), current, evidence)
    }

    /// Check the target again after its pixels arrived. `evidence` holds the
    /// samples the check before the pixels relied on: a system window that
    /// appeared since then is a real cover.
    fn observe_after(
        &self,
        snapshot: impl FnOnce(VisibilityScope) -> Option<Snapshot>,
        current: impl Fn(SystemOverlay) -> Option<OverlayWindow>,
        evidence: &[OverlayEvidence],
    ) -> VisibilityDecision {
        self.observe(snapshot(VisibilityScope::AllOnScreen), current, evidence)
            .0
    }

    /// Compare one window list with the samples taken before the target came
    /// forward, and return the samples the verdict relies on. Nothing is
    /// sampled here: the target is in front.
    fn observe(
        &self,
        snapshot: Option<Snapshot>,
        current: impl Fn(SystemOverlay) -> Option<OverlayWindow>,
        evidence: &[OverlayEvidence],
    ) -> (VisibilityDecision, Vec<OverlayEvidence>) {
        let Some((windows, displays)) = snapshot else {
            return (UNKNOWN, Vec::new());
        };
        // Use the same live window order as the fronting bracket, not AppKit's
        // cached frontmost app. Require the exact prepared picture window too.
        if !fronted_frame_matches(&windows, self.pid, self.id, self.bounds) {
            return (UNKNOWN, Vec::new());
        }
        let verdict = visibility_from_windows(self.pid, self.id, &windows, &displays);
        if verdict != COVERED {
            return (verdict, Vec::new());
        }
        // Like any floating window, a system window only blocks the picture if
        // it covers the whole target, and its sample showed that it doesn't.
        // The windows without a sample must not cover the target either.
        let (relied_on, clear): (Vec<_>, Vec<_>) = evidence
            .iter()
            .filter(|evidence| current(evidence.window.owner) == Some(evidence.window))
            .filter_map(|evidence| {
                let slot = windows
                    .iter()
                    .position(|window| evidence.window.is(window))?;
                Some((*evidence, slot))
            })
            .unzip();
        match visibility_through(self.pid, self.id, &windows, &displays, &clear) {
            VISIBLE => (VISIBLE, relied_on),
            _ => (verdict, Vec::new()),
        }
    }
}

/// A closed, text-free reason visibility preparation stopped before fronting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontedVisibilityPrepareError {
    WindowNotOnScreen,
    DockWorkspaceLookup,
    DockMultipleProcesses,
    DockProcessGeneration,
    DockDisplayBounds,
    DockWindowList,
    DockRaster,
    DockWorkerStart,
    DockWorkerWait,
    DockCaptureLookup,
    DockCaptureOwner,
    DockCaptureIdentityOrFrame,
}

impl FrontedVisibilityPrepareError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowNotOnScreen => "window_not_on_screen",
            Self::DockWorkspaceLookup => "dock_workspace_lookup",
            Self::DockMultipleProcesses => "dock_multiple_processes",
            Self::DockProcessGeneration => "dock_process_generation",
            Self::DockDisplayBounds => "dock_display_bounds",
            Self::DockWindowList => "dock_window_list",
            Self::DockRaster => "dock_raster",
            Self::DockWorkerStart => "dock_worker_start",
            Self::DockWorkerWait => "dock_worker_wait",
            Self::DockCaptureLookup => "dock_capture_lookup",
            Self::DockCaptureOwner => "dock_capture_owner",
            Self::DockCaptureIdentityOrFrame => "dock_capture_identity_or_frame",
        }
    }
}

/// Why preparing the check of the system windows over the target failed. That
/// check proves that each one leaves at least one target pixel transparent,
/// consistent with refusing only full higher-layer coverage. The reply format
/// has one closed list of reasons, all named after the Dock, and both windows
/// use it. The Dock overlay desk probe prints `message` to the person running
/// it; production replies and health counters carry only the closed `kind`, so
/// no OS error text leaves the module.
#[derive(Debug)]
pub(crate) struct DockPrepareFailure {
    kind: FrontedVisibilityPrepareError,
    message: String,
}

impl DockPrepareFailure {
    pub(crate) fn new(kind: FrontedVisibilityPrepareError, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl From<DockPrepareFailure> for String {
    fn from(error: DockPrepareFailure) -> Self {
        error.message
    }
}

/// Where the checks read the window server and the system windows. Tests supply
/// a script instead, so the rules run without a real desktop.
trait Readings {
    fn snapshot(&self, scope: VisibilityScope) -> Option<Snapshot>;
    /// This program's prepared window, while the same process is running.
    fn current(&self, owner: SystemOverlay) -> Option<OverlayWindow>;
    /// Sample these windows at the same time, one answer for each.
    fn sample(
        &self,
        windows: &[OverlayWindow],
        until: Instant,
        fence: &WitnessFence,
    ) -> Vec<Option<OverlaySample>>;
}

struct LiveReadings {
    pid: u32,
    generation: u64,
    window_id: u32,
    overlays: Vec<OverlayWitness>,
}

impl LiveReadings {
    fn witness(&self, owner: SystemOverlay) -> Option<&OverlayWitness> {
        self.overlays
            .iter()
            .find(|witness| witness.window.owner == owner)
    }
}

impl Readings for LiveReadings {
    fn snapshot(&self, scope: VisibilityScope) -> Option<Snapshot> {
        #[cfg(feature = "desk-probe")]
        let _step = crate::picture_probe_timing::Step::new(
            crate::picture_probe_timing::token(self.window_id),
            "visibility_snapshot_started",
            "visibility_snapshot_returned",
        );
        if crate::process_start_time_micros(self.pid) != Some(self.generation) {
            return None;
        }
        crate::window_image::fronted_visibility_snapshot(self.pid, self.window_id, scope)
    }

    fn current(&self, owner: SystemOverlay) -> Option<OverlayWindow> {
        self.witness(owner)?.current()
    }

    fn sample(
        &self,
        windows: &[OverlayWindow],
        until: Instant,
        fence: &WitnessFence,
    ) -> Vec<Option<OverlaySample>> {
        // Ask for every sample before waiting for the first.
        let asked: Vec<_> = windows
            .iter()
            .map(|window| {
                self.witness(window.owner)?
                    .request_sample(until, fence.clone())
                    .ok()
            })
            .collect();
        asked
            .into_iter()
            .map(|reply| {
                let sample = OverlayWitness::wait_for_sample(reply?, until).ok()?;
                Some(OverlaySample {
                    pixels: (sample.total, sample.nonzero),
                    returned_at: sample.returned_at,
                })
            })
            .collect()
    }
}

/// The exact target and a witness for each system window over it, prepared
/// before any front request. Only the witnesses read alpha during visibility
/// checks.
///
/// Used in this order: `sample_before_front`, then in front `check_before`,
/// the pixels and `check_after`, and `sample_after_restore` once the person's
/// app is back.
pub struct PreparedFrontedVisibility {
    target: FrontedWindow,
    generation: u64,
    /// The system windows found over the target while preparing.
    overlays: Vec<OverlayWindow>,
    readings: Box<dyn Readings>,
    /// The first sample of each of `overlays`.
    evidence: Vec<OverlayEvidence>,
    /// Those of `evidence` that the check before the pixels relied on.
    relied_on: Vec<OverlayEvidence>,
}

impl PreparedFrontedVisibility {
    pub fn prepare(
        pid: u32,
        generation: u64,
        window_id: u32,
    ) -> Result<Self, FrontedVisibilityPrepareError> {
        let frame = crate::window_image::visible_window_frame(pid, window_id)
            .ok_or(FrontedVisibilityPrepareError::WindowNotOnScreen)?;
        let overlays = OverlayWitness::prepare_over(&SystemOverlay::ALL, frame, true, None)
            .map_err(|error| error.kind)?;
        Ok(Self {
            target: FrontedWindow {
                pid,
                id: window_id,
                bounds: Rect::from_frame(frame),
            },
            generation,
            overlays: overlays.iter().map(|witness| witness.window).collect(),
            readings: Box::new(LiveReadings {
                pid,
                generation,
                window_id,
                overlays,
            }),
            evidence: Vec::new(),
            relied_on: Vec::new(),
        })
    }

    /// The last step before the target is brought forward: sample the system
    /// windows over it. A target that none of them covers takes no sample. An
    /// error means the target must not come forward for a picture, because the
    /// picture could not be returned. `fence` closes when the call ends.
    pub fn sample_before_front(&mut self, fence: &WitnessFence) -> Result<(), OverlayRefusal> {
        self.evidence = sample_each(
            &self.overlays,
            fence,
            |owner| self.readings.current(owner),
            || {
                #[cfg(feature = "desk-probe")]
                let _step = crate::picture_probe_timing::Step::new(
                    crate::picture_probe_timing::token(self.target.id),
                    "dock_witness_started",
                    "dock_witness_returned",
                );
                self.readings
                    .sample(&self.overlays, Instant::now() + SAMPLE_LIMIT, fence)
            },
        )?;
        Ok(())
    }

    pub fn check_before(&mut self) -> (VisibilityDecision, Option<FrontedWindowProof>) {
        let (verdict, relied_on) = self.target.observe_before(
            |scope| self.readings.snapshot(scope),
            |owner| self.readings.current(owner),
            &self.evidence,
        );
        self.relied_on = relied_on;
        let proof = (verdict.0 == WindowVisibility::FullyVisible).then_some(FrontedWindowProof {
            pid: self.target.pid,
            generation: self.generation,
            id: self.target.id,
            bounds: self.target.bounds,
        });
        (verdict, proof)
    }

    pub fn check_after(&self, fence: &WitnessFence) -> VisibilityDecision {
        #[cfg(feature = "desk-probe")]
        let _step = crate::picture_probe_timing::Step::new(
            crate::picture_probe_timing::token(self.target.id),
            "visibility_recheck_started",
            "visibility_recheck_returned",
        );
        self.target.observe_after(
            |scope| fence().then(|| self.readings.snapshot(scope)).flatten(),
            |owner| self.readings.current(owner),
            &self.relied_on,
        )
    }

    /// Sample the same system windows again once the person's app is back in
    /// front. The pixels may only be returned if this succeeds. No sample is
    /// taken if the check before the pixels didn't need the first ones.
    /// `fence` closes when the call ends or the screen locks.
    pub fn sample_after_restore(&self, fence: &WitnessFence) -> Result<(), OverlayRefusal> {
        sample_again(
            &self.relied_on,
            fence,
            |owner| self.readings.current(owner),
            |windows| {
                #[cfg(feature = "desk-probe")]
                let _step = crate::picture_probe_timing::Step::new(
                    crate::picture_probe_timing::token(self.target.id),
                    "dock_post_witness_started",
                    "dock_post_witness_returned",
                );
                self.readings
                    .sample(windows, Instant::now() + SAMPLE_LIMIT, fence)
            },
        )
    }

    /// The system windows that the check before the pixels looked through.
    pub fn exemptions(&self) -> impl Iterator<Item = OverlayExemption> + '_ {
        self.relied_on.iter().map(|evidence| evidence.exemption)
    }
}

/// Readings a test supplies in place of the window server and the system
/// windows. The target is always the frontmost window.
#[cfg(any(test, feature = "test-support"))]
pub struct ScriptedVisibility {
    pub pid: u32,
    pub window_id: u32,
    /// The system windows found over the target while preparing.
    pub overlays: Vec<(SystemOverlay, u32)>,
    /// Called for each window list: the system windows over the target then.
    pub overlays_in_list: Box<dyn Fn() -> Vec<(SystemOverlay, u32)>>,
    /// Called for each sample: its pixels, how many are not fully transparent,
    /// and when it returned.
    #[allow(clippy::type_complexity)]
    pub sample: Box<dyn Fn(SystemOverlay) -> Option<(usize, usize, Instant)>>,
}

#[cfg(any(test, feature = "test-support"))]
impl ScriptedVisibility {
    const DISPLAY: [f64; 4] = [0.0, 0.0, 2560.0, 1440.0];
    const TARGET: [f64; 4] = [309.0, 103.0, 656.0, 422.0];

    pub fn prepared(self) -> PreparedFrontedVisibility {
        PreparedFrontedVisibility {
            target: FrontedWindow {
                pid: self.pid,
                id: self.window_id,
                bounds: Rect::from_frame(Self::TARGET),
            },
            generation: 0,
            overlays: self
                .overlays
                .iter()
                .map(|&(owner, id)| Self::overlay(owner, id))
                .collect(),
            readings: Box::new(self),
            evidence: Vec::new(),
            relied_on: Vec::new(),
        }
    }

    fn overlay(owner: SystemOverlay, id: u32) -> OverlayWindow {
        let (pid, layer) = match owner {
            SystemOverlay::Dock => (1133, 20),
            SystemOverlay::NotificationCenter => (1144, 23),
        };
        OverlayWindow {
            owner,
            pid,
            generation: 1,
            id,
            layer,
            bounds: Rect::from_frame(Self::DISPLAY),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Readings for ScriptedVisibility {
    fn snapshot(&self, _: VisibilityScope) -> Option<Snapshot> {
        let window = |pid, id, layer, bounds| Window {
            cursor_picture: false,
            id: Some(id),
            pid: Some(pid),
            bounds: Some(bounds),
            alpha: Some(1.0),
            layer: Some(layer),
        };
        let target = window(self.pid, self.window_id, 0, Rect::from_frame(Self::TARGET));
        let overlays = (self.overlays_in_list)().into_iter().map(|(owner, id)| {
            let overlay = Self::overlay(owner, id);
            window(overlay.pid, id, overlay.layer, overlay.bounds)
        });
        Some((
            overlays.chain([target]).collect(),
            vec![Rect::from_frame(Self::DISPLAY)],
        ))
    }

    fn current(&self, owner: SystemOverlay) -> Option<OverlayWindow> {
        self.overlays
            .iter()
            .find(|(of, _)| *of == owner)
            .map(|&(owner, id)| Self::overlay(owner, id))
    }

    fn sample(
        &self,
        windows: &[OverlayWindow],
        _: Instant,
        _: &WitnessFence,
    ) -> Vec<Option<OverlaySample>> {
        windows
            .iter()
            .map(|window| {
                let (total, nonzero, returned_at) = (self.sample)(window.owner)?;
                Some(OverlaySample {
                    pixels: (total, nonzero),
                    returned_at,
                })
            })
            .collect()
    }
}

/// Read coverage of the exact on-screen window without requiring its app to
/// be frontmost. Unlike a picture, this reading counts partial cover from
/// floating windows. Only the same verified Dock overlay can be exempted.
pub fn unobscured_window_visibility(
    pid: u32,
    generation: u64,
    id: u32,
    frame: [f64; 4],
    until: Instant,
    dock_sampling: bool,
) -> WindowVisibility {
    let bounds = Rect::from_frame(frame);
    let snapshot = || {
        if Instant::now() >= until || crate::process_start_time_micros(pid) != Some(generation) {
            return None;
        }
        crate::window_image::fronted_visibility_snapshot(pid, id, VisibilityScope::AllOnScreen)
    };
    let inspect = |windows: &[Window], displays: &[Rect], cover: &mut Vec<usize>| {
        let (visibility, _) = visibility_without_overlap(pid, id, windows, displays, cover);
        if visibility != WindowVisibility::Unknown
            && windows
                .iter()
                .any(|w| w.id == Some(id) && w.bounds != Some(bounds))
        {
            cover.clear();
            return WindowVisibility::Unknown;
        }
        visibility
    };

    let Some((windows, displays)) = snapshot() else {
        return WindowVisibility::Unknown;
    };
    let mut cover = Vec::new();
    let visibility = inspect(&windows, &displays, &mut cover);
    let [slot] = cover.as_slice() else {
        return visibility;
    };
    let candidate = &windows[*slot];
    if candidate.layer != Some(20)
        || !candidate
            .bounds
            .is_some_and(|rect| displays.contains(&rect))
        || !dock_sampling
        || !crate::screen_capture_is_permitted()
    {
        return visibility;
    }
    let prepared = OverlayWitness::prepare_over(&[SystemOverlay::Dock], frame, true, Some(until));
    let Some(witness) = prepared.ok().and_then(|mut witnesses| witnesses.pop()) else {
        return visibility;
    };
    let Some(dock) = witness.current() else {
        return visibility;
    };
    if !dock.is_sole_cover(&windows, &displays, &cover) {
        return visibility;
    }
    let fence: WitnessFence = std::sync::Arc::new(crate::screen_capture_is_permitted);
    let sample = witness
        .sample(until, fence)
        .ok()
        .map(|sample| (sample.total, sample.nonzero));
    if dock.exemption(sample).is_none() {
        return visibility;
    }

    // The sample takes time. Re-read the scene so it cannot exempt a replaced
    // overlay or permit drawing through another window that appeared meanwhile.
    let Some((windows, displays)) = snapshot() else {
        return WindowVisibility::Unknown;
    };
    cover.clear();
    let visibility = inspect(&windows, &displays, &mut cover);
    if witness
        .current()
        .is_some_and(|dock| dock.is_sole_cover(&windows, &displays, &cover))
    {
        WindowVisibility::FullyVisible
    } else {
        visibility
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const DOCK: u32 = 1133;
    const TARGET: u32 = 92466;
    const TARGET_WINDOW: u32 = 7207;
    const DOCK_WINDOW: u32 = 37;
    const NOTIFICATIONS_WINDOW: u32 = 41;
    const PIXELS: usize = 276_832;

    fn exempt(owners: &[SystemOverlay]) -> Vec<OverlayExemption> {
        owners
            .iter()
            .map(|&owner| OverlayExemption {
                owner,
                window_id: match owner {
                    SystemOverlay::Dock => DOCK_WINDOW,
                    SystemOverlay::NotificationCenter => NOTIFICATIONS_WINDOW,
                },
                sample_count: PIXELS,
            })
            .collect()
    }

    const DOCK_ONLY: [SystemOverlay; 1] = [SystemOverlay::Dock];

    struct RecordedWindowList {
        target: FrontedWindow,
        windows: Vec<Window>,
        display: Rect,
        dock_bundle: &'static str,
        nonzero_samples: usize,
        sample_calls: Cell<usize>,
    }

    impl RecordedWindowList {
        fn textedit_with_dock_overlay() -> Self {
            let display = Rect::from_frame([0.0, 0.0, 2560.0, 1440.0]);
            let bounds = Rect::from_frame([309.0, 103.0, 656.0, 422.0]);
            Self {
                target: FrontedWindow {
                    pid: TARGET,
                    id: TARGET_WINDOW,
                    bounds,
                },
                windows: vec![
                    entry(DOCK, DOCK_WINDOW, 20, display),
                    entry(TARGET, TARGET_WINDOW, 0, bounds),
                    entry(69_489, 55, 0, bounds),
                ],
                display,
                dock_bundle: "com.apple.dock",
                nonzero_samples: 0,
                sample_calls: Cell::new(0),
            }
        }

        fn prepared_dock(&self) -> Option<OverlayWindow> {
            (self.dock_bundle == SystemOverlay::Dock.bundle()).then_some(OverlayWindow {
                owner: SystemOverlay::Dock,
                pid: DOCK,
                generation: 1,
                id: DOCK_WINDOW,
                layer: 20,
                bounds: self.display,
            })
        }

        /// Only the Dock's window is prepared here.
        fn current(&self, owner: SystemOverlay) -> Option<OverlayWindow> {
            self.prepared_dock().filter(|dock| dock.owner == owner)
        }

        /// The sample taken before the target comes forward.
        fn first_sample(&self) -> Vec<OverlayEvidence> {
            let prepared: Vec<_> = self.prepared_dock().into_iter().collect();
            sample_each(
                &prepared,
                &open(),
                |owner| self.current(owner),
                || {
                    self.sample_calls.set(self.sample_calls.get() + 1);
                    vec![sample_of(PIXELS, self.nonzero_samples)]
                },
            )
            .unwrap_or_default()
        }

        fn before(&self) -> (VisibilityDecision, Vec<OverlayExemption>) {
            self.before_with(&self.first_sample())
        }

        fn before_with(
            &self,
            evidence: &[OverlayEvidence],
        ) -> (VisibilityDecision, Vec<OverlayExemption>) {
            let (verdict, relied_on) = self.target.observe_before(
                |scope| Some(self.snapshot(scope)),
                |owner| self.current(owner),
                evidence,
            );
            (
                verdict,
                relied_on.iter().map(|used| used.exemption).collect(),
            )
        }

        fn after(&self, evidence: &[OverlayEvidence]) -> VisibilityDecision {
            self.target.observe_after(
                |scope| Some(self.snapshot(scope)),
                |owner| self.current(owner),
                evidence,
            )
        }

        /// Add windows of other programs above the target.
        fn with_floating(mut self, frames: &[[f64; 4]]) -> Self {
            for (id, frame) in (10..).zip(frames) {
                let window = entry(69_489, id, 1, Rect::from_frame(*frame));
                self.windows.insert(1, window);
            }
            self
        }

        fn lose_front(&mut self) {
            // This other app does not overlap the target; it changes focus only.
            self.windows.insert(
                1,
                entry(
                    69_489,
                    10,
                    0,
                    Rect::from_frame([1550.0, 400.0, 100.0, 200.0]),
                ),
            );
        }

        fn snapshot(&self, scope: VisibilityScope) -> Snapshot {
            let mut windows: Vec<_> = self.windows.iter().map(copy).collect();
            if scope == VisibilityScope::ThroughTarget {
                let target = windows
                    .iter()
                    .position(|window| window.id == Some(TARGET_WINDOW))
                    .unwrap();
                windows.truncate(target + 1);
            }
            (windows, vec![self.display])
        }
    }

    fn copy(window: &Window) -> Window {
        Window {
            cursor_picture: window.cursor_picture,
            id: window.id,
            pid: window.pid,
            bounds: window.bounds,
            alpha: window.alpha,
            layer: window.layer,
        }
    }

    fn open() -> WitnessFence {
        std::sync::Arc::new(|| true)
    }

    fn sample_of(total: usize, nonzero: usize) -> Option<OverlaySample> {
        Some(OverlaySample {
            pixels: (total, nonzero),
            returned_at: Instant::now(),
        })
    }

    fn entry(pid: u32, id: u32, layer: i64, bounds: Rect) -> Window {
        Window {
            cursor_picture: false,
            id: Some(id),
            pid: Some(pid),
            bounds: Some(bounds),
            alpha: Some(1.0),
            layer: Some(layer),
        }
    }

    /// The pointer lies over the target wherever the person left it.
    #[test]
    fn the_mouse_pointer_over_the_target_hides_nothing_but_another_window_there_does() {
        for (pointer, expected) in [(true, VISIBLE), (false, COVERED)] {
            let mut windows = RecordedWindowList::textedit_with_dock_overlay();
            // As large as the target, so that it matters whose window it is.
            let mut above = entry(420, 6, 2_147_483_630, windows.target.bounds);
            above.cursor_picture = pointer;
            windows.windows.insert(0, above);
            let evidence = windows.first_sample();
            let (verdict, exemptions) = windows.before_with(&evidence);
            assert_eq!(verdict, expected, "pointer: {pointer}");
            assert_eq!(!exemptions.is_empty(), pointer);
            assert_eq!(windows.after(&evidence), expected, "pointer: {pointer}");
        }
    }

    fn exact_match_control() {
        let windows = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = windows.first_sample();
        assert_eq!(windows.sample_calls.get(), 1);
        assert_eq!(
            windows.before_with(&evidence),
            (VISIBLE, exempt(&DOCK_ONLY))
        );
        assert_eq!(windows.after(&evidence), VISIBLE);
        assert_eq!(windows.sample_calls.get(), 1, "neither check samples");
    }

    #[test]
    fn dock_exemption_accepts_only_the_exact_transparent_overlay() {
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_the_wrong_bundle_even_with_the_same_window_metadata() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.dock_bundle = "com.example.dock";
        assert_eq!(windows.before(), (COVERED, vec![]));
        assert_eq!(windows.sample_calls.get(), 0);
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_the_wrong_layer() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.windows[0].layer = Some(21);
        assert_eq!(windows.before(), (COVERED, vec![]));
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_a_window_larger_than_the_display() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.windows[0].bounds.as_mut().unwrap().width += 1.0;
        assert_eq!(windows.before(), (COVERED, vec![]));
        exact_match_control();
    }

    /// The Dock's clear window is out of the way, so floating windows of other
    /// programs count as they do without it: only a full cover refuses.
    #[test]
    fn floating_windows_beside_a_clear_dock_refuse_only_when_they_cover_the_whole_target() {
        let left_half = [309.0, 103.0, 328.0, 422.0];
        let right_half = [637.0, 103.0, 328.0, 422.0];
        for (floating, expected) in [
            (&[[350.0, 150.0, 100.0, 50.0]][..], VISIBLE),
            (&[left_half][..], VISIBLE),
            (&[left_half, right_half][..], COVERED),
            (&[[0.0, 0.0, 2560.0, 1440.0]][..], COVERED),
        ] {
            let windows = RecordedWindowList::textedit_with_dock_overlay().with_floating(floating);
            let evidence = windows.first_sample();
            assert_eq!(evidence.len(), 1, "the Dock's sample shows the target");
            let exemptions = match expected {
                VISIBLE => exempt(&DOCK_ONLY),
                _ => vec![],
            };
            assert_eq!(
                windows.before_with(&evidence),
                (expected, exemptions),
                "{floating:?}"
            );
            assert_eq!(windows.after(&evidence), expected, "{floating:?}");
        }
    }

    #[test]
    fn dock_exemption_accepts_a_partly_opaque_sample() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.nonzero_samples = 656 * 5; // A five-pixel Dock strip across the target.
        assert_eq!(windows.before(), (VISIBLE, exempt(&DOCK_ONLY)));
        assert_eq!(windows.sample_calls.get(), 1);
        assert_eq!(windows.after(&windows.first_sample()), VISIBLE);
    }

    #[test]
    fn dock_exemption_refuses_a_fully_opaque_sample() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.nonzero_samples = PIXELS;
        assert_eq!(windows.before(), (COVERED, vec![]));
        assert_eq!(windows.sample_calls.get(), 1);
    }

    #[test]
    fn dock_exemption_refuses_an_empty_sample() {
        let windows = RecordedWindowList::textedit_with_dock_overlay();
        let dock = windows.prepared_dock().unwrap();
        let empty = sample_each(&[dock], &open(), |_| Some(dock), || vec![sample_of(0, 0)]);
        assert_eq!(empty, Err(refused(Some(SystemOverlay::Dock))));
        assert_eq!(windows.before_with(&[]), (COVERED, vec![]));
    }

    #[test]
    fn dock_exemption_refuses_when_the_target_was_not_confirmed_frontmost() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.lose_front();
        assert_eq!(windows.before(), (UNKNOWN, vec![]));
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_when_the_target_loses_front_after_capture() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = windows.first_sample();
        assert_eq!(
            windows.before_with(&evidence),
            (VISIBLE, exempt(&DOCK_ONLY))
        );
        windows.lose_front();
        assert_eq!(windows.after(&evidence), UNKNOWN);
    }

    #[test]
    fn at_or_above_target_and_full_lists_agree_on_cover() {
        let covering = [[0.0, 0.0, 2560.0, 1440.0]];
        let mut absent = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = absent.first_sample();
        absent.windows.remove(0);
        for (kind, scene, expected) in [
            (
                "sole Dock",
                RecordedWindowList::textedit_with_dock_overlay(),
                (VISIBLE, evidence.clone()),
            ),
            (
                "second cover",
                RecordedWindowList::textedit_with_dock_overlay().with_floating(&covering),
                (COVERED, vec![]),
            ),
            ("Dock absent", absent, (VISIBLE, vec![])),
        ] {
            for scope in [VisibilityScope::AllOnScreen, VisibilityScope::ThroughTarget] {
                assert_eq!(
                    scene.target.observe(
                        Some(scene.snapshot(scope)),
                        |owner| scene.current(owner),
                        &evidence,
                    ),
                    expected,
                    "{kind}: {scope:?}",
                );
            }
        }
    }

    /// The Dock window in front must be the one the first sample was about.
    #[test]
    fn dock_exemption_refuses_a_dock_window_other_than_the_sampled_one() {
        let sampled = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = sampled.first_sample();
        let dock = sampled.prepared_dock().unwrap();
        let replaced = OverlayWindow { id: 38, ..dock };
        let resized = OverlayWindow {
            bounds: Rect::from_frame([0.0, 0.0, 1920.0, 1080.0]),
            ..dock
        };
        let restarted = OverlayWindow {
            generation: dock.generation + 1,
            ..dock
        };
        // The Dock window in the list, and the current Dock as read then.
        for (difference, listed, current) in [
            ("id", replaced, Some(dock)),
            ("id", replaced, Some(replaced)),
            ("bounds", resized, Some(dock)),
            ("bounds", resized, Some(resized)),
            ("generation", dock, Some(restarted)),
            ("no Dock process", dock, None),
        ] {
            let mut live = RecordedWindowList::textedit_with_dock_overlay();
            live.windows[0] = entry(listed.pid, listed.id, 20, listed.bounds);
            live.display = listed.bounds;
            let snapshot = |scope| Some(live.snapshot(scope));
            assert_eq!(
                live.target.observe_before(snapshot, |_| current, &evidence),
                (COVERED, vec![]),
                "{difference}"
            );
            assert_eq!(
                live.target.observe_after(snapshot, |_| current, &evidence),
                COVERED,
                "{difference}"
            );
        }
        exact_match_control();
    }

    #[test]
    fn a_dock_cover_that_was_not_there_before_the_front_is_a_real_cover() {
        let scene = RecordedWindowList::textedit_with_dock_overlay();
        assert_eq!(scene.before_with(&[]), (COVERED, vec![]));

        // It wasn't over the target when the pixels were requested either, so
        // that check didn't rely on the first sample.
        let listed = InList::default();
        let dock = [(SystemOverlay::Dock, DOCK_WINDOW)];
        let mut picture = scripted(&dock, listed.clone(), |_| vec![(1, 0, 0)]);
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        assert_eq!(picture.check_before().0, VISIBLE);
        *listed.borrow_mut() = dock.to_vec();
        assert_eq!(picture.check_after(&open()), COVERED);
    }

    fn refused(owner: Option<SystemOverlay>) -> OverlayRefusal {
        OverlayRefusal {
            decision: COVERED,
            owner,
        }
    }

    type InList = std::rc::Rc<std::cell::RefCell<Vec<(SystemOverlay, u32)>>>;

    /// Each sample of a window is its pixels, how many are not fully
    /// transparent, and the milliseconds after the first at which it returned.
    /// A sample beyond the window's list fails the test.
    fn scripted(
        overlays: &[(SystemOverlay, u32)],
        listed: InList,
        samples: impl Fn(SystemOverlay) -> Vec<(usize, usize, u64)>,
    ) -> PreparedFrontedVisibility {
        let started = Instant::now();
        let samples = SystemOverlay::ALL
            .map(|owner| std::cell::RefCell::new((owner, samples(owner).into_iter())));
        ScriptedVisibility {
            pid: TARGET,
            window_id: TARGET_WINDOW,
            overlays: overlays.to_vec(),
            overlays_in_list: Box::new(move || listed.borrow().clone()),
            sample: Box::new(move |owner| {
                let mut samples = samples
                    .iter()
                    .map(|samples| samples.borrow_mut())
                    .find(|samples| samples.0 == owner)?;
                let (total, nonzero, after_ms) = samples.1.next().expect("no sample is due");
                // An empty sample stands for one that failed.
                (total != 0).then(|| (total, nonzero, started + Duration::from_millis(after_ms)))
            }),
        }
        .prepared()
    }

    fn covered_by(
        overlays: &[(SystemOverlay, u32)],
        samples: impl Fn(SystemOverlay) -> Vec<(usize, usize, u64)>,
    ) -> PreparedFrontedVisibility {
        let listed = InList::default();
        *listed.borrow_mut() = overlays.to_vec();
        scripted(overlays, listed, samples)
    }

    fn covered_by_dock(samples: Vec<(usize, usize, u64)>) -> PreparedFrontedVisibility {
        covered_by(&[(SystemOverlay::Dock, DOCK_WINDOW)], move |_| {
            samples.clone()
        })
    }

    const BOTH: [(SystemOverlay, u32); 2] = [
        (SystemOverlay::Dock, DOCK_WINDOW),
        (SystemOverlay::NotificationCenter, NOTIFICATIONS_WINDOW),
    ];
    const CLEAR: (usize, usize, u64) = (PIXELS, 0, 0);

    /// A banner in the corner of the target hides only what lies under it.
    #[test]
    fn a_picture_comes_from_under_a_notification_beside_or_partly_over_the_target() {
        for hidden in [0, PIXELS / 10, PIXELS - 1] {
            for overlays in [&BOTH[..], &BOTH[1..]] {
                let mut picture = covered_by(overlays, |_| {
                    vec![(PIXELS, hidden, 0), (PIXELS, hidden, 300)]
                });
                assert_eq!(picture.sample_before_front(&open()), Ok(()));
                let (verdict, proof) = picture.check_before();
                assert_eq!(verdict, VISIBLE);
                assert!(proof.is_some());
                let owners: Vec<_> = overlays.iter().map(|(owner, _)| *owner).collect();
                let used: Vec<_> = picture.exemptions().collect();
                assert_eq!(used, exempt(&owners));
                assert_eq!(picture.check_after(&open()), VISIBLE);
                assert_eq!(picture.sample_after_restore(&open()), Ok(()));
            }
        }
    }

    #[test]
    fn a_banner_over_the_whole_target_refuses_and_names_notification_center() {
        let opaque = |owner| match owner {
            SystemOverlay::Dock => vec![CLEAR],
            SystemOverlay::NotificationCenter => vec![(PIXELS, PIXELS, 0)],
        };
        for overlays in [&BOTH[..], &BOTH[1..]] {
            let mut picture = covered_by(overlays, opaque);
            assert_eq!(
                picture.sample_before_front(&open()),
                Err(refused(Some(SystemOverlay::NotificationCenter)))
            );
            // Even if the caller went on, no proof allows a pixel request.
            let (verdict, proof) = picture.check_before();
            assert_eq!(verdict, COVERED);
            assert!(proof.is_none());
        }
    }

    /// Each window needs its own transparent sample, before and after.
    #[test]
    fn one_clear_sample_of_two_never_returns_a_picture() {
        for failing in SystemOverlay::ALL {
            for bad in [(0, 0, 0), (PIXELS, PIXELS, 0)] {
                let mut picture = covered_by(&BOTH, |owner| {
                    vec![if owner == failing { bad } else { CLEAR }]
                });
                assert_eq!(
                    picture.sample_before_front(&open()),
                    Err(refused(Some(failing))),
                    "{failing:?} {bad:?}"
                );
                assert!(picture.check_before().1.is_none());
            }
            for bad in [(0, 0, 300), (PIXELS, PIXELS, 300), (PIXELS, 0, 1_501)] {
                let mut picture = covered_by(&BOTH, |owner| {
                    vec![CLEAR, if owner == failing { bad } else { CLEAR }]
                });
                assert_eq!(picture.sample_before_front(&open()), Ok(()));
                assert_eq!(picture.check_before().0, VISIBLE);
                assert_eq!(picture.check_after(&open()), VISIBLE);
                assert_eq!(
                    picture.sample_after_restore(&open()),
                    Err(refused(Some(failing))),
                    "{failing:?} {bad:?}"
                );
            }
        }
        // Closing the notifications alone wouldn't help here.
        let mut picture = covered_by(&BOTH, |_| vec![(0, 0, 0)]);
        assert_eq!(picture.sample_before_front(&open()), Err(refused(None)));
    }

    /// A window that wasn't sampled is a cover, however clear the other is.
    #[test]
    fn sampling_only_one_of_two_system_windows_over_the_target_refuses() {
        for sampled in BOTH {
            let listed = InList::default();
            *listed.borrow_mut() = BOTH.to_vec();
            let mut picture = scripted(&[sampled], listed, |_| vec![CLEAR]);
            assert_eq!(picture.sample_before_front(&open()), Ok(()));
            let (verdict, proof) = picture.check_before();
            assert_eq!(verdict, COVERED, "{sampled:?}");
            assert!(proof.is_none());
            assert_eq!(picture.exemptions().count(), 0);
        }
    }

    /// A banner that arrives while the pixels are taken was never sampled.
    #[test]
    fn a_notification_window_that_appears_during_the_picture_withholds_it() {
        let listed = InList::default();
        *listed.borrow_mut() = BOTH[..1].to_vec();
        let mut picture = scripted(&BOTH[..1], listed.clone(), |_| vec![CLEAR]);
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        assert_eq!(picture.check_before().0, VISIBLE);
        *listed.borrow_mut() = BOTH.to_vec();
        assert_eq!(picture.check_after(&open()), COVERED);
    }

    #[test]
    fn a_second_look_that_finds_another_process_or_window_withholds_the_picture() {
        for owner in SystemOverlay::ALL {
            let sampled = OverlayWindow {
                owner,
                pid: DOCK,
                generation: 1,
                id: DOCK_WINDOW,
                layer: 20,
                bounds: Rect::from_frame([0.0, 0.0, 2560.0, 1440.0]),
            };
            let first = sample_each(
                &[sampled],
                &open(),
                |_| Some(sampled),
                || vec![sample_of(PIXELS, 0)],
            )
            .unwrap();
            let again = |now: Option<OverlayWindow>| {
                sample_again(&first, &open(), |_| now, |_| vec![sample_of(PIXELS, 0)])
            };
            assert_eq!(again(Some(sampled)), Ok(()));
            for now in [
                None,
                Some(OverlayWindow { pid: 9, ..sampled }),
                Some(OverlayWindow {
                    generation: 2,
                    ..sampled
                }),
                Some(OverlayWindow { id: 9, ..sampled }),
                Some(OverlayWindow {
                    layer: 21,
                    ..sampled
                }),
                Some(OverlayWindow {
                    bounds: Rect::from_frame([0.0, 0.0, 1920.0, 1080.0]),
                    ..sampled
                }),
            ] {
                assert_eq!(again(now), Err(refused(Some(owner))), "{now:?}");
            }
        }
    }

    #[test]
    fn a_first_sample_that_shows_nothing_keeps_the_target_back() {
        for failed in [(0, 0, 0), (PIXELS, PIXELS, 0)] {
            let mut picture = covered_by_dock(vec![failed]);
            assert_eq!(
                picture.sample_before_front(&open()),
                Err(refused(Some(SystemOverlay::Dock)))
            );
            // Even if the caller went on, no proof allows a pixel request.
            let (verdict, proof) = picture.check_before();
            assert_eq!(verdict, COVERED);
            assert!(proof.is_none());
        }
        let ended: WitnessFence = std::sync::Arc::new(|| false);
        assert_eq!(
            covered_by_dock(Vec::new()).sample_before_front(&ended),
            Err(refused(None)),
            "an ended call takes no sample"
        );
    }

    #[test]
    fn a_dock_that_restarts_during_a_sample_gives_no_evidence() {
        let dock = RecordedWindowList::textedit_with_dock_overlay()
            .prepared_dock()
            .unwrap();
        let restarted = Cell::new(false);
        let evidence = sample_each(
            &[dock],
            &open(),
            |_| (!restarted.get()).then_some(dock),
            || {
                restarted.set(true);
                vec![sample_of(PIXELS, 0)]
            },
        );
        assert_eq!(evidence, Err(refused(Some(SystemOverlay::Dock))));
    }

    const DOCK_FAILED: Result<(), OverlayRefusal> = Err(OverlayRefusal {
        decision: COVERED,
        owner: Some(SystemOverlay::Dock),
    });

    /// The verdict after the restore, with both checks in front passed.
    fn after_restore(second: (usize, usize, u64)) -> Result<(), OverlayRefusal> {
        let mut picture = covered_by_dock(vec![(PIXELS, 0, 0), second]);
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        let (verdict, proof) = picture.check_before();
        assert_eq!(verdict, VISIBLE);
        assert!(proof.is_some());
        let used: Vec<_> = picture.exemptions().collect();
        assert_eq!(used, exempt(&DOCK_ONLY));
        assert_eq!(picture.check_after(&open()), VISIBLE);
        picture.sample_after_restore(&open())
    }

    #[test]
    fn dock_picture_is_allowed_if_both_witnesses_show_exposure() {
        assert_eq!(after_restore((PIXELS, 0, 300)), Ok(()));
    }

    #[test]
    fn dock_picture_is_withheld_if_the_same_overlay_becomes_opaque() {
        assert_eq!(after_restore((PIXELS, PIXELS, 300)), DOCK_FAILED);
    }

    #[test]
    fn dock_picture_is_withheld_without_a_usable_second_witness() {
        assert_eq!(after_restore((0, 0, 300)), DOCK_FAILED);
    }

    #[test]
    fn dock_picture_is_withheld_if_the_witnesses_are_too_far_apart() {
        assert_eq!(after_restore((PIXELS, 0, 1_500)), Ok(()));
        assert_eq!(after_restore((PIXELS, 0, 1_501)), DOCK_FAILED);
    }

    #[test]
    fn an_ended_call_takes_no_second_sample_and_gets_no_picture() {
        let mut picture = covered_by_dock(vec![(PIXELS, 0, 0)]);
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        assert_eq!(picture.check_before().0, VISIBLE);
        assert_eq!(picture.check_after(&open()), VISIBLE);
        let ended: WitnessFence = std::sync::Arc::new(|| false);
        assert_eq!(picture.sample_after_restore(&ended), Err(refused(None)));
    }

    /// The first check relied on the first sample, so the second is due even
    /// if the Dock window has left the list by the time the pixels arrived.
    #[test]
    fn dock_picture_still_needs_the_second_witness_when_the_overlay_leaves() {
        for (nonzero, expected) in [(0, Ok(())), (PIXELS, DOCK_FAILED)] {
            let listed = InList::default();
            *listed.borrow_mut() = BOTH[..1].to_vec();
            let mut picture = scripted(&BOTH[..1], listed.clone(), |_| {
                vec![(PIXELS, 0, 0), (PIXELS, nonzero, 300)]
            });
            assert_eq!(picture.sample_before_front(&open()), Ok(()));
            assert_eq!(picture.check_before().0, VISIBLE);
            listed.borrow_mut().clear();
            assert_eq!(picture.check_after(&open()), VISIBLE);
            assert_eq!(picture.sample_after_restore(&open()), expected);
        }
    }

    #[test]
    fn a_target_without_a_dock_cover_is_never_sampled() {
        let mut picture = scripted(&[], InList::default(), |_| Vec::new());
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        let (verdict, proof) = picture.check_before();
        assert_eq!(verdict, VISIBLE);
        assert!(proof.is_some());
        assert_eq!(picture.exemptions().count(), 0);
        assert_eq!(picture.check_after(&open()), VISIBLE);
        assert_eq!(picture.sample_after_restore(&open()), Ok(()));
    }

    #[test]
    fn picture_only_reads_the_full_list_after_capture() {
        use VisibilityScope::{AllOnScreen, ThroughTarget};

        let mut scene = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = scene.first_sample();
        let reads = std::cell::RefCell::new(Vec::new());
        let before = scene.target.observe_before(
            |scope| {
                reads.borrow_mut().push(scope);
                Some(scene.snapshot(scope))
            },
            |owner| scene.current(owner),
            &evidence,
        );
        assert_eq!(before, (VISIBLE, evidence.clone()));
        scene.lose_front();
        assert_eq!(
            scene.target.observe_after(
                |scope| {
                    reads.borrow_mut().push(scope);
                    Some(scene.snapshot(scope))
                },
                |owner| scene.current(owner),
                &evidence,
            ),
            UNKNOWN,
            "focus lost after pixels arrived must withhold the image",
        );
        assert_eq!(reads.into_inner(), [ThroughTarget, AllOnScreen]);
    }
}
