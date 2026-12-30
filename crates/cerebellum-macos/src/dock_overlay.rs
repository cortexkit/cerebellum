//! Alpha-only samples of the windows that macOS itself keeps over a whole
//! display: the Dock's, and Notification Center's while a banner stands. Both
//! are clear almost everywhere, but the window list only gives their frames.

use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGColor, CGDataProvider, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{SCContentFilter, SCScreenshotManager, SCStreamConfiguration};

use super::fronted_visibility::{DockPrepareFailure, FrontedVisibilityPrepareError as Kind};
use super::{find_window, Delivery};
use crate::window_visibility::{Rect, Window};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

/// The two system programs whose window over a target may be sampled. Any
/// other program's window over it is a cover, and its pixels are never read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemOverlay {
    Dock,
    NotificationCenter,
}

impl SystemOverlay {
    pub(super) const ALL: [Self; 2] = [Self::Dock, Self::NotificationCenter];

    pub(super) fn bundle(self) -> &'static str {
        match self {
            Self::Dock => "com.apple.dock",
            Self::NotificationCenter => "com.apple.notificationcenterui",
        }
    }

    /// The Dock has other windows too, on other layers. Notification Center's
    /// layer differs between macOS versions (21 on macOS 26, 23 on 15 and 27).
    fn lies_at(self, layer: i64) -> bool {
        match self {
            Self::Dock => layer == 20,
            Self::NotificationCenter => layer > 0,
        }
    }

    /// The only running process with this program's bundle identifier. An app
    /// can claim the same identifier, and then neither process is trusted.
    fn process(
        self,
        running: &[crate::RunningApplication],
    ) -> Result<Option<u32>, DockPrepareFailure> {
        let mut claims = running
            .iter()
            .filter(|app| app.bundle_identifier == self.bundle())
            .map(|app| app.pid);
        let pid = claims.next();
        if claims.next().is_some() {
            return Err(DockPrepareFailure::new(
                Kind::DockMultipleProcesses,
                format!("multiple processes claim {}", self.bundle()),
            ));
        }
        Ok(pid)
    }

    /// This program's window over the whole target: its number, layer and
    /// frame. `None` without exactly one such window. The alpha listed for a
    /// window says nothing about its pixels, so it only rules out a hidden one.
    pub(super) fn window_over(
        self,
        pid: u32,
        target: Rect,
        windows: &[Window],
        displays: &[Rect],
    ) -> Option<(u32, i64, Rect)> {
        let mut displays = displays.iter().filter(|display| display.contains(target));
        let display = *displays.next()?;
        if displays.next().is_some() {
            return None;
        }
        let mut overlays = windows.iter().filter_map(|window| {
            let layer = window.layer.filter(|&layer| self.lies_at(layer))?;
            (window.pid == Some(pid)
                && window
                    .alpha
                    .is_some_and(|alpha| alpha.is_finite() && alpha != 0.0)
                && window.bounds == Some(display))
            .then_some((window.id?, layer, display))
        });
        let overlay = overlays.next();
        overlay.filter(|_| overlays.next().is_none())
    }
}

/// One system window, as identified before it was sampled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OverlayWindow {
    pub(super) owner: SystemOverlay,
    pub(super) pid: u32,
    pub(super) generation: u64,
    pub(super) id: u32,
    pub(super) layer: i64,
    pub(super) bounds: Rect,
}

impl OverlayWindow {
    /// Whether the window list still holds this window as it was sampled.
    pub(super) fn is(self, window: &Window) -> bool {
        window.pid == Some(self.pid)
            && window.id == Some(self.id)
            && window.layer == Some(self.layer)
            && window.bounds == Some(self.bounds)
    }
}

pub type WitnessFence = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Debug)]
pub struct AlphaSample {
    #[cfg(feature = "desk-probe")]
    pub requested_at: Instant,
    #[cfg(feature = "desk-probe")]
    pub frame_arrived_at: Instant,
    pub returned_at: Instant,
    pub total: usize,
    pub nonzero: usize,
    #[cfg(feature = "desk-probe")]
    pub near_opaque: usize,
    #[cfg(feature = "desk-probe")]
    pub near_transparent: usize,
}

