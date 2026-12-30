//! Observations collected only by a manually enabled desk probe.

#[cfg(windows)]
use std::future::Future;
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::time::Duration;

#[cfg(windows)]
tokio::task_local! {
    static WINDOWS_IMAGE_PHASE: std::cell::RefCell<Option<tokio::sync::oneshot::Sender<Duration>>>;
}

/// Observe only the background image phase of the Windows desk call. The
/// observation is separate from the served reply and cannot outlive this call.
#[cfg(windows)]
pub async fn windows_image_phase<T>(work: impl Future<Output = T>) -> (T, Option<Duration>) {
    let (observed, mut elapsed) = tokio::sync::oneshot::channel();
    let result = WINDOWS_IMAGE_PHASE
        .scope(std::cell::RefCell::new(Some(observed)), work)
        .await;
    (result, elapsed.try_recv().ok())
}

#[cfg(windows)]
pub(crate) fn take_windows_image_phase() -> Option<tokio::sync::oneshot::Sender<Duration>> {
    WINDOWS_IMAGE_PHASE
        .try_with(|phase| phase.take())
        .ok()
        .flatten()
}

#[cfg(target_os = "linux")]
pub const LINUX_LAUNCH_DISCOVERY_TIMEOUT: Duration =
    crate::computer_capability::linux::LAUNCH_DISCOVERY_TIMEOUT;

/// Pending activations observed by the bounded cleanup task, with milliseconds
/// from request to landing. Reading these records does not sample the desktop.
#[cfg(target_os = "macos")]
pub fn take_fronting_landings() -> Vec<(u32, u64)> {
    crate::computer_capability::restore::take_landings()
}

#[cfg(target_os = "macos")]
pub use crate::computer_capability::restore::probe_timing::FrontingTiming;

/// Make the restores of calls that begin from now on ask for the person's
/// application by activation (all windows) first and by accessibility second,
/// the reverse of production order; `false` returns to production order. Only
/// desk-probe builds have this, so the probe can compare both orders in one
/// run.
#[cfg(target_os = "macos")]
pub fn set_restore_activate_first(activate_first: bool) {
    crate::computer_capability::restore::probe_timing::set_restore_activate_first(activate_first);
}

/// Drain passive front/restore confirmations after the probe's cleanup spacing.
/// These records do not sample the desktop or change the production bound.
#[cfg(target_os = "macos")]
pub fn take_fronting_timings() -> Vec<FrontingTiming> {
    crate::computer_capability::restore::probe_timing::take_timings()
}

/// One look of the wait that follows a press on a menu item: when it was
/// taken, what it showed apart from the menus, and whether it ended the
/// wait. It holds text of the application, so it is kept only while a probe
/// that owns the pressed document asks for it.
#[derive(Debug, Clone)]
pub struct MenuLook {
    pub began: std::time::Instant,
    pub took: Duration,
    /// Something outside every menu of the menu bar, and outside the item's
    /// own menu, differed from the read the look was compared with: the one
    /// before the press, or, once the person's application was back in front,
    /// the last one before that.
    pub differs: bool,
    /// Another menu of the menu bar differed from it, which doesn't end the
    /// wait.
    pub menus_differ: bool,
    pub differences: Vec<cerebellum_computer::app_state::session::BesideDifference>,
    /// How many elements outside the menus the read had.
    pub lines: usize,
    pub menu_open: bool,
    /// What the pressed item said in the read before the press.
    pub item_before: String,
    /// What it says now.
    pub item_line: Option<String>,
    /// The look before showed exactly the same.
    pub same_as_before: bool,
    /// Why the wait ended with this look, when it did.
    pub ended: Option<&'static str>,
}

impl MenuLook {
    /// A last read that the deadline cut short, so the look before it counts.
    pub(crate) fn cut_short(began: std::time::Instant, item_before: &str) -> Self {
        Self {
            began,
            took: began.elapsed(),
            differs: false,
            menus_differ: false,
            differences: Vec::new(),
            lines: 0,
            menu_open: false,
            item_before: item_before.to_owned(),
            item_line: None,
            same_as_before: false,
            ended: Some("cut_short"),
        }
    }
}

static MENU_LOOKS: std::sync::Mutex<Option<Vec<MenuLook>>> = std::sync::Mutex::new(None);

/// Keep the looks of the waits that begin from now on.
pub fn begin_menu_looks() {
    *MENU_LOOKS.lock().unwrap() = Some(Vec::new());
}

/// The looks since [`begin_menu_looks`], and keep no more.
pub fn take_menu_looks() -> Vec<MenuLook> {
    MENU_LOOKS.lock().unwrap().take().unwrap_or_default()
}

pub(crate) fn note_menu_look(look: impl FnOnce() -> MenuLook) {
    if let Some(looks) = MENU_LOOKS.lock().unwrap().as_mut() {
        looks.push(look());
    }
}

#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct PictureBracketProbe {
    pub before_capture: Option<cerebellum_computer::app_state::image::ImageDecision>,
    pub after_capture: Option<cerebellum_computer::app_state::image::ImageDecision>,
    pub bracket: Option<cerebellum_computer::dispatch::BracketReport>,
    pub cutoff: Option<std::time::Instant>,
    pub deadline: Option<std::time::Instant>,
    pub overlap_initial: Option<cerebellum_macos::WindowOverlapSample>,
    pub overlap_samples: Vec<cerebellum_macos::WindowOverlapSample>,
    pub overlap_wait: Option<Duration>,
}

