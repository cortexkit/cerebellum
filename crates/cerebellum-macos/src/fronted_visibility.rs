//! Certify one prepared window before and after a fronted picture.
//!
//! The macOS 27 Dock keeps a clear window over the whole display, so a target
//! under it counts as uncovered only while that window is transparent over the
//! target. Its transparency doesn't depend on which app is in front, and
//! sampling it takes most of the time a target may stay there. So it is
//! sampled before the target comes forward and again after the person's app is
//! back; in front, only cheap window lists are compared with the first sample.

use std::time::{Duration, Instant};

use super::dock_overlay::{DockOverlayWitness, WitnessFence};
use crate::window_image::VisibilityScope;
use crate::window_visibility::{
    fronted_frame_matches, visibility_with_cover, visibility_without_overlap, Rect, VisibilityRule,
    Window, WindowVisibility,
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

/// How long one sample of the Dock window outside the front may take.
const DOCK_SAMPLE_LIMIT: Duration = Duration::from_millis(400);
/// How far apart the samples before and after the picture may return. Over a
/// longer time they say too little about the Dock window while the pixels were
/// taken.
const DOCK_SAMPLES_APART: Duration = Duration::from_millis(1_500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockExemption {
    pub window_id: u32,
    pub sample_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DockWindow {
    pid: u32,
    generation: u64,
    id: u32,
    bounds: Rect,
}

/// The Dock window's target pixels: how many there are and how many of them
/// are not fully transparent.
type DockPixels = (usize, usize);

#[derive(Clone, Copy)]
struct DockSample {
    pixels: DockPixels,
    returned_at: Instant,
}

/// A sample that showed the target through this exact Dock window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DockEvidence {
    window: DockWindow,
    exemption: DockExemption,
    returned_at: Instant,
}

impl DockWindow {
    fn current(witness: &DockOverlayWitness) -> Option<Self> {
        witness.same_generation().then(|| Self::prepared(witness))
    }

    fn prepared(witness: &DockOverlayWitness) -> Self {
        Self {
            pid: witness.dock_pid,
            generation: witness.dock_generation,
            id: witness.window_id,
            bounds: Rect::from_frame(witness.window_rect),
        }
    }

    fn is_sole_cover(self, windows: &[Window], displays: &[Rect], cover: &[usize]) -> bool {
        let [slot] = cover else {
            return false;
        };
        let window = &windows[*slot];
        window.pid == Some(self.pid)
            && window.id == Some(self.id)
            && window.layer == Some(20)
            && window.bounds == Some(self.bounds)
            && displays.contains(&self.bounds)
    }

    fn exemption(self, sample: Option<DockPixels>) -> Option<DockExemption> {
        // A fully opaque raster is a real cover, not the Dock's transparent overlay.
        let (total, _) = sample.filter(|(total, nonzero)| nonzero < total)?;
        Some(DockExemption {
            window_id: self.id,
            sample_count: total,
        })
    }

    /// Sample this window once. `None` when the call has ended, the Dock
    /// restarted before or during the sample, the sample failed, or no target
    /// pixel is fully transparent.
    fn sample_once(
        self,
        fence: &WitnessFence,
        mut current_dock: impl FnMut() -> Option<DockWindow>,
        sample: impl FnOnce() -> Option<DockSample>,
    ) -> Option<DockEvidence> {
        if !fence() || current_dock() != Some(self) {
            return None;
        }
        let sample = sample()?;
        if current_dock() != Some(self) {
            return None;
        }
        Some(DockEvidence {
            window: self,
            exemption: self.exemption(Some(sample.pixels))?,
            returned_at: sample.returned_at,
        })
    }
}

impl DockEvidence {
    /// Sample the same Dock window again after the person's app is back. The
    /// picture stands only if this sample shows the target too and returned
    /// soon enough after the first.
    fn renewed(
        self,
        fence: &WitnessFence,
        current_dock: impl FnMut() -> Option<DockWindow>,
        sample: impl FnOnce() -> Option<DockSample>,
    ) -> VisibilityDecision {
        self.window
            .sample_once(fence, current_dock, sample)
            .filter(|second| {
                second
                    .returned_at
                    .saturating_duration_since(self.returned_at)
                    <= DOCK_SAMPLES_APART
            })
            .map_or(COVERED, |_| VISIBLE)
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
        current_dock: impl FnOnce() -> Option<DockWindow>,
        evidence: Option<DockEvidence>,
    ) -> (VisibilityDecision, Option<DockExemption>) {
        self.observe(
            snapshot(VisibilityScope::ThroughTarget),
            current_dock,
            evidence,
        )
    }

    /// Check the target again after its pixels arrived. `evidence` is the
    /// sample the check before the pixels relied on, or `None` if it needed
    /// none: a Dock window that appeared since then is a real cover.
    fn observe_after(
        &self,
        snapshot: impl FnOnce(VisibilityScope) -> Option<Snapshot>,
        current_dock: impl FnOnce() -> Option<DockWindow>,
        evidence: Option<DockEvidence>,
    ) -> VisibilityDecision {
        self.observe(
            snapshot(VisibilityScope::AllOnScreen),
            current_dock,
            evidence,
        )
        .0
    }

    /// Compare one window list with the Dock sample taken before the target
    /// came forward. Nothing is sampled here: the target is in front.
    fn observe(
        &self,
        snapshot: Option<Snapshot>,
        current_dock: impl FnOnce() -> Option<DockWindow>,
        evidence: Option<DockEvidence>,
    ) -> (VisibilityDecision, Option<DockExemption>) {
        let Some((windows, displays)) = snapshot else {
            return (UNKNOWN, None);
        };
        let dock = current_dock();
        let (verdict, sole_dock) = self.inspect(&windows, &displays, dock);
        // Like other higher-layer covers, the Dock only blocks the picture if
        // it covers the whole target, and the sample showed that it doesn't.
        match evidence.filter(|evidence| sole_dock && dock == Some(evidence.window)) {
            Some(evidence) => (VISIBLE, Some(evidence.exemption)),
            None => (verdict, None),
        }
    }

    fn inspect(
        &self,
        windows: &[Window],
        displays: &[Rect],
        dock: Option<DockWindow>,
    ) -> (VisibilityDecision, bool) {
        // Use the same live window order as the fronting bracket, not AppKit's
        // cached frontmost app. Require the exact prepared picture window too.
        if !fronted_frame_matches(windows, self.pid, self.id, self.bounds) {
            return (UNKNOWN, false);
        }
        let mut cover = Vec::new();
        let verdict = visibility_with_cover(self.pid, self.id, windows, displays, &mut cover);
        let sole_dock = dock.is_some_and(|dock| dock.is_sole_cover(windows, displays, &cover));
        (verdict, sole_dock)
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

/// Why preparing the Dock check failed. That check proves the macOS 27 Dock's
/// full-screen overlay leaves at least one target pixel transparent, consistent
/// with refusing only full higher-layer coverage. The Dock overlay desk probe
/// prints `message` to the person running it; production replies and health
/// counters carry only the closed `kind`, so no OS error text leaves the module.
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

/// Where the checks read the window server and the Dock. Tests supply a script
/// instead, so the rules run without a real Dock.
trait Readings {
    fn snapshot(&self, scope: VisibilityScope) -> Option<Snapshot>;
    /// The prepared Dock window, while its Dock process is still running.
    fn current_dock(&self) -> Option<DockWindow>;
    fn sample_dock(&self, until: Instant, fence: &WitnessFence) -> Option<DockSample>;
}

struct LiveReadings {
    pid: u32,
    generation: u64,
    window_id: u32,
    dock: Option<DockOverlayWitness>,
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

    fn current_dock(&self) -> Option<DockWindow> {
        DockWindow::current(self.dock.as_ref()?)
    }

    fn sample_dock(&self, until: Instant, fence: &WitnessFence) -> Option<DockSample> {
        let sample = self.dock.as_ref()?.sample(until, fence.clone()).ok()?;
        Some(DockSample {
            pixels: (sample.total, sample.nonzero),
            returned_at: Instant::now(),
        })
    }
}

/// The exact target and optional single-window Dock witness prepared before any
/// front request. Only the Dock witness reads alpha during visibility checks.
///
/// Used in this order: `sample_before_front`, then in front `check_before`,
/// the pixels and `check_after`, and `sample_after_restore` once the person's
/// app is back.
pub struct PreparedFrontedVisibility {
    target: FrontedWindow,
    generation: u64,
    /// The Dock window found over the target while preparing.
    dock: Option<DockWindow>,
    readings: Box<dyn Readings>,
    evidence: Option<DockEvidence>,
    /// Set once the check before the pixels relied on `evidence`.
    exemption: Option<DockExemption>,
}

impl PreparedFrontedVisibility {
    pub fn prepare(
        pid: u32,
        generation: u64,
        window_id: u32,
    ) -> Result<Self, FrontedVisibilityPrepareError> {
        let frame = crate::window_image::visible_window_frame(pid, window_id)
            .ok_or(FrontedVisibilityPrepareError::WindowNotOnScreen)?;
        let dock = DockOverlayWitness::prepare_for_rect(frame, true).map_err(|error| error.kind)?;
        Ok(Self {
            target: FrontedWindow {
                pid,
                id: window_id,
                bounds: Rect::from_frame(frame),
            },
            generation,
            dock: dock.as_ref().map(DockWindow::prepared),
            readings: Box::new(LiveReadings {
                pid,
                generation,
                window_id,
                dock,
            }),
            evidence: None,
            exemption: None,
        })
    }

    /// The last step before the target is brought forward: sample the Dock
    /// window over it. A target the Dock doesn't cover takes no sample. An
    /// error means the target must not come forward for a picture, because the
    /// picture could not be returned. `fence` closes when the call ends.
    pub fn sample_before_front(&mut self, fence: &WitnessFence) -> Result<(), VisibilityDecision> {
        let Some(dock) = self.dock else {
            return Ok(());
        };
        self.evidence = dock.sample_once(
            fence,
            || self.readings.current_dock(),
            || {
                #[cfg(feature = "desk-probe")]
                let _step = crate::picture_probe_timing::Step::new(
                    crate::picture_probe_timing::token(self.target.id),
                    "dock_witness_started",
                    "dock_witness_returned",
                );
                self.readings
                    .sample_dock(Instant::now() + DOCK_SAMPLE_LIMIT, fence)
            },
        );
        self.evidence.map(drop).ok_or(COVERED)
    }

    pub fn check_before(&mut self) -> (VisibilityDecision, Option<FrontedWindowProof>) {
        let (verdict, exemption) = self.target.observe_before(
            |scope| self.readings.snapshot(scope),
            || self.readings.current_dock(),
            self.evidence,
        );
        self.exemption = exemption;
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
            || self.readings.current_dock(),
            self.relied_on(),
        )
    }

    /// Sample the same Dock window again once the person's app is back in
    /// front. The pixels may only be returned if this answers `FullyVisible`.
    /// No sample is taken if the check before the pixels didn't need the first
    /// one. `fence` closes when the call ends or the screen locks.
    pub fn sample_after_restore(&self, fence: &WitnessFence) -> VisibilityDecision {
        let Some(first) = self.relied_on() else {
            return VISIBLE;
        };
        first.renewed(
            fence,
            || self.readings.current_dock(),
            || {
                #[cfg(feature = "desk-probe")]
                let _step = crate::picture_probe_timing::Step::new(
                    crate::picture_probe_timing::token(self.target.id),
                    "dock_post_witness_started",
                    "dock_post_witness_returned",
                );
                self.readings
                    .sample_dock(Instant::now() + DOCK_SAMPLE_LIMIT, fence)
            },
        )
    }

    /// The first sample, if the check before the pixels relied on it.
    fn relied_on(&self) -> Option<DockEvidence> {
        self.evidence.filter(|_| self.exemption.is_some())
    }

    pub fn exemption(&self) -> Option<DockExemption> {
        self.exemption
    }
}

/// Readings a test supplies in place of the window server and the Dock. The
/// target is always the frontmost window.
#[cfg(any(test, feature = "test-support"))]
pub struct ScriptedVisibility {
    pub pid: u32,
    pub window_id: u32,
    /// The Dock window found over the target while preparing.
    pub dock: Option<u32>,
    /// Called for each window list: the Dock window over the target then.
    pub dock_in_list: Box<dyn Fn() -> Option<u32>>,
    /// Called for each Dock sample: its pixels, how many are not fully
    /// transparent, and when it returned.
    pub sample: Box<dyn Fn() -> Option<(usize, usize, Instant)>>,
}

#[cfg(any(test, feature = "test-support"))]
impl ScriptedVisibility {
    const DOCK_PID: u32 = 1133;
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
            dock: self.current_dock(),
            readings: Box::new(self),
            evidence: None,
            exemption: None,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Readings for ScriptedVisibility {
    fn snapshot(&self, _: VisibilityScope) -> Option<Snapshot> {
        let window = |pid, id, layer, frame| Window {
            cursor_picture: false,
            id: Some(id),
            pid: Some(pid),
            bounds: Some(Rect::from_frame(frame)),
            alpha: Some(1.0),
            layer: Some(layer),
        };
        let dock = (self.dock_in_list)().map(|id| window(Self::DOCK_PID, id, 20, Self::DISPLAY));
        let target = window(self.pid, self.window_id, 0, Self::TARGET);
        Some((
            dock.into_iter().chain([target]).collect(),
            vec![Rect::from_frame(Self::DISPLAY)],
        ))
    }

    fn current_dock(&self) -> Option<DockWindow> {
        self.dock.map(|id| DockWindow {
            pid: Self::DOCK_PID,
            generation: 1,
            id,
            bounds: Rect::from_frame(Self::DISPLAY),
        })
    }

    fn sample_dock(&self, _: Instant, _: &WitnessFence) -> Option<DockSample> {
        let (total, nonzero, returned_at) = (self.sample)()?;
        Some(DockSample {
            pixels: (total, nonzero),
            returned_at,
        })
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
    let Ok(Some(witness)) = DockOverlayWitness::prepare_for_rect_until(frame, true, Some(until))
    else {
        return visibility;
    };
    let Some(dock) = DockWindow::current(&witness) else {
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
    if DockWindow::current(&witness)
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
    use crate::macos::dock_overlay::is_dock_bundle;
    use std::cell::Cell;

    const DOCK: u32 = 1133;
    const TARGET: u32 = 92466;
    const TARGET_WINDOW: u32 = 7207;
    const DOCK_WINDOW: u32 = 37;
    const PIXELS: usize = 276_832;

    const EXEMPTION: Option<DockExemption> = Some(DockExemption {
        window_id: DOCK_WINDOW,
        sample_count: PIXELS,
    });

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

        fn prepared_dock(&self) -> Option<DockWindow> {
            is_dock_bundle(self.dock_bundle).then_some(DockWindow {
                pid: DOCK,
                generation: 1,
                id: DOCK_WINDOW,
                bounds: self.display,
            })
        }

        /// The sample taken before the target comes forward.
        fn first_sample(&self) -> Option<DockEvidence> {
            self.prepared_dock()?.sample_once(
                &open(),
                || self.prepared_dock(),
                || {
                    self.sample_calls.set(self.sample_calls.get() + 1);
                    sample_of(PIXELS, self.nonzero_samples)
                },
            )
        }

        fn before(&self) -> (VisibilityDecision, Option<DockExemption>) {
            self.before_with(self.first_sample())
        }

        fn before_with(
            &self,
            evidence: Option<DockEvidence>,
        ) -> (VisibilityDecision, Option<DockExemption>) {
            self.target.observe_before(
                |scope| Some(self.snapshot(scope)),
                || self.prepared_dock(),
                evidence,
            )
        }

        fn after(&self, evidence: Option<DockEvidence>) -> VisibilityDecision {
            self.target.observe_after(
                |scope| Some(self.snapshot(scope)),
                || self.prepared_dock(),
                evidence,
            )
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

    fn sample_of(total: usize, nonzero: usize) -> Option<DockSample> {
        Some(DockSample {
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
            let frame = Rect::from_frame([600.0, 300.0, 28.0, 40.0]);
            let mut above = entry(420, 6, 2_147_483_630, frame);
            above.cursor_picture = pointer;
            windows.windows.insert(0, above);
            let evidence = windows.first_sample();
            let (verdict, exemption) = windows.before_with(evidence);
            assert_eq!(verdict, expected, "pointer: {pointer}");
            assert_eq!(exemption.is_some(), pointer);
            assert_eq!(windows.after(evidence), expected, "pointer: {pointer}");
        }
    }

    fn exact_match_control() {
        let windows = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = windows.first_sample();
        assert_eq!(windows.sample_calls.get(), 1);
        assert_eq!(windows.before_with(evidence), (VISIBLE, EXEMPTION));
        assert_eq!(windows.after(evidence), VISIBLE);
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
        assert_eq!(windows.before(), (COVERED, None));
        assert_eq!(windows.sample_calls.get(), 0);
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_the_wrong_layer() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.windows[0].layer = Some(21);
        assert_eq!(windows.before(), (COVERED, None));
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_a_window_larger_than_the_display() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.windows[0].bounds.as_mut().unwrap().width += 1.0;
        assert_eq!(windows.before(), (COVERED, None));
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_a_second_covering_window() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.windows.insert(
            1,
            entry(69_489, 10, 1, Rect::from_frame([350.0, 150.0, 100.0, 50.0])),
        );
        assert_eq!(windows.before(), (COVERED, None));
        exact_match_control();
    }

    #[test]
    fn dock_exemption_accepts_a_partly_opaque_sample() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.nonzero_samples = 656 * 5; // A five-pixel Dock strip across the target.
        assert_eq!(windows.before(), (VISIBLE, EXEMPTION));
        assert_eq!(windows.sample_calls.get(), 1);
        assert_eq!(windows.after(windows.first_sample()), VISIBLE);
    }

    #[test]
    fn dock_exemption_refuses_a_fully_opaque_sample() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.nonzero_samples = PIXELS;
        assert_eq!(windows.before(), (COVERED, None));
        assert_eq!(windows.sample_calls.get(), 1);
    }

    #[test]
    fn dock_exemption_refuses_an_empty_sample() {
        let windows = RecordedWindowList::textedit_with_dock_overlay();
        let dock = windows.prepared_dock();
        let empty = dock
            .unwrap()
            .sample_once(&open(), || dock, || sample_of(0, 0));
        assert_eq!(empty, None);
        assert_eq!(windows.before_with(empty), (COVERED, None));
    }

    #[test]
    fn dock_exemption_refuses_when_the_target_was_not_confirmed_frontmost() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.lose_front();
        assert_eq!(windows.before(), (UNKNOWN, None));
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_when_the_target_loses_front_after_capture() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = windows.first_sample();
        assert_eq!(windows.before_with(evidence), (VISIBLE, EXEMPTION));
        windows.lose_front();
        assert_eq!(windows.after(evidence), UNKNOWN);
    }

    #[test]
    fn at_or_above_target_and_full_lists_agree_on_cover() {
        let recorded_scene = |kind| {
            let mut scene = RecordedWindowList::textedit_with_dock_overlay();
            match kind {
                "second cover" => scene.windows.insert(
                    1,
                    entry(69_489, 10, 1, Rect::from_frame([350.0, 150.0, 100.0, 50.0])),
                ),
                "Dock absent" => {
                    scene.windows.remove(0);
                }
                _ => {}
            }
            scene
        };
        for (kind, expected) in [
            ("sole Dock", (COVERED, true)),
            ("second cover", (COVERED, false)),
            ("Dock absent", (VISIBLE, false)),
        ] {
            for scope in [VisibilityScope::AllOnScreen, VisibilityScope::ThroughTarget] {
                let scene = recorded_scene(kind);
                let scoped = recorded_scene(kind).snapshot(scope);
                assert_eq!(
                    scene
                        .target
                        .inspect(&scoped.0, &scoped.1, scene.prepared_dock()),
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
        let replaced = DockWindow { id: 38, ..dock };
        let resized = DockWindow {
            bounds: Rect::from_frame([0.0, 0.0, 1920.0, 1080.0]),
            ..dock
        };
        let restarted = DockWindow {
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
                live.target.observe_before(snapshot, || current, evidence),
                (COVERED, None),
                "{difference}"
            );
            assert_eq!(
                live.target.observe_after(snapshot, || current, evidence),
                COVERED,
                "{difference}"
            );
        }
        exact_match_control();
    }

    #[test]
    fn a_dock_cover_that_was_not_there_before_the_front_is_a_real_cover() {
        let scene = RecordedWindowList::textedit_with_dock_overlay();
        assert_eq!(scene.before_with(None), (COVERED, None));

        // It wasn't over the target when the pixels were requested either, so
        // that check didn't rely on the first sample.
        let dock_in_list = std::rc::Rc::new(Cell::new(None));
        let mut picture = scripted(Some(DOCK_WINDOW), dock_in_list.clone(), vec![(1, 0, 0)]);
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        assert_eq!(picture.check_before().0, VISIBLE);
        dock_in_list.set(Some(DOCK_WINDOW));
        assert_eq!(picture.check_after(&open()), COVERED);
    }

    type DockInList = std::rc::Rc<Cell<Option<u32>>>;

    /// Each sample is its pixels, how many are not fully transparent, and the
    /// milliseconds after the first at which it returned. A sample beyond the
    /// list fails the test.
    fn scripted(
        dock: Option<u32>,
        dock_in_list: DockInList,
        samples: Vec<(usize, usize, u64)>,
    ) -> PreparedFrontedVisibility {
        let started = Instant::now();
        let samples = std::cell::RefCell::new(samples.into_iter());
        ScriptedVisibility {
            pid: TARGET,
            window_id: TARGET_WINDOW,
            dock,
            dock_in_list: Box::new(move || dock_in_list.get()),
            sample: Box::new(move || {
                let (total, nonzero, after_ms) =
                    samples.borrow_mut().next().expect("no sample is due");
                // An empty sample stands for one that failed.
                (total != 0).then(|| (total, nonzero, started + Duration::from_millis(after_ms)))
            }),
        }
        .prepared()
    }

    fn covered_by_dock(samples: Vec<(usize, usize, u64)>) -> PreparedFrontedVisibility {
        scripted(
            Some(DOCK_WINDOW),
            std::rc::Rc::new(Cell::new(Some(DOCK_WINDOW))),
            samples,
        )
    }

    #[test]
    fn a_first_sample_that_shows_nothing_keeps_the_target_back() {
        for failed in [(0, 0, 0), (PIXELS, PIXELS, 0)] {
            let mut picture = covered_by_dock(vec![failed]);
            assert_eq!(picture.sample_before_front(&open()), Err(COVERED));
            // Even if the caller went on, no proof allows a pixel request.
            let (verdict, proof) = picture.check_before();
            assert_eq!(verdict, COVERED);
            assert!(proof.is_none());
        }
        let ended: WitnessFence = std::sync::Arc::new(|| false);
        assert_eq!(
            covered_by_dock(Vec::new()).sample_before_front(&ended),
            Err(COVERED),
            "an ended call takes no sample"
        );
    }

    #[test]
    fn a_dock_that_restarts_during_a_sample_gives_no_evidence() {
        let dock = RecordedWindowList::textedit_with_dock_overlay()
            .prepared_dock()
            .unwrap();
        let restarted = Cell::new(false);
        let evidence = dock.sample_once(
            &open(),
            || (!restarted.get()).then_some(dock),
            || {
                restarted.set(true);
                sample_of(PIXELS, 0)
            },
        );
        assert_eq!(evidence, None);
    }

    /// The verdict after the restore, with both checks in front passed.
    fn after_restore(second: (usize, usize, u64)) -> VisibilityDecision {
        let mut picture = covered_by_dock(vec![(PIXELS, 0, 0), second]);
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        let (verdict, proof) = picture.check_before();
        assert_eq!(verdict, VISIBLE);
        assert!(proof.is_some());
        assert_eq!(picture.exemption(), EXEMPTION);
        assert_eq!(picture.check_after(&open()), VISIBLE);
        picture.sample_after_restore(&open())
    }

    #[test]
    fn dock_picture_is_allowed_if_both_witnesses_show_exposure() {
        assert_eq!(after_restore((PIXELS, 0, 300)), VISIBLE);
    }

    #[test]
    fn dock_picture_is_withheld_if_the_same_overlay_becomes_opaque() {
        assert_eq!(after_restore((PIXELS, PIXELS, 300)), COVERED);
    }

    #[test]
    fn dock_picture_is_withheld_without_a_usable_second_witness() {
        assert_eq!(after_restore((0, 0, 300)), COVERED);
    }

    #[test]
    fn dock_picture_is_withheld_if_the_witnesses_are_too_far_apart() {
        assert_eq!(after_restore((PIXELS, 0, 1_500)), VISIBLE);
        assert_eq!(after_restore((PIXELS, 0, 1_501)), COVERED);
    }

    #[test]
    fn an_ended_call_takes_no_second_sample_and_gets_no_picture() {
        let mut picture = covered_by_dock(vec![(PIXELS, 0, 0)]);
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        assert_eq!(picture.check_before().0, VISIBLE);
        assert_eq!(picture.check_after(&open()), VISIBLE);
        let ended: WitnessFence = std::sync::Arc::new(|| false);
        assert_eq!(picture.sample_after_restore(&ended), COVERED);
    }

    /// The first check relied on the first sample, so the second is due even
    /// if the Dock window has left the list by the time the pixels arrived.
    #[test]
    fn dock_picture_still_needs_the_second_witness_when_the_overlay_leaves() {
        for (nonzero, expected) in [(0, VISIBLE), (PIXELS, COVERED)] {
            let dock_in_list = std::rc::Rc::new(Cell::new(Some(DOCK_WINDOW)));
            let mut picture = scripted(
                Some(DOCK_WINDOW),
                dock_in_list.clone(),
                vec![(PIXELS, 0, 0), (PIXELS, nonzero, 300)],
            );
            assert_eq!(picture.sample_before_front(&open()), Ok(()));
            assert_eq!(picture.check_before().0, VISIBLE);
            dock_in_list.set(None);
            assert_eq!(picture.check_after(&open()), VISIBLE);
            assert_eq!(picture.sample_after_restore(&open()), expected);
        }
    }

    #[test]
    fn a_target_without_a_dock_cover_is_never_sampled() {
        let mut picture = scripted(None, DockInList::default(), Vec::new());
        assert_eq!(picture.sample_before_front(&open()), Ok(()));
        let (verdict, proof) = picture.check_before();
        assert_eq!(verdict, VISIBLE);
        assert!(proof.is_some());
        assert_eq!(picture.exemption(), None);
        assert_eq!(picture.check_after(&open()), VISIBLE);
        assert_eq!(picture.sample_after_restore(&open()), VISIBLE);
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
            || scene.prepared_dock(),
            evidence,
        );
        assert_eq!(before, (VISIBLE, EXEMPTION));
        scene.lose_front();
        assert_eq!(
            scene.target.observe_after(
                |scope| {
                    reads.borrow_mut().push(scope);
                    Some(scene.snapshot(scope))
                },
                || scene.prepared_dock(),
                evidence,
            ),
            UNKNOWN,
            "focus lost after pixels arrived must withhold the image",
        );
        assert_eq!(reads.into_inner(), [ThroughTarget, AllOnScreen]);
    }
}