#[cfg(feature = "desk-probe")]
impl AlphaSample {
    /// Fraction of target pixels with nonzero alpha, counted as covered.
    pub fn covered_fraction(&self) -> Option<f64> {
        self.fraction(self.nonzero)
    }

    /// Fraction of pixels with alpha of at least 250.
    pub fn near_opaque_fraction(&self) -> Option<f64> {
        self.fraction(self.near_opaque)
    }

    fn fraction(&self, count: usize) -> Option<f64> {
        match self.total {
            0 => None,
            total => Some(count as f64 / total as f64),
        }
    }
}

#[derive(Clone)]
pub struct OverlayWitness {
    send: mpsc::Sender<SampleRequest>,
    pub(super) window: OverlayWindow,
}

type SampleReply = mpsc::Receiver<Result<AlphaSample, String>>;

struct SampleRequest {
    until: Instant,
    fence: WitnessFence,
    reply: mpsc::Sender<Result<AlphaSample, String>>,
}

impl OverlayWitness {
    /// The witness for the Dock's window alone.
    #[cfg(feature = "desk-probe")]
    pub fn prepare_dock(scratch_rect: [f64; 4]) -> Result<Self, String> {
        Self::prepare_over(&[SystemOverlay::Dock], scratch_rect, false, None)?
            .pop()
            .ok_or_else(|| "no matching Dock overlay".into())
    }

    /// The witness for one listed Notification Center window, wherever it lies
    /// and whatever its size, so that a probe can measure it. `rect` is the
    /// part of the window to sample.
    #[cfg(feature = "desk-probe")]
    pub fn prepare_notification_window(
        (pid, id, layer): (u32, u32, i64),
        frame: [f64; 4],
        rect: [f64; 4],
    ) -> Result<Self, String> {
        let window = OverlayWindow {
            owner: SystemOverlay::NotificationCenter,
            pid,
            generation: crate::process_start_time_micros(pid).ok_or("process ended")?,
            id,
            layer,
            bounds: Rect::from_frame(frame),
        };
        let (witness, setup) = Self::start(window, rect, false)?;
        setup
            .recv_timeout(LOOKUP_TIMEOUT)
            .map_err(|_| "overlay witness setup did not finish")??;
        Ok(witness)
    }

    /// The process, number and frame of the prepared window.
    #[cfg(feature = "desk-probe")]
    pub fn identity(&self) -> (u32, u32, [f64; 4]) {
        (self.window.pid, self.window.id, self.window.bounds.frame())
    }

    /// A witness for each window of these programs that lies over the target.
    pub(super) fn prepare_over(
        owners: &[SystemOverlay],
        target_rect: [f64; 4],
        cover_edges: bool,
        until: Option<Instant>,
    ) -> Result<Vec<Self>, DockPrepareFailure> {
        let running = crate::workspace_running_applications()
            .map_err(|error| DockPrepareFailure::new(Kind::DockWorkspaceLookup, error))?;
        let mut processes = Vec::new();
        for &owner in owners {
            if let Some(pid) = owner.process(&running)? {
                let generation = crate::process_start_time_micros(pid).ok_or_else(|| {
                    DockPrepareFailure::new(
                        Kind::DockProcessGeneration,
                        format!("cannot identify the process of {}", owner.bundle()),
                    )
                })?;
                processes.push((owner, pid, generation));
            }
        }
        if processes.is_empty() {
            return Ok(Vec::new());
        }
        let (windows, displays) = crate::window_image::overlay_scene()?;
        // Every window's setup starts before the first is waited for.
        let mut starting = Vec::new();
        for (owner, pid, generation) in processes {
            let target = Rect::from_frame(target_rect);
            if let Some((id, layer, bounds)) = owner.window_over(pid, target, &windows, &displays) {
                let window = OverlayWindow {
                    owner,
                    pid,
                    generation,
                    id,
                    layer,
                    bounds,
                };
                starting.push(Self::start(window, target_rect, cover_edges)?);
            }
        }
        let setup_end = Instant::now() + LOOKUP_TIMEOUT + Duration::from_secs(1);
        let setup_end = until.map_or(setup_end, |until| setup_end.min(until));
        starting
            .into_iter()
            .map(|(witness, setup)| {
                setup
                    .recv_timeout(setup_end.saturating_duration_since(Instant::now()))
                    .map_err(|_| {
                        DockPrepareFailure::new(
                            Kind::DockWorkerWait,
                            "overlay witness setup did not finish",
                        )
                    })??;
                Ok(witness)
            })
            .collect()
    }

