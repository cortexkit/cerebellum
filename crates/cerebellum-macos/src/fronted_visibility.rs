//! Certify one prepared window before and after a fronted picture.

use std::time::Instant;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockExemption {
    pub window_id: u32,
    pub sample_count: usize,
}

#[derive(Clone, Copy)]
struct DockWindow {
    pid: u32,
    id: u32,
    bounds: Rect,
}

impl DockWindow {
    fn current(witness: &DockOverlayWitness) -> Option<Self> {
        witness.same_generation().then(|| Self {
            pid: witness.dock_pid,
            id: witness.window_id,
            bounds: Rect::from_frame(witness.window_rect),
        })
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

    fn exemption(self, sample: Option<(usize, usize)>) -> Option<DockExemption> {
        // A fully opaque raster is a real cover, not the Dock's transparent overlay.
        let (total, _) = sample.filter(|(total, nonzero)| nonzero < total)?;
        Some(DockExemption {
            window_id: self.id,
            sample_count: total,
        })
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
    fn observe_before(
        &self,
        mut snapshot: impl FnMut(VisibilityScope) -> Option<Snapshot>,
        mut current_dock: impl FnMut() -> Option<DockWindow>,
        sample: impl FnOnce() -> Option<(usize, usize)>,
    ) -> (VisibilityDecision, Option<DockExemption>, bool) {
        let Some((windows, displays)) = snapshot(VisibilityScope::ThroughTarget) else {
            return (UNKNOWN, None, false);
        };
        let mut attempted_witness = false;
        let (verdict, exemption) =
            self.sample_if_covered(&windows, &displays, current_dock(), || {
                attempted_witness = true;
                sample()
            });
        if exemption.is_none() {
            return (verdict, None, attempted_witness);
        }
        // Focus or cover can change while ScreenCaptureKit samples the Dock
        // window's alpha. Recheck before acquiring the target's pixels.
        let verdict =
            snapshot(VisibilityScope::ThroughTarget).map_or(UNKNOWN, |(windows, displays)| {
                self.recheck_with_witness(&windows, &displays, current_dock(), exemption)
            });
        (verdict, exemption, false)
    }

    fn observe_after(
        &self,
        mut snapshot: impl FnMut(VisibilityScope) -> Option<Snapshot>,
        mut current_dock: impl FnMut() -> Option<DockWindow>,
        exemption: Option<DockExemption>,
        sample: impl FnOnce() -> Option<(usize, usize)>,
    ) -> VisibilityDecision {
        let Some((windows, displays)) = snapshot(VisibilityScope::AllOnScreen) else {
            return UNKNOWN;
        };
        // The same Dock surface can change alpha without changing the window
        // list. Renew the witness only if that surface still covers the target.
        let dock = current_dock()
            .filter(|dock| exemption.is_some_and(|evidence| dock.id == evidence.window_id));
        let (verdict, renewed) = self.sample_if_covered(&windows, &displays, dock, sample);
        if renewed.is_none() {
            return verdict;
        }
        // Sampling waits on ScreenCaptureKit. Check focus and cover again before
        // certifying the target pixels, just as after the pre-capture sample.
        snapshot(VisibilityScope::ThroughTarget).map_or(UNKNOWN, |(windows, displays)| {
            self.recheck_with_witness(&windows, &displays, current_dock(), renewed)
        })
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

    fn sample_if_covered(
        &self,
        windows: &[Window],
        displays: &[Rect],
        dock: Option<DockWindow>,
        sample: impl FnOnce() -> Option<(usize, usize)>,
    ) -> (VisibilityDecision, Option<DockExemption>) {
        let (verdict, sole_dock) = self.inspect(windows, displays, dock);
        if let Some(dock) = dock.filter(|_| sole_dock) {
            // Like other higher-layer covers, the Dock only blocks the picture
            // if it covers the whole target. Require at least one zero-alpha pixel.
            if let Some(exemption) = dock.exemption(sample()) {
                return (VISIBLE, Some(exemption));
            }
        }
        (verdict, None)
    }

    fn recheck_with_witness(
        &self,
        windows: &[Window],
        displays: &[Rect],
        dock: Option<DockWindow>,
        evidence: Option<DockExemption>,
    ) -> VisibilityDecision {
        let (verdict, sole_dock) = self.inspect(windows, displays, dock);
        if sole_dock
            && dock
                .zip(evidence)
                .is_some_and(|(dock, exemption)| dock.id == exemption.window_id)
        {
            VISIBLE
        } else {
            verdict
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

/// The exact target and optional single-window Dock witness prepared before any
/// front request. Only the Dock witness reads alpha during visibility checks.
pub struct PreparedFrontedVisibility {
    target: FrontedWindow,
    generation: u64,
    dock: Option<DockOverlayWitness>,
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
            dock,
            exemption: None,
        })
    }

    fn snapshot(&self, scope: VisibilityScope) -> Option<Snapshot> {
        #[cfg(feature = "desk-probe")]
        let _step = crate::picture_probe_timing::Step::new(
            crate::picture_probe_timing::token(self.target.id),
            "visibility_snapshot_started",
            "visibility_snapshot_returned",
        );
        if crate::process_start_time_micros(self.target.pid) != Some(self.generation) {
            return None;
        }
        crate::window_image::fronted_visibility_snapshot(self.target.pid, self.target.id, scope)
    }

    fn current_dock(&self) -> Option<DockWindow> {
        DockWindow::current(self.dock.as_ref()?)
    }

    fn sample_dock(&self, until: Option<Instant>, fence: &WitnessFence) -> Option<(usize, usize)> {
        let sample = self.dock.as_ref()?.sample(until?, fence.clone()).ok()?;
        Some((sample.total, sample.nonzero))
    }

    pub fn check_before(
        &mut self,
        until: Option<Instant>,
        fence: &WitnessFence,
    ) -> (VisibilityDecision, Option<FrontedWindowProof>, bool) {
        let (verdict, exemption, dock_witness_failed) = self.target.observe_before(
            |scope| self.snapshot(scope),
            || self.current_dock(),
            || {
                #[cfg(feature = "desk-probe")]
                let _step = crate::picture_probe_timing::Step::new(
                    crate::picture_probe_timing::token(self.target.id),
                    "dock_witness_started",
                    "dock_witness_returned",
                );
                self.sample_dock(until, fence)
            },
        );
        self.exemption = exemption;
        let proof = (verdict.0 == WindowVisibility::FullyVisible).then_some(FrontedWindowProof {
            pid: self.target.pid,
            generation: self.generation,
            id: self.target.id,
            bounds: self.target.bounds,
        });
        (verdict, proof, dock_witness_failed)
    }

    pub fn check_after(&self, until: Option<Instant>, fence: &WitnessFence) -> VisibilityDecision {
        #[cfg(feature = "desk-probe")]
        let _step = crate::picture_probe_timing::Step::new(
            crate::picture_probe_timing::token(self.target.id),
            "visibility_recheck_started",
            "visibility_recheck_returned",
        );
        self.target.observe_after(
            |scope| if fence() { self.snapshot(scope) } else { None },
            || self.current_dock(),
            self.exemption,
            || {
                #[cfg(feature = "desk-probe")]
                let _step = crate::picture_probe_timing::Step::new(
                    crate::picture_probe_timing::token(self.target.id),
                    "dock_post_witness_started",
                    "dock_post_witness_returned",
                );
                self.sample_dock(until, fence)
            },
        )
    }

    pub fn exemption(&self) -> Option<DockExemption> {
        self.exemption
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
    const COVERED: VisibilityDecision = (
        WindowVisibility::Covered,
        VisibilityRule::HigherLayerUnionCoverage,
    );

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
                id: DOCK_WINDOW,
                bounds: self.display,
            })
        }

        fn before(&self) -> (VisibilityDecision, Option<DockExemption>) {
            self.target.sample_if_covered(
                &self.windows,
                &[self.display],
                self.prepared_dock(),
                || {
                    self.sample_calls.set(self.sample_calls.get() + 1);
                    Some((PIXELS, self.nonzero_samples))
                },
            )
        }

        fn recheck_with_witness(&self, evidence: Option<DockExemption>) -> VisibilityDecision {
            self.target.recheck_with_witness(
                &self.windows,
                &[self.display],
                self.prepared_dock(),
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

        fn snapshot(mut self, scope: VisibilityScope) -> Snapshot {
            if scope == VisibilityScope::ThroughTarget {
                let target = self
                    .windows
                    .iter()
                    .position(|window| window.id == Some(TARGET_WINDOW))
                    .unwrap();
                self.windows.truncate(target + 1);
            }
            (self.windows, vec![self.display])
        }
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

    fn exact_match_control() {
        let windows = RecordedWindowList::textedit_with_dock_overlay();
        let evidence = Some(DockExemption {
            window_id: DOCK_WINDOW,
            sample_count: PIXELS,
        });
        assert_eq!(windows.before(), (VISIBLE, evidence));
        assert_eq!(windows.sample_calls.get(), 1);
        assert_eq!(windows.recheck_with_witness(evidence), VISIBLE);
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
        assert_eq!(windows.sample_calls.get(), 0);
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_a_window_larger_than_the_display() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.windows[0].bounds.as_mut().unwrap().width += 1.0;
        assert_eq!(windows.before(), (COVERED, None));
        assert_eq!(windows.sample_calls.get(), 0);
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
        assert_eq!(windows.sample_calls.get(), 0);
        exact_match_control();
    }

    #[test]
    fn dock_exemption_accepts_a_partly_opaque_sample() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.nonzero_samples = 656 * 5; // A five-pixel Dock strip across the target.
        let evidence = Some(DockExemption {
            window_id: DOCK_WINDOW,
            sample_count: PIXELS,
        });
        assert_eq!(windows.before(), (VISIBLE, evidence));
        assert_eq!(windows.sample_calls.get(), 1);
        assert_eq!(windows.recheck_with_witness(evidence), VISIBLE);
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
        assert_eq!(
            windows.target.sample_if_covered(
                &windows.windows,
                &[windows.display],
                windows.prepared_dock(),
                || Some((0, 0)),
            ),
            (COVERED, None)
        );
    }

    #[test]
    fn dock_exemption_refuses_when_the_target_was_not_confirmed_frontmost() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        windows.lose_front();
        assert_eq!(windows.before(), (UNKNOWN, None));
        assert_eq!(windows.sample_calls.get(), 0);
        exact_match_control();
    }

    #[test]
    fn dock_exemption_refuses_when_the_target_loses_front_after_capture() {
        let mut windows = RecordedWindowList::textedit_with_dock_overlay();
        let (state, evidence) = windows.before();
        assert_eq!(state, VISIBLE);
        assert!(evidence.is_some());
        windows.lose_front();
        assert_eq!(windows.recheck_with_witness(evidence), UNKNOWN);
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

    #[test]
    fn failed_dock_witness_keeps_the_same_covered_verdict() {
        let scene = RecordedWindowList::textedit_with_dock_overlay();
        let snapshot =
            |scope| Some(RecordedWindowList::textedit_with_dock_overlay().snapshot(scope));
        for failed_sample in [None, Some((0, 0)), Some((PIXELS, PIXELS))] {
            assert_eq!(
                scene
                    .target
                    .observe_before(snapshot, || scene.prepared_dock(), || failed_sample),
                (COVERED, None, true)
            );
        }
        assert_eq!(
            scene
                .target
                .observe_before(snapshot, || None, || panic!("no matching Dock")),
            (COVERED, None, false)
        );
    }

    #[test]
    fn dock_picture_is_withheld_if_the_same_overlay_becomes_opaque() {
        assert_eq!(
            picture_after_dock_samples(Some((PIXELS, PIXELS))),
            (COVERED, 1)
        );
    }

    #[test]
    fn dock_picture_is_allowed_if_both_witnesses_show_exposure() {
        assert_eq!(picture_after_dock_samples(Some((PIXELS, 0))), (VISIBLE, 1));
    }

    #[test]
    fn dock_picture_is_withheld_without_a_usable_second_witness() {
        for sample in [None, Some((0, 0))] {
            assert_eq!(picture_after_dock_samples(sample), (COVERED, 1));
        }
    }

    fn picture_after_dock_samples(
        after_sample: Option<(usize, usize)>,
    ) -> (VisibilityDecision, usize) {
        let scene = RecordedWindowList::textedit_with_dock_overlay();
        // Every list contains the same Dock and target; only pixel alpha changes.
        let snapshot =
            |scope| Some(RecordedWindowList::textedit_with_dock_overlay().snapshot(scope));
        let (before, evidence, failed) =
            scene
                .target
                .observe_before(snapshot, || scene.prepared_dock(), || Some((PIXELS, 0)));
        assert_eq!(before, VISIBLE);
        assert!(evidence.is_some());
        assert!(!failed);

        let after_calls = Cell::new(0);
        let after = scene.target.observe_after(
            snapshot,
            || scene.prepared_dock(),
            evidence,
            || {
                after_calls.set(after_calls.get() + 1);
                after_sample
            },
        );
        (after, after_calls.get())
    }

    #[test]
    fn dock_picture_does_not_resample_when_the_overlay_no_longer_covers() {
        let scene = RecordedWindowList::textedit_with_dock_overlay();
        let (before, evidence) = scene.before();
        assert_eq!(before, VISIBLE);
        assert!(evidence.is_some());

        assert_eq!(
            scene.target.observe_after(
                |scope| {
                    let mut live = RecordedWindowList::textedit_with_dock_overlay();
                    live.windows.remove(0);
                    Some(live.snapshot(scope))
                },
                || scene.prepared_dock(),
                evidence,
                || panic!("the target is already visible without the Dock exemption"),
            ),
            VISIBLE,
        );
    }

    #[test]
    fn dock_picture_is_withheld_if_focus_leaves_during_the_second_witness() {
        let scene = RecordedWindowList::textedit_with_dock_overlay();
        let (before, evidence) = scene.before();
        assert_eq!(before, VISIBLE);
        assert!(evidence.is_some());

        let lost_front = Cell::new(false);
        assert_eq!(
            scene.target.observe_after(
                |scope| {
                    let mut live = RecordedWindowList::textedit_with_dock_overlay();
                    if lost_front.get() {
                        live.lose_front();
                    }
                    Some(live.snapshot(scope))
                },
                || scene.prepared_dock(),
                evidence,
                || {
                    lost_front.set(true);
                    Some((PIXELS, 0))
                },
            ),
            UNKNOWN,
        );
    }

    #[test]
    fn picture_only_reads_the_full_list_after_capture() {
        use VisibilityScope::{AllOnScreen, ThroughTarget};

        let scene = RecordedWindowList::textedit_with_dock_overlay();
        let pixels_arrived = Cell::new(false);
        let reads = std::cell::RefCell::new(Vec::new());
        let snapshot = |scope| {
            reads.borrow_mut().push((pixels_arrived.get(), scope));
            let mut live = RecordedWindowList::textedit_with_dock_overlay();
            if pixels_arrived.get() {
                live.lose_front();
            }
            Some(live.snapshot(scope))
        };
        let (before, evidence, dock_witness_failed) =
            scene
                .target
                .observe_before(snapshot, || scene.prepared_dock(), || Some((PIXELS, 0)));
        assert_eq!(before, VISIBLE);
        assert!(evidence.is_some());
        assert!(!dock_witness_failed);
        pixels_arrived.set(true);
        assert_eq!(
            scene.target.observe_after(
                snapshot,
                || scene.prepared_dock(),
                evidence,
                || { panic!("a Dock sample cannot certify a target that lost focus") }
            ),
            UNKNOWN,
            "focus lost after pixels arrived must withhold the image",
        );
        assert_eq!(
            reads.into_inner(),
            [
                (false, ThroughTarget),
                (false, ThroughTarget),
                (true, AllOnScreen)
            ],
        );
    }
}
