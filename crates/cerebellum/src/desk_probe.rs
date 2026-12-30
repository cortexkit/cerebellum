//! Isolated route arbitration for manually approved desk probes. This wrapper
//! supplies the terminal that owns any release or restore, as the frame loop does.

#[cfg(all(windows, not(debug_assertions)))]
compile_error!("desk-probe is forbidden in Windows release builds");

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType, PROTOCOL_VERSION};
use tokio::sync::mpsc;

use crate::{CancelHandle, HealthState, JournalPersistence, Planes, TerminalArbiter};

#[cfg(target_os = "linux")]
mod linux_abilities;
#[cfg(target_os = "macos")]
pub use crate::photoshop_export::desk as photoshop_desk;
#[cfg(target_os = "linux")]
pub use linux_abilities::linux_ability_scope_refusal;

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

pub struct DeskProbeCalls {
    planes: Planes,
    correlation: AtomicU64,
}

impl Default for DeskProbeCalls {
    fn default() -> Self {
        Self {
            planes: Planes::with_browser_config_journaling(
                Arc::new(HealthState::new()),
                None,
                JournalPersistence::Isolated,
            ),
            correlation: AtomicU64::new(1),
        }
    }
}

impl DeskProbeCalls {
    /// Use the production Windows assembly with isolated journal storage.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows() -> Result<Self, String> {
        use cerebellum_computer::platform::{validate_vocabulary_digests, WindowsElevation};
        let context = crate::default_computer_context();
        let inputs = &context.inputs;
        if context.startup.windows_elevation != WindowsElevation::Medium
            || validate_vocabulary_digests(&inputs.vocabulary_digests).is_err()
            || inputs.release_signing_topology_revision.is_none()
            || inputs.windows_app_identity_review_revision.as_deref()
                != Some("desk-check-only/app-identity")
            || inputs.windows_app_launch_review_revision.as_deref() != Some("desk-check-only/l")
            || inputs.windows_app_state_review_revision.as_deref() != Some("desk-check-only/s")
            || inputs.windows_capture_review_revision.as_deref() != Some("desk-check-only/c")
            || inputs.windows_element_addressed_review_revision.as_deref()
                != Some("desk-check-only/e")
            || inputs.windows_fronting_review_revision.as_deref() != Some("desk-check-only/f")
            || inputs.windows_input_bracket_review_revision.as_deref() != Some("desk-check-only/i")
            || inputs.windows_takeover_review_revision.as_deref() != Some("desk-check-only/t")
        {
            return Err(
                "Windows desk route requires the check-only build bindings and medium integrity"
                    .into(),
            );
        }
        let calls = Self::default();
        calls
            .planes
            .computer
            .as_ref()
            .map_err(|error| format!("Windows computer plane unavailable: {error:?}"))?;
        Ok(calls)
    }

    #[cfg(windows)]
    pub fn windows_image_window(&self, image_id: &str) -> Option<u32> {
        self.planes
            .management
            .apps
            .app_state_sessions()
            .image_window("windows-desk-check", image_id)
    }

    #[cfg(all(windows, debug_assertions))]
    pub fn windows_element_window(&self, element_id: &str) -> Option<u32> {
        use cerebellum_computer::app_state::session::ElementResolution;
        let ElementResolution::Live { handle, .. } = self
            .planes
            .management
            .apps
            .app_state_sessions()
            .resolve("windows-desk-check", element_id)
        else {
            return None;
        };
        self.planes
            .computer
            .as_ref()
            .ok()?
            .windows_desk_element_window(&handle)
    }

    /// Why this build doesn't serve `name`, or None when it does. The reply to
    /// such a call only says that the action isn't served.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_withheld_reason(&self, name: &str) -> Option<&'static str> {
        crate::windows_desktop::blocked(&crate::default_computer_context(), name)
    }

    /// Press F20 through the module's own input path and leave it down.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_leave_key_down(&self) -> bool {
        self.planes
            .computer
            .as_ref()
            .is_ok_and(|plane| plane.windows_desk_leave_key_down())
    }

    /// Book the key left down as unconfirmed, which hands it to the module's
    /// clean-up.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_book_key_left_down(&self, grant: &cerebellum_computer::platform::ProcessGrant) {
        if let Ok(plane) = &self.planes.computer {
            plane.windows_desk_book_key(grant);
        }
    }

    /// Whether the clean-up still has a key to release.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_key_is_booked(&self) -> bool {
        self.planes
            .computer
            .as_ref()
            .is_ok_and(|plane| plane.windows_desk_key_is_booked())
    }

    /// Exercise the native view-only bracket with the route's real restore
    /// hooks. This does not advertise any otherwise withheld action.
    #[cfg(all(windows, debug_assertions))]
    pub async fn windows_native_front(
        &self,
        grant: cerebellum_computer::platform::ProcessGrant,
        bound_ms: u64,
        lose_coverage: bool,
        late_restore: Option<mpsc::Sender<Value>>,
        mut observe: impl FnMut() + Send + 'static,
    ) -> Value {
        use crate::computer_capability::fronting::{CellHooks, FrontingLock, ObligationParts};
        use crate::computer_capability::restore::{FrontingMode, FrontingPurpose};
        use cerebellum_computer::platform::{PlatformDriver, WindowsPlatformDriver};

        self.serve("computer.read_state", move |cancel| async move {
            let terminal = TerminalArbiter::current().expect("desk route has a terminal");
            if let Some(late_restore) = late_restore {
                terminal.observe_late_watch(Box::new(move |result| {
                    let Some(result) = result else { return };
                    let _ = late_restore.try_send(json!({
                        "restore": format!("{:?}", result.restore),
                        "activation_latency_ms": result.first_landing_ms,
                        "person_input_during_fronting": result.person_input,
                        "coverage_lost": result.coverage_lost,
                    }));
                }));
            }
            let lock = match FrontingLock::process_wide().take(&cancel).await {
                Ok(lock) => lock,
                Err(stop) => return json!({"native_bracket_error": format!("{stop:?}")}),
            };
            tokio::task::spawn_blocking(cerebellum_windows::desk_trace::carry(move || {
                let hooks = CellHooks::new(ObligationParts {
                    terminal,
                    lock: Some(Box::new(lock)),
                    target_name: "desk fixture".into(),
                    mode: FrontingMode::Background,
                    purpose: FrontingPurpose::NeedsFront,
                    restore_fallback: true,
                    front_effects: None,
                });
                let mut driver = WindowsPlatformDriver::default();
                if !driver.accept_fronted_dispatch_hooks(Box::new(hooks.clone())) {
                    return json!({"native_bracket_error":"driver refused restore hooks"});
                }
                if lose_coverage {
                    cerebellum_computer::platform::windows::fronting::desk_lose_coverage_on_next_read();
                }
                match driver.read_fronted(&grant, bound_ms, &|| cancel.is_cancelled(), &mut observe) {
                    Ok(report) => {
                        let decision = hooks.end().decided;
                        json!({"native_bracket": format!("{report:?}"), "restore": format!("{:?}", report.restore), "input_coverage_unavailable":decision.map(|end| end.input_coverage_unavailable), "person_input_during_fronting":decision.map(|end| end.person_input_during_fronting), "stop": format!("{:?}", report.stop), "interval_ms": report.longest_fronted_interval_ms})
                    }
                    Err(error) => json!({"native_bracket_error": format!("{error:?}")}),
                }
            })).await.unwrap_or_else(|error| json!({"native_bracket_error":error.to_string()}))
        }).await
    }

    /// Use the same isolated consent desk as the probe's question carrier, so
    /// terminal settlement reaches the desk that recorded the answer.
    pub fn with_consent_desk(
        mut self,
        desk: Arc<crate::cingulate_client::desk::ConsentDesk>,
    ) -> Self {
        self.planes.consent = desk;
        self
    }

    /// Constrain keyboard dispatch to the window and process the probe created.
    #[cfg(target_os = "linux")]
    pub fn require_linux_target(
        &self,
        xid: u32,
        generation: cerebellum_linux::ProcessGeneration,
    ) -> Result<Arc<std::sync::atomic::AtomicBool>, String> {
        self.planes
            .computer
            .as_ref()
            .map_err(|error| format!("Linux computer plane unavailable: {error:?}"))?
            .require_desk_target(xid, generation)
            .map_err(str::to_owned)
    }

    /// Serve with the isolated plane built from the actual Linux build bindings.
    #[cfg(target_os = "linux")]
    pub async fn serve_linux(
        &self,
        name: &'static str,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
    ) -> Value {
        cerebellum_linux::desk_trace::section(
            name,
            self.serve_native(
                name,
                arguments,
                identity,
                consent,
                "linux-desk-check",
                |_| {},
            ),
        )
        .await
    }

    /// Serve with the isolated plane built from the actual Windows build bindings.
    #[cfg(windows)]
    pub async fn serve_windows(
        &self,
        name: &'static str,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
    ) -> Value {
        self.serve_native(
            name,
            arguments,
            identity,
            consent,
            "windows-desk-check",
            |_| {},
        )
        .await
    }

    /// Cancel through the registered route when a real suspended child is seen.
    #[cfg(all(windows, debug_assertions))]
    pub async fn stop_windows_launch(
        &self,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
    ) -> Value {
        self.serve_native(
            "computer.open_app",
            arguments,
            identity,
            consent,
            "windows-desk-check",
            |cancel| {
                cerebellum_computer::platform::windows::launch::desk_probe::arm(false, move || {
                    cancel.cancel()
                });
            },
        )
        .await
    }

    #[cfg(any(target_os = "linux", windows))]
    async fn serve_native(
        &self,
        name: &'static str,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
        grantee: &'static str,
        prepare: impl FnOnce(CancelHandle) + Send + 'static,
    ) -> Value {
        use crate::computer_capability::{native_capture_backend, servable, ServeContext};

        let Ok(plane) = &self.planes.computer else {
            return json!({"outcome":"withheld", "error":format!("{:?}", self.planes.computer.as_ref().err())});
        };
        if !self.planes.computer_admitted.contains(name) {
            #[cfg(windows)]
            {
                let withheld = crate::CapabilityWithheld::NotAdmitted;
                return json!({"code": withheld.reason_code(), "message": format!("'{name}' is not served here: {}", withheld.remedy())});
            }
            #[cfg(target_os = "linux")]
            return json!({"outcome":"withheld", "error":"capability not admitted"});
        }
        let (plane, management) = (Arc::clone(plane), Arc::clone(&self.planes.management));
        let clock = Arc::clone(&self.planes.lease_clock);
        self.serve(name, move |cancel| async move {
            prepare(cancel.clone());
            plane
                .serve(
                    servable(name).expect("an admitted computer capability"),
                    &arguments,
                    ServeContext {
                        cancel,
                        grantee,
                        identity,
                        management: &management,
                        consent,
                        clock: clock.as_ref(),
                        now_ms: 0,
                    },
                    |_| native_capture_backend(),
                )
                .await
                .unwrap_or_else(|error| json!({"outcome":"withheld", "error":format!("{error:?}")}))
        })
        .await
    }

    /// Run a computer call with production terminal arbitration, deadlines and
    /// release/restore cleanup, without a daemon or the person's journal.
    pub async fn serve<F, Fut>(&self, name: &'static str, call: F) -> Value
    where
        F: FnOnce(CancelHandle) -> Fut,
        Fut: Future<Output = Value> + Send + 'static,
    {
        self.serve_with_cancel(name, call, std::future::pending())
            .await
    }

    /// Send a Cancel frame through the request handler when the witness finishes.
    /// An already finished route wins; otherwise wait for terminal cleanup and reply.
    pub async fn serve_with_cancel<F, Fut>(
        &self,
        name: &'static str,
        call: F,
        witness: impl Future<Output = ()>,
    ) -> Value
    where
        F: FnOnce(CancelHandle) -> Fut,
        Fut: Future<Output = Value> + Send + 'static,
    {
        let action = name
            .strip_prefix("computer.")
            .expect("a computer probe call");
        let correlation = self.correlation.fetch_add(1, Ordering::Relaxed);
        let request = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            crate::control_flags(),
            1,
            1,
            correlation,
            serde_json::to_vec(&json!({
                "name": crate::flat_tools::COMPUTER_USE, "arguments": {"action": action}
            }))
            .unwrap(),
        )
        .unwrap();
        let terminal = Arc::new(TerminalArbiter::new(request.clone()));
        let registration = self.planes.cancellations.register((1, 1, correlation));
        registration.bind_call(&terminal);
        // Boxed so the route and every caller's poll frame hold a pointer
        // rather than the whole computer call: unoptimized builds give every
        // awaited future its own stack slot, and the desk checklists poll
        // this route beneath their own row and trace futures.
        let work = Box::pin(call(registration.handle().clone()));
        let (proxy, outgoing) = mpsc::channel(1);
        let (writer, mut replies) = mpsc::channel(1);
        let control_writer = writer.clone();
        let now = tokio::time::Instant::now();
        let route = crate::terminal_arbiter::run_arbitrated_route(
            async move {
                let reply = work.await;
                let response = Frame::build_with_version(
                    PROTOCOL_VERSION,
                    FrameType::Response,
                    request.header.flags,
                    1,
                    1,
                    correlation,
                    serde_json::to_vec(&reply).unwrap(),
                )
                .unwrap();
                crate::send(&proxy, response).await
            },
            outgoing,
            writer,
            self.planes.clone(),
            registration,
            Arc::new(self.planes.health.enter_request()),
            terminal,
            now + Duration::from_millis(crate::budgets::COMPUTER_ENVELOPE_MS),
            now + Duration::from_millis(crate::budgets::COMPUTER_REPLY_MAX_MS),
        );
        let mut route = Box::pin(route);
        tokio::select! {
            biased;
            () = &mut route => {},
            () = witness => {
                let cancel = Frame::build_with_version(
                    PROTOCOL_VERSION,
                    FrameType::Cancel,
                    crate::control_flags(),
                    1,
                    1,
                    correlation,
                    Vec::new(),
                )
                .expect("a correlated consumer Cancel frame");
                Box::pin(crate::handle_frame(cancel, &control_writer, &self.planes))
                    .await
                    .expect("the isolated consumer Cancel is handled");
                route.await;
            },
        }
        drop(control_writer);
        let reply = replies
            .recv()
            .await
            .expect("the probe route's terminal reply");
        serde_json::from_slice(&reply.body).expect("a JSON terminal reply")
    }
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
                .spawn(crate::thread_entry::protect(move || {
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::computer_capability::restore::{
        FrontingMode, FrontingPurpose, RestoreHost, RestoreObligation,
    };
    use std::sync::Mutex;

    #[tokio::test]
    async fn a_probe_call_installs_the_terminal_needed_by_temporary_fronting() {
        assert!(TerminalArbiter::current().is_none());
        let calls = DeskProbeCalls::default();
        let reply = calls
            .serve("computer.keys", |cancel| async move {
                assert!(!cancel.is_cancelled());
                assert!(TerminalArbiter::current().is_some());
                json!({"outcome": "completed"})
            })
            .await;
        assert_eq!(reply, json!({"outcome": "completed"}));
        assert!(TerminalArbiter::current().is_none());
    }

    struct Screen {
        front: u32,
        events: Vec<&'static str>,
    }

    struct FakeHost(Arc<Mutex<Screen>>);

    impl RestoreHost for FakeHost {
        fn now_ms(&mut self) -> u64 {
            10
        }

        fn pause_ms(&mut self, _: u64) {}

        fn frontmost_pid(&mut self) -> Option<u32> {
            Some(self.0.lock().unwrap().front)
        }

        fn request_front(&mut self, pid: u32) -> bool {
            let mut screen = self.0.lock().unwrap();
            screen.events.push("restore");
            screen.front = pid;
            true
        }

        fn hardware_input_snapshot(
            &mut self,
        ) -> Option<crate::computer::dispatch::HardwareInputSnapshot> {
            Some(crate::computer::dispatch::HardwareInputSnapshot {
                coverage_start_ms: 0,
                last_input_ms: None,
            })
        }
    }

    #[tokio::test]
    async fn probe_terminal_cleanup_releases_and_reports_a_front_that_nobody_decided() {
        let screen = Arc::new(Mutex::new(Screen {
            front: 200,
            events: Vec::new(),
        }));
        let worker_screen = Arc::clone(&screen);
        let reply = DeskProbeCalls::default()
            .serve("computer.keys", |_| async move {
                let terminal = TerminalArbiter::current().unwrap();
                let cell = terminal
                    .register_restore(RestoreObligation {
                        previous_pid: 100,
                        target_pid: 200,
                        target_name: "scratch".into(),
                        mode: FrontingMode::Background,
                        purpose: FrontingPurpose::NeedsFront,
                        lock: Box::new(()),
                        host: Box::new(FakeHost(Arc::clone(&worker_screen))),
                        gate: None,
                    })
                    .unwrap();
                assert!(cell.begin_front_attempt(10));
                cell.front_attempt_returned();
                terminal.set_release(async move {
                    worker_screen.lock().unwrap().events.push("release");
                    crate::HeldState::Released
                });
                json!({"outcome": "completed"})
            })
            .await;
        // Only the thread that fronted may restore. Its call ended without
        // doing so, so the reply says that the target was left in front.
        assert_eq!(reply["fronting"]["restore"], "failed");
        let screen = screen.lock().unwrap();
        assert_eq!(screen.front, 200);
        assert_eq!(screen.events, ["release"]);
    }
}