    /// Start the worker of one window. It answers on the channel once the
    /// window can be sampled.
    #[allow(clippy::type_complexity)]
    fn start(
        window: OverlayWindow,
        target_rect: [f64; 4],
        cover_edges: bool,
    ) -> Result<(Self, mpsc::Receiver<Result<(), DockPrepareFailure>>), DockPrepareFailure> {
        let raster = Raster::new(window.bounds.frame(), target_rect, cover_edges)
            .map_err(|error| DockPrepareFailure::new(Kind::DockRaster, error))?;
        let (send, requests) = mpsc::channel::<SampleRequest>();
        let (ready, setup) = mpsc::channel();
        // Keep the Objective-C capture objects on one worker, prepared here, so
        // that both samples of a picture use the same window filter and neither
        // has to list windows or build a filter first.
        std::thread::Builder::new()
            .name("ck-overlay-witness".into())
            .spawn(move || {
                let prepared = match objc2::rc::autoreleasepool(|_| Prepared::new(window, raster)) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                for request in requests {
                    let result = objc2::rc::autoreleasepool(|_| {
                        if crate::process_start_time_micros(window.pid) != Some(window.generation) {
                            return Err("the overlay's process was replaced".into());
                        }
                        prepared.capture(request.until, request.fence)
                    });
                    let _ = request.reply.send(result);
                }
            })
            .map_err(|error| {
                DockPrepareFailure::new(
                    Kind::DockWorkerStart,
                    format!("cannot start an overlay witness worker: {error}"),
                )
            })?;
        Ok((Self { send, window }, setup))
    }

    /// Stop rather than sample a moved or replaced overlay on another display.
    #[cfg(feature = "desk-probe")]
    pub fn compare_window(&self, scratch_rect: [f64; 4]) -> Result<(), String> {
        let (windows, displays) = crate::window_image::overlay_scene()?;
        let OverlayWindow {
            owner,
            pid,
            id,
            layer,
            bounds,
            ..
        } = self.window;
        if self.current().is_none()
            || owner.window_over(pid, Rect::from_frame(scratch_rect), &windows, &displays)
                != Some((id, layer, bounds))
        {
            return Err("Dock overlay identity or geometry changed".into());
        }
        Ok(())
    }

    /// The prepared window, while its process is still running.
    pub(super) fn current(&self) -> Option<OverlayWindow> {
        (crate::process_start_time_micros(self.window.pid) == Some(self.window.generation))
            .then_some(self.window)
    }

    /// There is no alternate capture path, including when the cutoff wins.
    pub fn sample(&self, until: Instant, fence: WitnessFence) -> Result<AlphaSample, String> {
        Self::wait_for_sample(self.request_sample(until, fence)?, until)
    }

    /// Ask for a sample without waiting, so that two windows are sampled at
    /// the same time.
    pub(super) fn request_sample(
        &self,
        until: Instant,
        fence: WitnessFence,
    ) -> Result<SampleReply, String> {
        let (reply, receive) = mpsc::channel();
        self.send
            .send(SampleRequest {
                until,
                fence,
                reply,
            })
            .map_err(|_| "overlay witness worker stopped")?;
        Ok(receive)
    }

    pub(super) fn wait_for_sample(
        reply: SampleReply,
        until: Instant,
    ) -> Result<AlphaSample, String> {
        reply
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .map_err(|_| "overlay alpha sample did not arrive before the cutoff")?
    }
}