#[cfg(target_os = "macos")]
type OverlapSampler = Box<
    dyn FnOnce(
            std::time::Instant,
            std::time::Instant,
            cerebellum_computer::capture::AcquisitionFence,
            std::sync::mpsc::Sender<cerebellum_macos::WindowOverlapSample>,
        ) + Send,
>;

#[cfg(target_os = "macos")]
type FrontWitness = Box<
    dyn FnOnce(Option<std::time::Instant>, &cerebellum_computer::capture::AcquisitionFence) + Send,
>;

#[cfg(target_os = "macos")]
enum PictureMeasurement {
    Overlap(OverlapSampler),
    DockOverlay(FrontWitness),
}

#[cfg(target_os = "macos")]
struct ArmedPictureProbe {
    report: PictureBracketProbe,
    measurement: Option<PictureMeasurement>,
}

#[cfg(target_os = "macos")]
static PICTURE_BRACKET: std::sync::Mutex<Option<ArmedPictureProbe>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
pub fn begin_picture_bracket_probe(overlap_sampler: OverlapSampler) {
    arm_picture_measurement(Some(PictureMeasurement::Overlap(overlap_sampler)));
}

/// Collect picture timing evidence without running the overlap sampler or waiting
/// for any additional window observations.
#[cfg(target_os = "macos")]
pub fn begin_passive_picture_bracket_probe() {
    arm_picture_measurement(None);
}

/// Sample the Dock while a covered-window picture holds the target app in
/// front: the read that runs just after the app is confirmed frontmost, before
/// the window-visibility check could delay the sample. This arm never captures
/// TextEdit itself.
#[cfg(target_os = "macos")]
pub fn begin_dock_overlay_bracket_probe(witness: FrontWitness) {
    arm_picture_measurement(Some(PictureMeasurement::DockOverlay(witness)));
}

#[cfg(target_os = "macos")]
fn arm_picture_measurement(measurement: Option<PictureMeasurement>) {
    *PICTURE_BRACKET.lock().unwrap() = Some(ArmedPictureProbe {
        report: PictureBracketProbe::default(),
        measurement,
    });
}

#[cfg(target_os = "macos")]
pub fn take_picture_bracket_probe() -> Option<PictureBracketProbe> {
    PICTURE_BRACKET
        .lock()
        .unwrap()
        .take()
        .map(|probe| probe.report)
}

#[cfg(target_os = "macos")]
pub(crate) fn note_picture_bracket_probe(update: impl FnOnce(&mut PictureBracketProbe)) {
    if let Some(probe) = PICTURE_BRACKET.lock().unwrap().as_mut() {
        update(&mut probe.report);
    }
}

/// Observe the initial native query. Only a refused read may wait for more
/// observations, and it still refuses if the window later becomes uncovered.
#[cfg(target_os = "macos")]
pub(crate) fn observe_picture_overlap<T>(
    check: impl FnOnce() -> Result<T, cerebellum_computer::app_state::image::ImageUnavailable>,
    cutoff: Option<std::time::Instant>,
    fence: &cerebellum_computer::capture::AcquisitionFence,
) -> Result<T, cerebellum_computer::app_state::image::ImageUnavailable> {
    use std::sync::mpsc;
    use std::time::Instant;

    let measurement = PICTURE_BRACKET
        .lock()
        .unwrap()
        .as_mut()
        .and_then(|probe| probe.measurement.take());
    let sampler = match measurement {
        None => return check(),
        Some(PictureMeasurement::Overlap(sampler)) => sampler,
        Some(PictureMeasurement::DockOverlay(witness)) => {
            witness(cutoff, fence);
            return Err(
                cerebellum_computer::app_state::image::ImageUnavailable::CaptureUnavailable,
            );
        }
    };
    let (result, first) = cerebellum_macos::observe_window_overlap_for_probe(check);
    if result.is_ok() {
        return result;
    }
    let from = first
        .as_ref()
        .map_or_else(Instant::now, |sample| sample.started_at);
    let mut samples = Vec::new();
    let wait = cutoff
        .filter(|&cutoff| Instant::now() < cutoff && fence())
        .map(|cutoff| {
            let began = Instant::now();
            let (send, receive) = mpsc::channel();
            let worker_fence = Arc::clone(fence);
            // A slow native query must not block this thread, which still has to
            // put the person's app back in front.
            if std::thread::Builder::new()
                .name("ck-desk-picture-overlap-sampler".into())
                .spawn(cerebellum_core::thread_entry::protect(move || {
                    sampler(from, cutoff, worker_fence, send)
                }))
                .is_ok()
            {
                while fence() {
                    let remaining = cutoff.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    match receive.recv_timeout(remaining.min(Duration::from_millis(5))) {
                        Ok(sample) if sample.returned_at < cutoff => samples.push(sample),
                        Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            }
            began.elapsed()
        });
    note_picture_bracket_probe(|probe| {
        probe.overlap_initial = first;
        probe.overlap_samples = samples;
        probe.overlap_wait = wait;
    });
    result
}