#[derive(Clone, Copy)]
struct Raster {
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl Raster {
    fn new(
        [x, y, w, h]: [f64; 4],
        [sx, sy, sw, sh]: [f64; 4],
        cover_edges: bool,
    ) -> Result<Self, String> {
        // CoreGraphics and ScreenCaptureKit frames are top-down screen points.
        // The probe measures interior pixels. Certification must also include
        // pixels intersecting a fractional window edge.
        let start = if cover_edges { f64::floor } else { f64::ceil };
        let end = if cover_edges { f64::ceil } else { f64::floor };
        let raster = Self {
            width: w as usize,
            height: h as usize,
            left: start(sx - x) as usize,
            top: start(sy - y) as usize,
            right: end(sx + sw - x) as usize,
            bottom: end(sy + sh - y) as usize,
        };
        if w.fract() != 0.0
            || h.fract() != 0.0
            || raster.left >= raster.right
            || raster.top >= raster.bottom
            || raster.right > raster.width
            || raster.bottom > raster.height
        {
            return Err("scratch rect cannot be mapped to overlay pixels".into());
        }
        Ok(raster)
    }
}

struct Prepared {
    filter: Retained<SCContentFilter>,
    configuration: Retained<SCStreamConfiguration>,
    // The configuration's background colour is an `assign` property: it does
    // not retain the colour, so the colour must outlive every capture.
    background: CFRetained<CGColor>,
    raster: Raster,
}

impl Prepared {
    fn new(overlay: OverlayWindow, raster: Raster) -> Result<Self, DockPrepareFailure> {
        crate::establish_window_server_connection();
        let window = find_window(overlay.id, LOOKUP_TIMEOUT).map_err(|error| {
            DockPrepareFailure::new(
                Kind::DockCaptureLookup,
                format!(
                    "ScreenCaptureKit did not supply overlay window {}: {error}",
                    overlay.id
                ),
            )
        })?;
        // SAFETY: the retained window and owner live through these property reads.
        unsafe {
            let owner = window.owningApplication().ok_or_else(|| {
                DockPrepareFailure::new(
                    Kind::DockCaptureOwner,
                    "ScreenCaptureKit overlay window has no owner",
                )
            })?;
            let frame = window.frame();
            if u32::try_from(owner.processID()).ok() != Some(overlay.pid)
                || owner.bundleIdentifier().to_string() != overlay.owner.bundle()
                || i64::try_from(window.windowLayer()).ok() != Some(overlay.layer)
                || [
                    frame.origin.x,
                    frame.origin.y,
                    frame.size.width,
                    frame.size.height,
                ] != overlay.bounds.frame()
            {
                return Err(DockPrepareFailure::new(
                    Kind::DockCaptureIdentityOrFrame,
                    "ScreenCaptureKit overlay window identity or frame disagrees with CoreGraphics",
                ));
            }
            let filter = SCContentFilter::initWithDesktopIndependentWindow(
                SCContentFilter::alloc(),
                &window,
            );
            let configuration = SCStreamConfiguration::new();
            let clear = CGColor::new_generic_rgb(0.0, 0.0, 0.0, 0.0);
            configuration.setWidth(raster.width);
            configuration.setHeight(raster.height);
            configuration.setShowsCursor(false);
            configuration.setIgnoreShadowsSingleWindow(true);
            configuration.setShouldBeOpaque(false);
            configuration.setBackgroundColor(&clear);
            Ok(Self {
                filter,
                configuration,
                background: clear,
                raster,
            })
        }
    }

    fn capture(&self, until: Instant, fence: WitnessFence) -> Result<AlphaSample, String> {
        let result = Delivery::new();
        let sink = result.clone();
        let raster = self.raster;
        let callback_fence = fence.clone();
        // Even if our wait expires, the completion can still be pending.
        let background = self.background.clone();
        let handler = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            let _keep_background_alive = &background;
            let arrived = Instant::now();
            if arrived >= until || !callback_fence() {
                return;
            }
            // SAFETY: ScreenCaptureKit owns the arguments until this callback
            // returns. No pixel buffer or image leaves the callback.
            let outcome = unsafe {
                if error.as_ref().is_some() {
                    Err("ScreenCaptureKit refused the overlay window capture".into())
                } else if let Some(image) = image.as_ref() {
                    read_alpha(image, raster).map(|counts| (arrived, counts))
                } else {
                    Err("ScreenCaptureKit returned no overlay window image".into())
                }
            };
            sink.deliver(outcome);
        });
        if Instant::now() >= until || !fence() {
            return Err("overlay witness cutoff passed before capture was requested".into());
        }
        #[cfg(feature = "desk-probe")]
        let requested_at = Instant::now();
        // SAFETY: the worker owns the single-window filter and configuration;
        // the framework retains the completion block if it calls it later.
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &self.filter,
                &self.configuration,
                Some(&handler),
            );
        }
        let (_frame_arrived_at, counts) = result
            .wait(until.saturating_duration_since(Instant::now()))
            .ok_or("ScreenCaptureKit overlay window image timed out")??;
        let returned_at = Instant::now();
        if returned_at >= until || !fence() {
            return Err("overlay alpha sample returned after the cutoff".into());
        }
        Ok(AlphaSample {
            #[cfg(feature = "desk-probe")]
            requested_at,
            #[cfg(feature = "desk-probe")]
            frame_arrived_at: _frame_arrived_at,
            returned_at,
            total: counts.total,
            nonzero: counts.nonzero,
            #[cfg(feature = "desk-probe")]
            near_opaque: counts.near_opaque,
            #[cfg(feature = "desk-probe")]
            near_transparent: counts.near_transparent,
        })
    }
}

fn read_alpha(image: &CGImage, raster: Raster) -> Result<AlphaCounts, String> {
    if (CGImage::width(Some(image)), CGImage::height(Some(image))) != (raster.width, raster.height)
    {
        return Err("ScreenCaptureKit returned unexpected overlay image dimensions".into());
    }
    if CGImage::bits_per_component(Some(image)) != 8 || CGImage::bits_per_pixel(Some(image)) != 32 {
        return Err("overlay image is not a four-channel 8-bit raster".into());
    }
    let alpha_first = match CGImage::alpha_info(Some(image)) {
        CGImageAlphaInfo::First | CGImageAlphaInfo::PremultipliedFirst => true,
        CGImageAlphaInfo::Last | CGImageAlphaInfo::PremultipliedLast => false,
        _ => return Err("overlay image has no usable alpha channel".into()),
    };
    let reversed = match CGImage::byte_order_info(Some(image)) {
        CGImageByteOrderInfo::Order32Little => true,
        CGImageByteOrderInfo::Order32Big | CGImageByteOrderInfo::OrderDefault => false,
        _ => return Err("overlay image has unsupported byte order".into()),
    };
    let channel = if alpha_first != reversed { 0 } else { 3 };
    let provider =
        CGImage::data_provider(Some(image)).ok_or("overlay image has no pixel provider")?;
    let data =
        CGDataProvider::data(Some(&provider)).ok_or("overlay pixel provider is unreadable")?;
    let byte_ptr = data.byte_ptr();
    let len = usize::try_from(data.length()).map_err(|_| "invalid overlay pixel buffer length")?;
    if byte_ptr.is_null() {
        return Err("overlay image pixels are unreadable".into());
    }
    // SAFETY: the retained CFData owns this pointer and length during the scan.
    let bytes = unsafe { std::slice::from_raw_parts(byte_ptr, len) };
    count_alpha(bytes, CGImage::bytes_per_row(Some(image)), raster, channel)
}

#[derive(Debug, PartialEq, Eq)]
struct AlphaCounts {
    total: usize,
    nonzero: usize,
    #[cfg(feature = "desk-probe")]
    near_opaque: usize,
    #[cfg(feature = "desk-probe")]
    near_transparent: usize,
}

fn count_alpha(
    bytes: &[u8],
    stride: usize,
    raster: Raster,
    channel: usize,
) -> Result<AlphaCounts, String> {
    if stride < raster.width.saturating_mul(4) || bytes.len() < stride.saturating_mul(raster.height)
    {
        return Err("overlay pixel buffer is shorter than its raster".into());
    }
    let mut counts = AlphaCounts {
        total: (raster.right - raster.left) * (raster.bottom - raster.top),
        nonzero: 0,
        #[cfg(feature = "desk-probe")]
        near_opaque: 0,
        #[cfg(feature = "desk-probe")]
        near_transparent: 0,
    };
    for y in raster.top..raster.bottom {
        for alpha in bytes[y * stride + 4 * raster.left + channel..y * stride + 4 * raster.right]
            .iter()
            .step_by(4)
            .copied()
        {
            counts.nonzero += usize::from(alpha != 0);
            #[cfg(feature = "desk-probe")]
            {
                counts.near_opaque += usize::from(alpha >= 250);
                counts.near_transparent += usize::from(alpha <= 5);
            }
        }
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(pid: u32, bundle: &str) -> crate::RunningApplication {
        crate::RunningApplication {
            pid,
            bundle_identifier: bundle.into(),
            name: "App".into(),
            regular: Some(false),
        }
    }

    #[test]
    fn a_system_program_is_known_only_while_one_process_has_its_bundle_name() {
        for owner in SystemOverlay::ALL {
            let other = app(1, "com.example.app");
            assert_eq!(owner.process(&[]).unwrap(), None);
            assert_eq!(owner.process(&[app(1, "com.example.app")]).unwrap(), None);
            let mut running = vec![other, app(7, owner.bundle())];
            assert_eq!(owner.process(&running).unwrap(), Some(7));
            running.push(app(8, owner.bundle()));
            assert!(owner.process(&running).is_err(), "{owner:?}");
        }
    }

    const DISPLAY: [f64; 4] = [0.0, 0.0, 1920.0, 1080.0];
    const TARGET: [f64; 4] = [80.0, 100.0, 640.0, 480.0];

    fn listed(pid: u32, layer: i64, frame: [f64; 4]) -> Window {
        Window {
            cursor_picture: false,
            id: Some(41),
            pid: Some(pid),
            bounds: Some(Rect::from_frame(frame)),
            alpha: Some(1.0),
            layer: Some(layer),
        }
    }

    fn found(owner: SystemOverlay, windows: &[Window]) -> bool {
        let displays = [Rect::from_frame(DISPLAY)];
        owner
            .window_over(7, Rect::from_frame(TARGET), windows, &displays)
            .is_some()
    }

    #[test]
    fn only_a_system_program_s_own_window_over_the_whole_target_is_sampled() {
        for (owner, layer) in [
            (SystemOverlay::Dock, 20),
            (SystemOverlay::NotificationCenter, 21),
            (SystemOverlay::NotificationCenter, 23),
        ] {
            let window = || listed(7, layer, DISPLAY);
            assert!(found(owner, &[window()]));
            assert!(!found(owner, &[listed(8, layer, DISPLAY)]), "other program");
            assert!(!found(owner, &[listed(7, 0, DISPLAY)]), "normal layer");
            let corner = [1500.0, 20.0, 400.0, 100.0];
            assert!(!found(owner, &[listed(7, layer, corner)]), "beside it");
            let hidden = Window {
                alpha: Some(0.0),
                ..window()
            };
            assert!(!found(owner, &[hidden]), "hidden");
            assert!(!found(owner, &[window(), window()]), "two candidates");
        }
        assert!(!found(SystemOverlay::Dock, &[listed(7, 23, DISPLAY)]));
    }

    #[cfg(feature = "desk-probe")]
    #[test]
    fn no_pixels_is_not_the_same_as_no_coverage() {
        let now = Instant::now();
        let mut sample = AlphaSample {
            requested_at: now,
            frame_arrived_at: now,
            returned_at: now,
            total: 0,
            nonzero: 0,
            near_opaque: 0,
            near_transparent: 0,
        };
        assert_eq!(sample.covered_fraction(), None);
        sample.total = 4;
        assert_eq!(sample.covered_fraction(), Some(0.0));
        sample.nonzero = 2;
        sample.near_opaque = 1;
        assert_eq!(sample.covered_fraction(), Some(0.5));
        assert_eq!(sample.near_opaque_fraction(), Some(0.25));
    }

    #[test]
    fn alpha_counts_only_scratch_pixels_at_the_inclusive_thresholds() {
        let raster = Raster::new([-5.0, 10.0, 4.0, 3.0], [-4.0, 11.0, 3.0, 1.0], false).unwrap();
        let stride = 20;
        // A non-alpha channel is opaque everywhere; it must not affect counts.
        let mut bytes = [255; 60];
        [5, 249, 250]
            .into_iter()
            .enumerate()
            .for_each(|(i, alpha)| {
                bytes[stride + 4 * (i + 1) + 3] = alpha;
            });
        let counts = count_alpha(&bytes, stride, raster, 3).unwrap();
        assert_eq!((counts.total, counts.nonzero), (3, 3));
        #[cfg(feature = "desk-probe")]
        assert_eq!((counts.near_opaque, counts.near_transparent), (1, 1));
        assert!(count_alpha(&bytes[..59], stride, raster, 3).is_err());
    }
}
