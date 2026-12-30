//! Linux release bindings and call-time desktop admission.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;

use cerebellum_ability::label::{app_name_or_identity, clean_app_identifier, clean_app_name};
use cerebellum_computer::app_state::image::ImageUnavailable;
use cerebellum_computer::app_state::source::{AppStateSource, ElementActionError, ElementHandle};
use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::capture::*;
use cerebellum_computer::platform::linux::input::{self, bracket, keyboard, Seat, WindowRecord};
use cerebellum_computer::platform::linux::{self as semantic, picture, pointer, Source};
#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures;
use cerebellum_computer::platform::*;
use cerebellum_linux::atspi;
use cerebellum_linux::desktop_entry::{self, AppNames, DesktopName, LaunchRefusal, TargetMatch};
use cerebellum_linux::identity::{
    IdentityReader, PidNamespace, Refusal as IdentityRefusal, VerifiedApp,
};
use cerebellum_linux::session::{self, AccessibilityBus, DesktopSession, Environment, SessionKind};
use cerebellum_linux::x11;
#[cfg(feature = "desk-probe")]
use cerebellum_linux::{desk_step, desk_trace};
use cerebellum_linux::{place_desktop_scope, DesktopExit, ProcessGeneration};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::time::{timeout_at, Instant};

use super::open_app::OpenRequest;
use super::{
    permissions, ComputerPlane, ComputerPlaneUnavailable, ResultSchemaEnforcement,
    RunningComputerPlane,
};
use super::{MonotonicClock, ServeContext};
use super::{APP_UPDATED, APP_UPDATED_REMEDY};
use crate::computer_capability::apps::AppRefusal;
use crate::computer_capability::apps::Apps;
use crate::runtime::release::ComputerReleaseInputs;
use cerebellum_permissions::cancel_handle::CancelHandle;
use cerebellum_permissions::computer_grants::{
    AppCode, AppIdentity, AppIdentityUnreadable, ConsentContext, GrantAdmission, GrantNeed,
};

#[cfg(not(feature = "desk-probe"))]
macro_rules! desk_step {
    ($function:expr, $request:expr, $result:expr) => {
        $result
    };
}

fn traced_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    #[cfg(feature = "desk-probe")]
    let work = desk_trace::carry(work);
    tokio::task::spawn_blocking(work)
}

pub(crate) const IDENTITY_REVIEW: Option<&str> =
    option_env!("CEREBELLUM_LINUX_APP_IDENTITY_REVIEW_REVISION");
pub(crate) const LAUNCH_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether a Linux computer row's release gates all pass. `bound` reports one
/// named gate. Typing and key chords also need the attendance contract, and each
/// row needs the Linux review its delivery path depends on.
pub fn row_gate_passes(id: &str, bound: impl Fn(&str) -> bool) -> bool {
    let Some(capability) = ComputerCapability::parse(id) else {
        return false;
    };
    bound("release_signing_topology_revision")
        && (!matches!(
            capability,
            ComputerCapability::Type | ComputerCapability::Keys
        ) || (bound("attendance_contract_owner") && bound("attendance_contract_revision")))
        && LinuxReleaseInputs::row_reviewed(
            capability,
            &bound,
            LINUX_X11_DOWN_GESTURE_RECOVERY_MEASURED,
        )
}

pub(crate) fn compiled_reviews() -> LinuxReleaseInputs {
    LinuxReleaseInputs {
        app_identity: IDENTITY_REVIEW.map(str::to_owned),
        semantic: option_env!("CEREBELLUM_LINUX_SEMANTIC_REVIEW_REVISION").map(str::to_owned),
        launch: option_env!("CEREBELLUM_LINUX_LAUNCH_REVIEW_REVISION").map(str::to_owned),
        x11_capture: option_env!("CEREBELLUM_LINUX_X11_CAPTURE_REVIEW_REVISION").map(str::to_owned),
        x11_fronting: option_env!("CEREBELLUM_LINUX_X11_FRONTING_REVIEW_REVISION")
            .map(str::to_owned),
        x11_takeover: option_env!("CEREBELLUM_LINUX_X11_TAKEOVER_REVIEW_REVISION")
            .map(str::to_owned),
    }
}

#[allow(clippy::result_large_err)]
pub fn plane(
    inputs: &ComputerReleaseInputs,
    admitted: Arc<BTreeSet<String>>,
    activity: cerebellum_core::activity::ActivityLog,
) -> Result<Arc<RunningComputerPlane>, ComputerPlaneUnavailable> {
    let reviews = &inputs.linux;
    if !LinuxReleaseInputs::GATES
        .iter()
        .any(|gate| reviews.bound(gate))
    {
        return Err(ComputerPlaneUnavailable::NoLinuxReviews);
    }
    let mut session = LinuxSession::new(reviews.bound(LinuxReleaseInputs::SEMANTIC), admitted);
    session.connect_x11 = true;
    session.capture_reviewed = reviews.bound(LinuxReleaseInputs::CAPTURE);
    if reviews.bound(LinuxReleaseInputs::IDENTITY) {
        session.identity = IdentityReader::new().ok().map(Arc::new);
    }
    let app_use_fronting = [
        LinuxReleaseInputs::IDENTITY,
        LinuxReleaseInputs::SEMANTIC,
        LinuxReleaseInputs::FRONTING,
    ]
    .iter()
    .all(|gate| reviews.bound(gate));
    session.fronting_reviewed = app_use_fronting;
    session.takeover_reviewed = [
        LinuxReleaseInputs::IDENTITY,
        LinuxReleaseInputs::SEMANTIC,
        LinuxReleaseInputs::CAPTURE,
        LinuxReleaseInputs::TAKEOVER,
    ]
    .iter()
    .all(|gate| reviews.bound(gate));
    let session = Arc::new(session);
    let driver_session = Arc::clone(&session);
    let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        ResultSchemaEnforcement::Withhold,
        move || driver_session.driver(),
    )
    .with_activity(activity)
    .with_app_state_source(Arc::new(Source(session.clone())))
    .with_fronting_bracket_admitted(app_use_fronting)
    .with_app_use_fronting_admitted(app_use_fronting)
    .with_takeover_pointer_fronting_admitted(
        app_use_fronting && reviews.bound(LinuxReleaseInputs::TAKEOVER),
    );
    Ok(Arc::new(ComputerPlane {
        linux_session: Some(session),
        ..plane
    }))
}

#[cfg(any(test, desktop_fixtures))]
pub fn driver_for_scripted_app_state() -> LinuxDriver {
    Arc::new(LinuxSession::new(false, Arc::default())).driver()
}

// Bound both contention for the latch and all endpoint discovery. A call can
// hold its conversation's lane during a check, so a stalled local service must
// not strand the calls behind it.
pub const SESSION_READ_LIMIT: Duration = Duration::from_millis(250);
const DAEMON_PROOF_LIMIT: Duration = Duration::from_secs(5);
const RESTART_SESSION_REASON: &str = "session_restart_required";
const RESTART_SESSION_REMEDY: &str =
    "A system update changed the desktop's accessibility service. Sign out and back in, then try again.";

type ReadResult = Result<SessionReading, session::SessionRefusal>;
type SessionReader = dyn Fn() -> Pin<Box<dyn Future<Output = ReadResult> + Send>> + Send + Sync;
#[cfg(any(test, desktop_fixtures))]
type ScopePlacer = dyn Fn(ProcessGeneration) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send>>
    + Send
    + Sync;
#[cfg(any(test, desktop_fixtures))]
type DaemonProofForTest = dyn Fn(u32) -> Result<atspi::DaemonImage, IdentityRefusal> + Send + Sync;

#[cfg(any(test, desktop_fixtures))]
type TestX11ProofFuture =
    Pin<Box<dyn Future<Output = Result<x11::ProvenX11Server, session::SessionRefusal>> + Send>>;

#[cfg(any(test, desktop_fixtures))]
pub struct X11ProofForTest {
    pub cached: Box<dyn Fn() -> Option<x11::ProvenX11Server> + Send + Sync>,
    pub finish: Box<dyn Fn() -> TestX11ProofFuture + Send + Sync>,
}

pub struct DaemonReadings {
    pub procfs_ids: fn(&atspi::Bus) -> Option<Vec<u32>>,
    pub local_namespace: fn(&atspi::Bus) -> Option<PidNamespace>,
    pub daemon_namespace: fn(&atspi::Bus) -> Option<PidNamespace>,
    pub generation_after_proof: fn(&atspi::Bus) -> Option<String>,
}

impl Default for DaemonReadings {
    fn default() -> Self {
        Self {
            procfs_ids: |bus| bus.read_procfs_thread_group_ids().ok(),
            local_namespace: |bus| bus.read_local_pid_namespace().ok(),
            daemon_namespace: |bus| bus.read_daemon_pid_namespace().ok(),
            generation_after_proof: |bus| bus.read_daemon_generation().ok(),
        }
    }
}

#[cfg(any(test, desktop_fixtures))]
type TestReadBracket = dyn Fn(
        &ProcessGrant,
        u64,
        &mut dyn FrontedDispatchHooks,
        &mut dyn FnMut(),
    ) -> cerebellum_computer::dispatch::BracketReport
    + Send
    + Sync;

#[cfg(any(test, desktop_fixtures))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyboardCheckpoint {
    WaitingForSeat,
    BeforeKey,
    /// The grab-safe session recheck read the retained session, before its
    /// final published-serial check.
    SessionRechecked,
}

#[cfg(any(test, desktop_fixtures))]
pub type TestKeyboardCheckpoint = dyn Fn(u32, KeyboardCheckpoint) + Send + Sync;

#[cfg(any(test, desktop_fixtures))]
pub struct PictureFrontTest {
    pub observer: InputObserverLiveness,
    pub bracket: Box<TestReadBracket>,
    pub before_encode: Box<dyn Fn() + Send + Sync>,
}

pub struct SessionReading {
    desktop: DesktopSession,
    logind: Option<session::LogindSession>,
    // A connection generation, not a DISPLAY string: a replacement X server
    // can use the same endpoint. Wayland never uses this component.
    x11_connection: Option<u64>,
    permissions: PermissionLivenessReport,
}

impl SessionReading {
    fn x11_server(
        &self,
        cache: &session::X11ProofCache,
    ) -> Result<Option<x11::ProvenX11Server>, session::SessionRefusal> {
        if let Some(logind) = &self.logind {
            return logind.cached_x11_server(cache);
        }
        #[cfg(any(test, desktop_fixtures))]
        {
            let environment = &self.desktop.environment;
            if let Some(display) = environment.get("DISPLAY") {
                return x11::ProvenX11Server::for_fixture(
                    display,
                    environment.get("XAUTHORITY").map(std::path::Path::new),
                )
                .map(Some);
            }
        }
        Err(session::NoSupportedSession)
    }
}

type DiscoveredSession = (Arc<Epoch>, bool, Environment);
type PublishedEpoch = Option<(Arc<Epoch>, bool)>;

enum Discovery {
    Ready(DiscoveredSession),
    PendingXorgProof { locked: bool },
}

#[derive(PartialEq, Eq)]
struct EpochKey {
    session: String,
    logind: Option<(String, String, String)>,
    kind: SessionKind,
    x11_connection: Option<u64>,
    accessibility: Option<AccessibilityBus>,
}

struct Epoch {
    serial: u64,
    key: EpochKey,
    permissions: PermissionLivenessReport,
    bus: Option<atspi::Bus>,
    x11: Option<Arc<X11Epoch>>,
    logind: Option<session::LogindSession>,
}

static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
const KEYBOARD_SESSION_LOCKED: u64 = u64::MAX;
static NEXT_X11_CONNECTION: AtomicU64 = AtomicU64::new(1);
static X11_CLOCK: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

#[derive(PartialEq, Eq)]
struct X11Endpoint {
    session: String,
    server: x11::ProvenX11Server,
}

struct X11Epoch {
    endpoint: X11Endpoint,
    connection_id: u64,
    desktop: Arc<picture::Desktop>,
    active_pid: AtomicU32,
    seat: Option<Arc<Seat>>,
    post_event: bool,
}

impl X11Epoch {
    fn refresh(
        endpoint: X11Endpoint,
        previous: Option<Arc<Self>>,
        observe: bool,
    ) -> Result<Arc<Self>, x11::Error> {
        let _operation = x11::operation_scope();
        let open_seat = || match desk_step!(
            "X11Epoch::refresh",
            "open X11 input seat (optional)",
            Seat::open_proven(&endpoint.server)
        ) {
            Ok(seat) => Ok(Some(Arc::new(seat))),
            Err(x11::Error::SessionUnproven) => Err(x11::Error::SessionUnproven),
            Err(_) => Ok(None),
        };
        let current = if let Some(previous) = previous.filter(|x| x.endpoint == endpoint) {
            desk_step!(
                "X11Epoch::refresh",
                "check cached X11 connection",
                previous.desktop.connection.check()
            )?;
            if observe && !previous.seat.as_ref().is_some_and(|seat| seat.is_live()) {
                if let Some(seat) = open_seat()? {
                    Arc::new(Self {
                        endpoint,
                        connection_id: NEXT_X11_CONNECTION.fetch_add(1, AtomicOrdering::Relaxed),
                        desktop: previous.desktop.clone(),
                        active_pid: AtomicU32::new(0),
                        seat: Some(seat),
                        post_event: true,
                    })
                } else {
                    previous
                }
            } else {
                previous
            }
        } else {
            let connection = desk_step!(
                "X11Epoch::refresh",
                "open X11 desktop connection",
                x11::Connection::open_proven(&endpoint.server)
            )?;
            let post_event = observe && connection.xtest_available();
            let seat = if post_event { open_seat()? } else { None };
            Arc::new(Self {
                endpoint,
                connection_id: NEXT_X11_CONNECTION.fetch_add(1, AtomicOrdering::Relaxed),
                desktop: Arc::new(picture::Desktop::new(connection)),
                active_pid: AtomicU32::new(0),
                seat,
                post_event,
            })
        };
        current.active_pid.store(
            current.desktop.active_pid().unwrap_or(0),
            AtomicOrdering::Relaxed,
        );
        Ok(current)
    }
}

fn x11_permissions(
    base: &PermissionLivenessReport,
    epoch: &X11Epoch,
    observe: bool,
) -> PermissionLivenessReport {
    let x11::Facilities {
        composite, damage, ..
    } = epoch.desktop.connection.facilities();
    PermissionLivenessReport::from_results(
        [
            PermissionService::Accessibility,
            PermissionService::ScreenRecording,
            PermissionService::PostEvent,
            PermissionService::InputMonitoring,
            PermissionService::RawHidObservation,
        ]
        .into_iter()
        .map(|service| PermissionProbeResult {
            service,
            liveness: match service {
                PermissionService::ScreenRecording => facility_live(composite && damage),
                PermissionService::PostEvent if observe => facility_live(epoch.post_event),
                PermissionService::InputMonitoring | PermissionService::RawHidObservation
                    if observe =>
                {
                    facility_live(epoch.seat.as_ref().is_some_and(|seat| seat.is_live()))
                }
                _ => base.state(service),
            },
            responsible_process: "ck-cerebellum".into(),
            off_main: true,
        }),
    )
}

fn facility_live(present: bool) -> PermissionLiveness {
    if present {
        PermissionLiveness::Live
    } else {
        PermissionLiveness::Unavailable
    }
}

pub struct LinuxSession {
    read: Box<SessionReader>,
    epoch: Mutex<PublishedEpoch>,
    // Held by a call during its first check, so those checks run one at a time.
    // The limit of a session read also counts the wait for the epoch lock. If
    // calls that arrive together all queued for that lock, the later ones and
    // the check a call makes in its turn would run out of time on a healthy but
    // slow desktop. Only the first check may wait for this lock.
    first_check: Mutex<()>,
    // Key presses and window restoration must not wait for the discovery lock.
    keyboard_epoch: AtomicU64,
    daemon_proof: Arc<Mutex<Option<u64>>>,
    x11_proof: session::X11ProofCache,
    #[cfg(any(test, desktop_fixtures))]
    x11_proof_for_test: Option<X11ProofForTest>,
    admitted: Arc<BTreeSet<String>>,
    identity: Option<Arc<IdentityReader>>,
    launch_discovery: desktop_entry::DiscoveryCache,
    connect_x11: bool,
    capture_reviewed: bool,
    fronting_reviewed: bool,
    takeover_reviewed: bool,
    #[cfg(feature = "desk-probe")]
    desk_target: std::sync::OnceLock<DeskTarget>,
    #[cfg(any(test, desktop_fixtures))]
    pub(super) picture_front_for_test: Option<Arc<PictureFrontTest>>,
    #[cfg(any(test, desktop_fixtures))]
    keyboard_checkpoint_for_test: Option<Arc<TestKeyboardCheckpoint>>,
    #[cfg(any(test, desktop_fixtures))]
    pointer_fronting_interval_ms_for_test: Option<u64>,
    #[cfg(any(test, desktop_fixtures))]
    proof_for_test: Option<fn(u32) -> Result<VerifiedApp, IdentityRefusal>>,
    #[cfg(any(test, desktop_fixtures))]
    desktop_names_for_test: Option<fn(&semantic::Application) -> Vec<DesktopName>>,
    #[cfg(any(test, desktop_fixtures))]
    inventory_for_test: Option<fn() -> Vec<semantic::Application>>,
    #[cfg(any(test, desktop_fixtures))]
    daemon_proof_for_test: Option<Arc<DaemonProofForTest>>,
    #[cfg(any(test, desktop_fixtures))]
    daemon_readings: Option<Arc<DaemonReadings>>,
    #[cfg(any(test, desktop_fixtures))]
    trace_atspi_daemon_for_test: bool,
    #[cfg(any(test, desktop_fixtures))]
    pub(super) write_timing_for_test: Option<Arc<std::sync::Mutex<WriteTimingForTest>>>,
    #[cfg(any(test, desktop_fixtures))]
    scope_for_test: Option<Arc<ScopePlacer>>,
    #[cfg(any(test, desktop_fixtures))]
    launch_discovery_for_test: Option<Arc<LaunchDiscoveryForTest>>,
    #[cfg(any(test, desktop_fixtures))]
    launch_spawns_for_test: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

#[cfg(any(test, desktop_fixtures))]
#[derive(Default)]
pub struct WriteTimingForTest {
    pub setter_ack: Option<Duration>,
    pub settle: Option<Duration>,
    pub before_current_focus: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(any(test, desktop_fixtures))]
type LaunchDiscoveryForTest =
    dyn Fn() -> Result<desktop_entry::Snapshot, LaunchRefusal> + Send + Sync;

#[cfg(feature = "desk-probe")]
struct DeskTarget {
    xid: u32,
    generation: cerebellum_linux::ProcessGeneration,
    mismatch: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(feature = "desk-probe")]
impl RunningComputerPlane {
    pub fn require_desk_target(
        &self,
        xid: u32,
        generation: cerebellum_linux::ProcessGeneration,
    ) -> Result<Arc<std::sync::atomic::AtomicBool>, &'static str> {
        let session = self.linux_session.as_ref().ok_or("no Linux session")?;
        let mismatch = Arc::default();
        session
            .desk_target
            .set(DeskTarget {
                xid,
                generation,
                mismatch: Arc::clone(&mismatch),
            })
            .map_err(|_| "desk target already bound")?;
        Ok(mismatch)
    }
}

impl LinuxSession {
    fn has_unlocked_x11(&self) -> bool {
        self.epoch.try_lock().is_ok_and(|latch| {
            latch
                .as_ref()
                .is_some_and(|(epoch, locked)| !locked && epoch.x11.is_some())
        })
    }

    pub(super) fn check_pointer_client(
        &self,
        target: &ProcessGrant,
        image: Option<(u32, [f64; 4])>,
    ) -> Result<(), &'static str> {
        let _operation = x11::operation_scope();
        let epoch = self.epoch.try_lock().map_err(|_| pointer::UNVERIFIABLE)?;
        let (epoch, _) = epoch
            .as_ref()
            .filter(|(_, locked)| !locked)
            .ok_or(pointer::UNVERIFIABLE)?;
        let x = &epoch
            .x11
            .as_ref()
            .ok_or(pointer::UNVERIFIABLE)?
            .desktop
            .connection;
        if let Some((window, frame)) = image {
            let rect = pointer::client_geometry(x, window, target)?;
            let current = [
                f64::from(rect.x),
                f64::from(rect.y),
                f64::from(rect.width),
                f64::from(rect.height),
            ];
            if current != frame {
                return Err(pointer::UNVERIFIABLE);
            }
        } else {
            pointer::scroll_client(x, target)?;
        }
        Ok(())
    }

    pub(super) fn seat_keyboard_reviewed(&self) -> bool {
        self.fronting_reviewed
    }

    pub(super) async fn target_is_active(
        self: &Arc<Self>,
        grant: &ProcessGrant,
    ) -> Result<bool, &'static str> {
        let driver = self.driver();
        let grant = grant.clone();
        tokio::task::spawn_blocking(move || {
            let (seat, _, _) = driver.keyboard_session()?;
            let _operation = x11::operation_scope();
            let (window, _) = input::target_window(&seat.connection, &grant)?;
            input::active(&seat.connection, window, &grant)
        })
        .await
        .unwrap_or(Err("focus_unreadable"))
    }

    /// What is known about the switch now. An app opened before a consent card
    /// turned it on can stay hidden until the person opens it again.
    async fn accessibility_switch(&self) -> Option<bool> {
        match self.refresh_with_environment().await {
            Ok((_, _, environment)) => session::read_accessibility_switch(&environment).await,
            Err(_) => None,
        }
    }

    /// Say in a list of apps that open ones may be missing from it.
    pub(super) async fn name_hidden_apps(&self, reply: &mut Value, can_ask: bool) {
        let Some(note) = hidden_app_remedy(self.accessibility_switch().await, can_ask, true) else {
            return;
        };
        let text = reply[super::STATE_TEXT_FIELD].as_str().unwrap_or_default();
        reply[super::STATE_TEXT_FIELD] = json!(format!("{text}{note}\n"));
        // The text an agent reads is built from `apps` and `remedy`.
        reply["remedy"] = json!(note);
    }

    pub(super) async fn select(
        self: &Arc<Self>,
        target: &str,
        can_ask: bool,
    ) -> Result<(ProcessGrant, String), Value> {
        let mut selected = self.select_visible(target).await;
        if let Err(refusal) = &mut selected {
            if refusal["outcome"] == "not_running" {
                if let Some(note) =
                    hidden_app_remedy(self.accessibility_switch().await, can_ask, false)
                {
                    refusal["remedy"] = json!(note);
                } else if !cerebellum_linux::identity::is_subject(
                    &target.trim().to_ascii_lowercase(),
                ) {
                    // Nothing says that an app of this name exists, so "start
                    // it" would send the agent the wrong way.
                    let candidates = refusal.get("candidates").cloned();
                    *refusal = super::target_resolution::not_named(target.trim());
                    if let Some(candidates) = candidates {
                        refusal["candidates"] = candidates;
                    }
                }
            }
        }
        selected
    }

    pub(super) async fn select_visible(
        self: &Arc<Self>,
        target: &str,
    ) -> Result<(ProcessGrant, String), Value> {
        self.select_visible_holding(target, None).await
    }

    pub(super) async fn select_visible_holding(
        self: &Arc<Self>,
        target: &str,
        hold: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
    ) -> Result<(ProcessGrant, String), Value> {
        let source = Source(self.clone());
        let session = self.clone();
        let target = target.trim().to_owned();
        let (epoch, _, environment) = self
            .refresh_with_environment()
            .await
            .map_err(|failure| failure.reply(ComputerCapability::ReadState))?;
        traced_blocking(move || {
            let _permit = hold;
            let apps = desk_step!(
                "LinuxSession::select",
                "read AT-SPI inventory",
                session.target_inventory(&source)
            )
            .map_err(semantic_read_refusal)?;
            let names = session.inventory_names(&apps, &environment, &target)?;
            if let Some((app, grant)) = select_inventory_app(&apps, &names, &target)? {
                desk_step!(
                    "LinuxSession::select",
                    "verify selected AT-SPI target",
                    source.verify(grant)
                )
                .map_err(semantic_read_refusal)?;
                let proof = app.proof.as_ref().expect("a semantic grant has a proof");
                return Ok((grant.clone(), describe_app(proof, Some(&app.name))));
            }
            let qualified = cerebellum_linux::identity::is_subject(&target.to_ascii_lowercase());
            if epoch.key.kind == SessionKind::X11 {
                let desktop = epoch
                    .x11
                    .as_ref()
                    .ok_or_else(|| semantic_read_refusal("backend_unavailable"))?;
                let pids = desktop
                    .desktop
                    .window_owner_pids()
                    .map_err(|_| semantic_read_refusal("backend_unavailable"))?;
                for pid in pids {
                    if let Ok(app) = session.prove_process(pid, None) {
                        let matches = if qualified {
                            app.subject.eq_ignore_ascii_case(&target)
                        } else {
                            app.path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| {
                                    name.eq_ignore_ascii_case(&target)
                                        || super::target_resolution::names_in_part(name, &target)
                                })
                        };
                        if matches {
                            return Err(semantic_read_refusal("accessibility_tree_unavailable"));
                        }
                    }
                }
            }
            let mut reply = json!({"outcome": "not_running", "bundle_identity": target,
                "remedy": "start the application, then retry"});
            let candidates: BTreeSet<_> = names
                .iter()
                .flatten()
                .filter(|entry| {
                    super::target_resolution::names_in_part(&entry.name, &target)
                        || super::target_resolution::names_in_part(&entry.id, &target)
                })
                .filter_map(|entry| {
                    let (_, grant) = select_inventory_app(&apps, &names, &entry.id).ok()??;
                    Some((&entry.id, grant.pid))
                })
                .collect();
            if !candidates.is_empty() {
                reply["candidates"] = json!(candidates
                    .into_iter()
                    .map(|(id, pid)| running_candidate(id, id, pid))
                    .collect::<Vec<_>>());
            }
            Err(reply)
        })
        .await
        .unwrap_or_else(|_| Err(semantic_read_refusal("backend_unavailable")))
    }

    fn target_inventory(
        &self,
        source: &Source,
    ) -> Result<Vec<semantic::Application>, &'static str> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(inventory) = self.inventory_for_test {
            return Ok(inventory());
        }
        source.inventory()
    }

    fn inventory_names(
        &self,
        apps: &[semantic::Application],
        environment: &Environment,
        target: &str,
    ) -> Result<Vec<Vec<DesktopName>>, Value> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(names) = self.desktop_names_for_test {
            return Ok(apps.iter().map(names).collect());
        }
        // A package or executable ID needs desktop names only if several
        // matches might need to be listed with a more specific ID.
        if cerebellum_linux::identity::is_subject(&target.to_ascii_lowercase())
            && apps
                .iter()
                .filter(|app| {
                    app.grant
                        .as_ref()
                        .is_some_and(|grant| grant.bundle_identity.eq_ignore_ascii_case(target))
                })
                .take(2)
                .count()
                <= 1
        {
            return Ok(vec![Vec::new(); apps.len()]);
        }
        let Some(identity) = &self.identity else {
            return Ok(vec![Vec::new(); apps.len()]);
        };
        let proved = apps
            .iter()
            .filter_map(|app| app.proof.as_ref().ok())
            .collect::<Vec<_>>();
        let deadline = Instant::now() + LAUNCH_DISCOVERY_TIMEOUT;
        let mut names = self
            .launch_discovery
            .running_names(
                identity,
                environment,
                &proved,
                &|| Instant::now() >= deadline,
                semantic::launch::program_from_readings,
            )
            .map_err(|refusal| semantic_read_refusal(refusal.reason()))?
            .into_iter();
        Ok(apps
            .iter()
            .map(|app| {
                if app.proof.is_ok() {
                    names.next().expect("desktop names for every proof")
                } else {
                    Vec::new()
                }
            })
            .collect())
    }

    pub(super) async fn admit_named(
        self: &Arc<Self>,
        app_services: &Apps,
        target: &str,
        consent: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Result<(ProcessGrant, GrantAdmission), AppRefusal> {
        let (grant, display_name) = self
            .select(target, consent.can_ask_for_grants())
            .await
            .map_err(|refusal| {
                if consent.expects_process() {
                    let _ = consent.check_process(None);
                }
                AppRefusal::Resolution(refusal)
            })?;
        self.admit_bound(app_services, grant, Some(display_name), consent, cancel)
            .await
    }

    pub(super) async fn admit_bound(
        self: &Arc<Self>,
        app_services: &Apps,
        grant: ProcessGrant,
        display_name: Option<String>,
        consent: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Result<(ProcessGrant, GrantAdmission), AppRefusal> {
        let display_name = match display_name {
            Some(name) => {
                self.verify_bound(&grant)
                    .await
                    .map_err(|reason| AppRefusal::Resolution(semantic_read_refusal(reason)))?;
                name
            }
            None => {
                let source = Source(self.clone());
                let selected = grant.clone();
                traced_blocking(move || source.bound_display_name(&selected, describe_app))
                    .await
                    .unwrap_or(Err("backend_unavailable"))
                    .map_err(|reason| AppRefusal::Resolution(semantic_read_refusal(reason)))?
            }
        };
        let driver = self.driver();
        let need = GrantNeed::App {
            bundle_identity: grant.bundle_identity.clone(),
            display_name: app_name_or_identity(&display_name, &grant.bundle_identity),
            code: driver.app_code(&grant),
        };
        let admission = app_services
            .computer_grants()
            .require_process(&grant, &need, consent, cancel)
            .await
            .map_err(AppRefusal::Consent)?;
        self.verify_bound(&grant)
            .await
            .map_err(|reason| AppRefusal::Resolution(semantic_read_refusal(reason)))?;
        Ok((grant, admission))
    }

    pub(super) async fn verify_bound(
        self: &Arc<Self>,
        grant: &ProcessGrant,
    ) -> Result<(), &'static str> {
        let grant = grant.clone();
        let source = Source(self.clone());
        traced_blocking(move || {
            desk_step!(
                "LinuxSession::verify_bound",
                "verify bound AT-SPI target",
                source.verify(&grant)
            )
        })
        .await
        .unwrap_or(Err("backend_unavailable"))
    }

    pub(super) fn driver(self: &Arc<Self>) -> LinuxDriver {
        LinuxDriver {
            session: self.clone(),
            resolved: None,
            hooks: None,
            pointer_window: None,
            pointer_guard: None,
            scroll_guard: None,
        }
    }

    pub(super) async fn picture_backend(self: &Arc<Self>) -> picture::Backend {
        let desktop = match self.refresh().await {
            Ok((epoch, false)) => match (epoch.key.kind, self.capture_reviewed, &epoch.x11) {
                (SessionKind::Wayland, _, _) => Err(ImageUnavailable::PictureUnattributable),
                (SessionKind::X11, false, _) => Err(ImageUnavailable::RouteNotReviewed),
                (SessionKind::X11, true, Some(x)) => {
                    let facilities = x.desktop.connection.facilities();
                    if !facilities.composite || !facilities.damage || !facilities.resource {
                        Err(ImageUnavailable::BackendUnavailable)
                    } else if epoch.permissions.state(PermissionService::ScreenRecording)
                        != PermissionLiveness::Live
                    {
                        Err(ImageUnavailable::ScreenRecordingNotLive)
                    } else {
                        Ok(x.desktop.clone())
                    }
                }
                (SessionKind::X11, true, None) => Err(ImageUnavailable::BackendUnavailable),
            },
            Ok((_, true)) => Err(ImageUnavailable::PictureUnattributable),
            Err(_) => Err(ImageUnavailable::BackendUnavailable),
        };
        let source = Source(self.clone());
        picture::Backend::new(desktop, move |grant| source.verify(grant))
    }

    fn new(require_accessibility: bool, admitted: Arc<BTreeSet<String>>) -> Self {
        Self {
            read: Box::new(move || {
                Box::pin(async move {
                    let (desktop, logind) = desk_step!(
                        "LinuxSession::read",
                        "resolve logind/AT-SPI session",
                        session::resolve_with_logind(require_accessibility).await
                    )?;
                    // Session discovery has asked the bus daemon for its ID.
                    // DISPLAY alone proves none of the X11 facilities.
                    let permissions = PermissionLivenessReport::from_results(
                        desktop.accessibility.iter().map(|_| PermissionProbeResult {
                            service: PermissionService::Accessibility,
                            liveness: PermissionLiveness::Live,
                            responsible_process: "ck-cerebellum".into(),
                            off_main: true,
                        }),
                    );
                    Ok(SessionReading {
                        desktop,
                        logind: Some(logind),
                        x11_connection: None,
                        permissions,
                    })
                })
            }),
            epoch: Mutex::new(None),
            first_check: Mutex::new(()),
            keyboard_epoch: AtomicU64::new(0),
            daemon_proof: Arc::default(),
            x11_proof: session::X11ProofCache::default(),
            #[cfg(any(test, desktop_fixtures))]
            x11_proof_for_test: None,
            admitted,
            identity: None,
            launch_discovery: desktop_entry::DiscoveryCache::default(),
            connect_x11: false,
            capture_reviewed: false,
            fronting_reviewed: false,
            takeover_reviewed: false,
            #[cfg(feature = "desk-probe")]
            desk_target: std::sync::OnceLock::new(),
            #[cfg(any(test, desktop_fixtures))]
            picture_front_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            keyboard_checkpoint_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            pointer_fronting_interval_ms_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            proof_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            desktop_names_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            inventory_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            daemon_proof_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            daemon_readings: None,
            #[cfg(any(test, desktop_fixtures))]
            trace_atspi_daemon_for_test: false,
            #[cfg(any(test, desktop_fixtures))]
            write_timing_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            scope_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            launch_discovery_for_test: None,
            #[cfg(any(test, desktop_fixtures))]
            launch_spawns_for_test: None,
        }
    }

    async fn refresh(&self) -> Result<(Arc<Epoch>, bool), LinuxRefusal> {
        self.refresh_with_environment()
            .await
            .map(|(epoch, locked, _)| (epoch, locked))
    }

    async fn refresh_with_environment(
        &self,
    ) -> Result<(Arc<Epoch>, bool, Environment), LinuxRefusal> {
        let discovered = desk_step!(
            "LinuxSession::refresh_with_environment",
            "discover desktop epoch",
            self.discover().await
        )?;
        let (epoch, _, _) = &discovered;
        let Some(bus) = &epoch.bus else {
            return Ok(discovered);
        };

        let refusal = LinuxRefusal::NoSupportedSession;
        let deadline = Instant::now() + DAEMON_PROOF_LIMIT;
        // This is not the epoch lock: a call's first check needs only that
        // one, so it does not wait while another call verifies the daemon's
        // executable.
        let (mut cache, waited) = match self.daemon_proof.clone().try_lock_owned() {
            Ok(cache) => (cache, false),
            Err(_) => (
                desk_step!(
                    "LinuxSession::refresh_with_environment",
                    "wait for AT-SPI proof lock",
                    timeout_at(deadline, self.daemon_proof.clone().lock_owned()).await
                )
                .map_err(|_| refusal)?,
                true,
            ),
        };
        // A changed bus selection or a replacement connection gets a fresh
        // epoch serial, even if the daemon task did not change.
        let serial = epoch.serial;
        let cold = *cache != Some(serial);
        let mut deleted_library = false;
        if cold {
            *cache = None;
            let identity = self.identity.clone();
            let bus = bus.clone();
            #[cfg(any(test, desktop_fixtures))]
            let daemon_proof = self.daemon_proof_for_test.clone();
            #[cfg(any(test, desktop_fixtures))]
            let daemon_readings = self.daemon_readings.clone();
            #[cfg(any(test, desktop_fixtures))]
            let trace = self.trace_atspi_daemon_for_test;
            #[cfg(any(test, desktop_fixtures))]
            let before = Instant::now();
            // Keep the proof lock in the worker so a timed-out proof cannot
            // be followed by more workers while the original is still running.
            let prove = move || {
                let default_readings = DaemonReadings::default();
                let readings = &default_readings;
                #[cfg(any(test, desktop_fixtures))]
                let readings = daemon_readings.as_deref().unwrap_or(readings);
                let proof = desk_step!(
                    "LinuxSession::refresh_with_environment",
                    "prove AT-SPI daemon executable",
                    prove_accessibility_daemon(
                        &bus,
                        readings,
                        |bus| {
                            #[cfg(any(test, desktop_fixtures))]
                            if let Some(prove) = daemon_proof {
                                return prove(bus.daemon_peer().pid);
                            }
                            bus.read_daemon_image(
                                identity
                                    .as_deref()
                                    .ok_or(IdentityRefusal::AppIdentityUnproven)?,
                            )
                        },
                        #[cfg(any(test, desktop_fixtures))]
                        |step| trace_atspi_daemon(trace, format_args!("{step}")),
                    )
                );
                #[cfg(any(test, desktop_fixtures))]
                trace_atspi_daemon(
                    trace,
                    format_args!(
                        "proof worker finished for peer {:?} in {:?}: {proof:?}",
                        bus.daemon_peer(),
                        before.elapsed(),
                    ),
                );
                (cache, proof)
            };
            #[cfg(feature = "desk-probe")]
            let prove = desk_trace::carry(prove);
            let mut probe = tokio::task::spawn_blocking(prove);
            let proved = desk_step!(
                "LinuxSession::refresh_with_environment",
                "wait for AT-SPI daemon proof worker",
                timeout_at(deadline, &mut probe).await
            );
            (cache, deleted_library) = match proved {
                Ok(Ok((cache, Ok(proof)))) => (cache, proof.deleted_library),
                failure => {
                    probe.abort();
                    #[cfg(any(test, desktop_fixtures))]
                    self.trace_atspi_daemon(format_args!(
                        "could not admit daemon after {:?}: {:?}",
                        before.elapsed(),
                        failure.as_ref().map(|r| r.as_ref().map(|(_, proof)| proof)),
                    ));
                    #[cfg(feature = "desk-probe")]
                    let _ = desk_step!(
                        "LinuxSession::refresh_with_environment",
                        "AT-SPI daemon proof worker refused",
                        Err::<(), _>(failure.as_ref().map(|worker| {
                            worker.as_ref().map(|(_, proof)| proof.as_ref().map(|_| ()))
                        }))
                    );
                    #[cfg(not(any(test, desktop_fixtures, feature = "desk-probe")))]
                    let _ = failure;
                    return Err(refusal);
                }
            };
        }

        // A session or its bus can change while K1 runs. Re-read the selection
        // before installing a verdict; never use the replacement for this call.
        let checked = if cold || waited {
            desk_step!(
                "LinuxSession::refresh_with_environment",
                "wait for post-proof desktop rediscovery",
                timeout_at(deadline, self.discover()).await
            )
            .map_err(|_| refusal)??
        } else {
            discovered
        };
        let latch = desk_step!(
            "LinuxSession::refresh_with_environment",
            "wait for post-proof epoch lock",
            timeout_at(deadline, self.epoch.lock()).await
        )
        .map_err(|_| refusal)?;
        let Some((current, locked)) = latch
            .as_ref()
            .filter(|(current, _)| current.serial == serial && checked.0.serial == serial)
        else {
            #[cfg(any(test, desktop_fixtures))]
            self.trace_atspi_daemon(format_args!(
                "session or AT-SPI epoch changed during daemon admission"
            ));
            return desk_step!(
                "LinuxSession::refresh_with_environment",
                "compare AT-SPI and session epochs after daemon proof",
                Err(LinuxRefusal::AccessibilityBusReplaced)
            );
        };
        let bus = desk_step!(
            "LinuxSession::refresh_with_environment",
            "require a current AT-SPI connection",
            current.bus.as_ref().ok_or(refusal)
        )?;
        if !accessibility_daemon_generation_is_current(bus) {
            *cache = None;
            #[cfg(any(test, desktop_fixtures))]
            self.trace_atspi_daemon(format_args!(
                "SO_PEERCRED UID or daemon generation changed before admission"
            ));
            return desk_step!(
                "LinuxSession::refresh_with_environment",
                "check AT-SPI peer UID and daemon generation",
                Err(refusal)
            );
        }
        if Instant::now() >= deadline {
            #[cfg(any(test, desktop_fixtures))]
            self.trace_atspi_daemon(format_args!("daemon admission deadline elapsed before the final epoch and generation check completed"));
            return desk_step!(
                "LinuxSession::refresh_with_environment",
                "check remaining AT-SPI admission deadline",
                Err(refusal)
            );
        }
        if deleted_library {
            return Err(LinuxRefusal::SessionRestartRequired);
        }
        if cold {
            *cache = Some(serial);
        }
        Ok((checked.0, *locked, checked.2))
    }

    async fn read_epoch(
        &self,
        deadline: Instant,
    ) -> Result<(tokio::sync::MutexGuard<'_, PublishedEpoch>, SessionReading), LinuxRefusal> {
        let mut latch = desk_step!(
            "LinuxSession::discover",
            "wait for epoch lock",
            timeout_at(deadline, self.epoch.lock()).await
        )
        .map_err(|_| LinuxRefusal::BackendUnavailable)?;
        let reading = match desk_step!(
            "LinuxSession::discover",
            "wait for session reading",
            timeout_at(deadline, (self.read)()).await
        )
        .map_err(|_| LinuxRefusal::BackendUnavailable)
        .and_then(|reading| reading.map_err(|_| LinuxRefusal::NoSupportedSession))
        {
            Ok(reading) => reading,
            Err(reason) => {
                *latch = None;
                self.keyboard_epoch.store(0, AtomicOrdering::Release);
                return desk_step!(
                    "LinuxSession::discover",
                    "refuse failed session reading",
                    Err(reason)
                );
            }
        };
        Ok((latch, reading))
    }

    async fn discover(&self) -> Result<DiscoveredSession, LinuxRefusal> {
        match self.discover_x11(true).await? {
            Discovery::Ready(session) => Ok(session),
            Discovery::PendingXorgProof { .. } => Err(LinuxRefusal::NoSupportedSession),
        }
    }

    fn needs_x11_binding(&self, reading: &SessionReading) -> bool {
        #[cfg(any(test, desktop_fixtures))]
        if self.x11_proof_for_test.is_some() && reading.desktop.kind == SessionKind::X11 {
            return true;
        }
        reading.desktop.kind == SessionKind::X11 && (self.connect_x11 || reading.logind.is_some())
    }

    fn cached_x11(
        &self,
        reading: &SessionReading,
    ) -> Result<Option<x11::ProvenX11Server>, session::SessionRefusal> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(proof) = &self.x11_proof_for_test {
            return Ok((proof.cached)());
        }
        reading.x11_server(&self.x11_proof)
    }

    async fn prove_x11(
        &self,
        reading: &SessionReading,
    ) -> Result<x11::ProvenX11Server, session::SessionRefusal> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(proof) = &self.x11_proof_for_test {
            return (proof.finish)().await;
        }
        reading
            .logind
            .as_ref()
            .ok_or(session::NoSupportedSession)?
            .bind_x11_display(&self.x11_proof)
            .await
    }

    async fn discover_x11(&self, finish_proof: bool) -> Result<Discovery, LinuxRefusal> {
        let wire_parent = x11::current_deadline().map(Instant::from_std);
        let clipped = |end: Instant| wire_parent.map_or(end, |bound| end.min(bound));
        let mut deadline = clipped(Instant::now() + SESSION_READ_LIMIT);
        let (mut latch, mut reading) = self.read_epoch(deadline).await?;
        let mut server = None;
        if self.needs_x11_binding(&reading) {
            let refusal = LinuxRefusal::NoSupportedSession;
            match self.cached_x11(&reading) {
                Ok(Some(bound)) => server = Some(bound),
                cached => {
                    *latch = None;
                    self.keyboard_epoch.store(0, AtomicOrdering::Release);
                    cached.map_err(|_| refusal)?;
                    if !finish_proof {
                        return Ok(Discovery::PendingXorgProof {
                            locked: reading.desktop.locked,
                        });
                    }
                    // Other calls must be able to make their first check while
                    // this one waits for the package proof worker.
                    drop(latch);
                    let proof = self.prove_x11(&reading);
                    let proved = if let Some(end) = wire_parent {
                        timeout_at(end, proof).await.map_err(|_| refusal)?
                    } else {
                        proof.await
                    }
                    .map_err(|_| refusal)?;
                    let logind_identity = reading
                        .logind
                        .as_ref()
                        .map(session::LogindSession::identity);
                    let desktop_id = reading.desktop.id;
                    // Logind may change while the worker runs.
                    // Never substitute a different selection for this call.
                    deadline = clipped(Instant::now() + SESSION_READ_LIMIT);
                    (latch, reading) = self.read_epoch(deadline).await?;
                    let still_selected = reading.desktop.kind == SessionKind::X11
                        && reading.desktop.id == desktop_id
                        && reading
                            .logind
                            .as_ref()
                            .map(session::LogindSession::identity)
                            == logind_identity
                        && self
                            .cached_x11(&reading)
                            .is_ok_and(|bound| bound.as_ref() == Some(&proved));
                    if !still_selected {
                        return Err(refusal);
                    }
                    server = Some(proved);
                }
            }
        }
        let x11 = if self.connect_x11 && reading.desktop.kind == SessionKind::X11 {
            let endpoint = X11Endpoint {
                session: reading.desktop.id.clone(),
                server: server.ok_or(LinuxRefusal::NoSupportedSession)?,
            };
            let previous = latch
                .as_ref()
                .filter(|(epoch, _)| {
                    epoch.key.accessibility == reading.desktop.accessibility
                        && epoch.key.logind
                            == reading
                                .logind
                                .as_ref()
                                .map(session::LogindSession::identity)
                })
                .and_then(|(epoch, _)| epoch.x11.clone());
            let observe =
                (self.fronting_reviewed || self.takeover_reviewed) && !reading.desktop.locked;
            let x11_started = Instant::now();
            let x11_deadline = x11::operation_deadline();
            let refresh = move || {
                let _discovery = x11::bracket_scope(x11_deadline);
                desk_step!(
                    "LinuxSession::discover",
                    "refresh X11 epoch on worker",
                    X11Epoch::refresh(endpoint, previous, observe)
                )
            };
            #[cfg(feature = "desk-probe")]
            let refresh = desk_trace::carry(refresh);
            let probe = tokio::task::spawn_blocking(refresh);
            let result = desk_step!(
                "LinuxSession::discover",
                "wait for X11 epoch refresh worker",
                timeout_at(Instant::from_std(x11_deadline), probe).await
            );
            // A slow X server spends the X11 budget, not the remaining
            // session and AT-SPI budget. Both still honor the active deadline.
            deadline = clipped(deadline + x11_started.elapsed());
            match result {
                Ok(Ok(Ok(x11))) => {
                    reading.x11_connection = Some(x11.connection_id);
                    reading.permissions = x11_permissions(&reading.permissions, &x11, observe);
                    Some(x11)
                }
                failure => {
                    #[cfg(feature = "desk-probe")]
                    let _ = desk_step!(
                        "LinuxSession::discover",
                        "X11 epoch refresh worker refused",
                        Err::<(), _>(failure.as_ref().map(|worker| {
                            worker.as_ref().map(|result| result.as_ref().map(|_| ()))
                        }))
                    );
                    #[cfg(not(feature = "desk-probe"))]
                    let _ = failure;
                    *latch = None;
                    self.keyboard_epoch.store(0, AtomicOrdering::Release);
                    return Err(LinuxRefusal::NoSupportedSession);
                }
            }
        } else {
            None
        };
        let key = EpochKey {
            session: reading.desktop.id,
            logind: reading
                .logind
                .as_ref()
                .map(session::LogindSession::identity),
            kind: reading.desktop.kind,
            x11_connection: if reading.desktop.kind == SessionKind::X11 {
                reading.x11_connection
            } else {
                None
            },
            accessibility: reading.desktop.accessibility,
        };
        let previous = latch
            .as_ref()
            .filter(|(epoch, _)| epoch.key == key)
            .map(|(epoch, _)| epoch.clone());
        let bus = match (
            &key.accessibility,
            previous.as_ref().and_then(|epoch| epoch.bus.as_ref()),
        ) {
            (Some(accessibility), Some(bus)) => {
                let checked = desk_step!(
                    "LinuxSession::discover",
                    "wait for cached AT-SPI GetId",
                    timeout_at(deadline, bus.check_id(&accessibility.id)).await
                );
                if !matches!(checked, Ok(Ok(()))) {
                    #[cfg(any(test, desktop_fixtures))]
                    self.trace_atspi_daemon(format_args!("cached GetId failed: {checked:?}"));
                    *latch = None;
                    self.keyboard_epoch.store(0, AtomicOrdering::Release);
                    // The desktop reading can predate the loss of the cached connection.
                    // Check the selected bus identity once to classify the refusal; do not
                    // install or use the replacement for the in-flight request.
                    if Instant::now() < deadline
                        && matches!(
                            timeout_at(deadline, (self.read)()).await,
                             Ok(Ok(latest)) if latest.desktop.accessibility.as_ref()
                                 .is_some_and(|bus| bus.id != accessibility.id || bus.daemon != accessibility.daemon)
                        )
                    {
                        return desk_step!(
                            "LinuxSession::discover",
                            "classify cached AT-SPI GetId failure",
                            Err(LinuxRefusal::AccessibilityBusReplaced)
                        );
                    }
                    return desk_step!(
                        "LinuxSession::discover",
                        "refuse failed cached AT-SPI GetId",
                        Err(LinuxRefusal::NoSupportedSession)
                    );
                }
                Some(bus.clone())
            }
            (Some(accessibility), None) => {
                let connected = desk_step!(
                    "LinuxSession::discover",
                    "wait for AT-SPI Bus::connect (optional)",
                    timeout_at(deadline, atspi::Bus::connect(accessibility)).await
                );
                #[cfg(any(test, desktop_fixtures))]
                if !matches!(connected, Ok(Ok(_))) {
                    self.trace_atspi_daemon(format_args!(
                        "reconnect to {} with selected peer {:?} and GetId {} failed: {connected:?}",
                        accessibility.address, accessibility.daemon, accessibility.id,
                    ));
                }
                connected.ok().and_then(Result::ok)
            }
            (None, _) => None,
        };
        let epoch = previous
            .filter(|epoch| epoch.bus.is_some() == bus.is_some())
            .unwrap_or_else(|| {
                Arc::new(Epoch {
                    serial: NEXT_EPOCH.fetch_add(1, AtomicOrdering::Relaxed),
                    key,
                    permissions: reading.permissions,
                    bus,
                    x11,
                    logind: reading.logind,
                })
            });
        *latch = Some((epoch.clone(), reading.desktop.locked));
        self.keyboard_epoch.store(
            if reading.desktop.locked {
                KEYBOARD_SESSION_LOCKED
            } else {
                epoch.serial
            },
            AtomicOrdering::Release,
        );
        Ok(Discovery::Ready((
            epoch,
            reading.desktop.locked,
            reading.desktop.environment,
        )))
    }

    #[cfg(any(test, desktop_fixtures))]
    fn trace_atspi_daemon(&self, message: std::fmt::Arguments<'_>) {
        trace_atspi_daemon(self.trace_atspi_daemon_for_test, message);
    }

    async fn check_launch_session(&self, serial: u64) -> Result<(), &'static str> {
        let (epoch, locked) = desk_step!(
            "LinuxSession::check_launch_session",
            "revalidate desktop before launch",
            self.refresh().await
        )
        .map_err(LinuxRefusal::session_reason)?;
        if locked {
            return Err("screen_locked");
        }
        if epoch.serial != serial {
            return Err("stale_reference");
        }
        Ok(())
    }

    async fn place_scope(&self, generation: ProcessGeneration) -> Result<(), &'static str> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(place) = &self.scope_for_test {
            return place(generation).await;
        }
        place_desktop_scope(generation)
            .await
            .map_err(|_| "launch_scope_unavailable")
    }

    /// The first check of a call that holds a position, made before its turn.
    /// It never starts the X11 proof: proofs run in the calls' order.
    pub async fn arrival_refusal(&self, capability: ComputerCapability) -> Option<Value> {
        let _one_at_a_time = self.first_check.lock().await;
        // Keeping a queue position is not authorization to use the candidate bus.
        let candidate = self.discover_x11(false).await;
        let candidate = match candidate {
            Ok(Discovery::PendingXorgProof { locked: true }) => {
                return Some(super::screen_locked_reply())
            }
            Ok(Discovery::PendingXorgProof { locked: false }) => return None,
            Ok(Discovery::Ready((epoch, locked, _))) => Ok((epoch, locked)),
            Err(error) => Err(error),
        };
        self.session_refusal(capability, candidate)
    }

    pub(super) async fn refusal(&self, capability: ComputerCapability) -> Option<Value> {
        self.session_refusal(capability, self.refresh().await)
    }

    fn session_refusal(
        &self,
        capability: ComputerCapability,
        session: Result<(Arc<Epoch>, bool), LinuxRefusal>,
    ) -> Option<Value> {
        use ComputerCapability::*;
        let (epoch, locked) = match session {
            Ok(state) => state,
            Err(reason) => return Some(reason.reply(capability)),
        };
        if locked {
            return Some(super::screen_locked_reply());
        }
        let reason =
            if capability != PressPoint && !self.admitted.contains(capability.capability_id()) {
                LinuxRefusal::RouteNotReviewed
            } else if capability == PressPoint {
                LinuxRefusal::PointHitTestUnsupported
            } else if epoch.key.kind == SessionKind::Wayland
                && matches!(
                    capability,
                    Type | Keys | TakeoverMove | TakeoverClick | TakeoverDrag | TakeoverScroll
                )
            {
                LinuxRefusal::WaylandSeatInputUnverifiable
            } else if capability == OpenApp
                || (matches!(
                    capability,
                    ListApps | Wait | ReadState | PressElement | WriteText
                ) && epoch.bus.is_some())
            {
                return None;
            } else if epoch.key.kind == SessionKind::X11 && epoch.key.x11_connection.is_none() {
                LinuxRefusal::BackendUnavailable
            } else if let Some(reply) = permissions::refusal(capability, &epoch.permissions) {
                return Some(reply);
            } else if (matches!(capability, Type | Keys) && self.fronting_reviewed
                || matches!(
                    capability,
                    TakeoverMove | TakeoverClick | TakeoverDrag | TakeoverScroll
                ) && self.takeover_reviewed)
                && epoch
                    .x11
                    .as_ref()
                    .and_then(|x| x.seat.as_ref())
                    .is_some_and(|seat| seat.is_live())
            {
                return None;
            } else {
                // Do not fall through to handlers for an unavailable Linux backend.
                LinuxRefusal::BackendUnavailable
            };
        Some(reason.reply(capability))
    }
}

fn accessibility_daemon_generation_is_current(bus: &atspi::Bus) -> bool {
    let peer = bus.daemon_peer();
    peer.uid == cerebellum_linux::bridge::read_effective_uid()
        && bus.read_daemon_generation().ok().as_deref() == Some(peer.generation.as_str())
}

pub fn require_daemon_pid_namespace(
    daemon: Option<PidNamespace>,
    local: Option<PidNamespace>,
) -> Result<(), IdentityRefusal> {
    if daemon.is_some() && daemon == local {
        Ok(())
    } else {
        Err(IdentityRefusal::AppIdentityUnproven)
    }
}

pub fn prove_accessibility_daemon(
    bus: &atspi::Bus,
    readings: &DaemonReadings,
    prove: impl FnOnce(&atspi::Bus) -> Result<atspi::DaemonImage, IdentityRefusal>,
    #[cfg(any(test, desktop_fixtures))] trace: impl Fn(&str),
) -> Result<atspi::DaemonImage, IdentityRefusal> {
    let refusal = IdentityRefusal::AppIdentityUnproven;
    let peer = bus.daemon_peer();
    if peer.uid != cerebellum_linux::bridge::read_effective_uid() {
        #[cfg(any(test, desktop_fixtures))]
        trace("SO_PEERCRED UID differs from effective UID");
        return desk_step!(
            "prove_accessibility_daemon",
            "match SO_PEERCRED UID to effective UID",
            Err(refusal)
        );
    }
    // An ancestor-mounted procfs can number tasks differently even when the
    // daemon and caller share a PID namespace. Compare the caller's only
    // thread-group ID in the held procfs against getpid() before admitting it.
    if (readings.procfs_ids)(bus).as_deref() != Some(&[std::process::id()]) {
        #[cfg(any(test, desktop_fixtures))]
        trace("procfs does not use the caller's active PID namespace");
        return desk_step!(
            "prove_accessibility_daemon",
            "verify procfs PID namespace against getpid",
            Err(refusal)
        );
    }
    let namespace = desk_step!(
        "prove_accessibility_daemon",
        "match daemon and caller PID namespaces",
        require_daemon_pid_namespace(
            (readings.daemon_namespace)(bus),
            (readings.local_namespace)(bus),
        )
    );
    #[cfg(any(test, desktop_fixtures))]
    if namespace.is_err() {
        trace("daemon and local PID namespaces differ or could not be read");
    }
    namespace?;
    let proof = desk_step!(
        "prove_accessibility_daemon",
        "read identity of SO_PEERCRED PID",
        prove(bus)
    );
    #[cfg(any(test, desktop_fixtures))]
    if proof.is_err() {
        trace("K1 refused the SO_PEERCRED PID");
    }
    let proof = proof?;
    if !is_accessibility_daemon(&proof.executable) {
        #[cfg(any(test, desktop_fixtures))]
        trace("K1 proof has an unapproved executable basename or subject");
        return desk_step!(
            "prove_accessibility_daemon",
            "admit daemon executable basename and subject",
            Err(refusal)
        );
    }
    if proof.executable.generation_evidence() != peer.generation {
        #[cfg(any(test, desktop_fixtures))]
        trace("K1 generation differs from the pre-handshake generation");
        return desk_step!(
            "prove_accessibility_daemon",
            "match proof to pre-handshake daemon generation",
            Err(refusal)
        );
    }
    if (readings.generation_after_proof)(bus).as_deref() != Some(&peer.generation) {
        #[cfg(any(test, desktop_fixtures))]
        trace("daemon generation changed or could not be read after K1");
        return desk_step!(
            "prove_accessibility_daemon",
            "re-read daemon generation after identity proof",
            Err(refusal)
        );
    }
    Ok(proof)
}

#[cfg(any(test, desktop_fixtures))]
fn trace_atspi_daemon(enabled: bool, message: std::fmt::Arguments<'_>) {
    if enabled {
        println!("Native AT-SPI session: {message}");
    }
}

fn running_candidate(name: &str, bundle_identity: &str, pid: u32) -> Value {
    json!({"name": name, "bundle_identity": bundle_identity, "pid": pid})
}

pub fn select_inventory_app<'a>(
    apps: &'a [semantic::Application],
    desktop_names: &[Vec<DesktopName>],
    target: &str,
) -> Result<Option<(&'a semantic::Application, &'a ProcessGrant)>, Value> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Rank {
        Registered,
        Verified(TargetMatch),
    }

    let qualified = cerebellum_linux::identity::is_subject(&target.to_ascii_lowercase());
    let mut rank = None;
    let mut matched = Vec::new();
    for (app, desktop) in apps.iter().zip(desktop_names) {
        let (Ok(proof), Some(grant)) = (&app.proof, &app.grant) else {
            continue;
        };
        let aliases = AppNames {
            subject: &proof.subject,
            desktop,
        };
        // The running list shows the peer's registered name. Accept it only
        // after proving the program, and never over a verified alias.
        let current = if let Some(verified) = aliases.matches(target) {
            Rank::Verified(verified)
        } else if !qualified && super::target_resolution::same_name(&app.name, target) {
            Rank::Registered
        } else {
            continue;
        };
        if rank.is_none_or(|rank| current > rank) {
            matched.clear();
            rank = Some(current);
        }
        if rank == Some(current) {
            matched.push((app, grant, proof, desktop));
        }
    }
    if !qualified
        && !matches!(rank, Some(Rank::Verified(_)))
        && apps.iter().any(|app| {
            app.proof == Err(IdentityRefusal::OperatorAppBlocked)
                && super::target_resolution::same_name(&app.name, target)
        })
    {
        return Err(semantic_read_refusal("operator_app_blocked"));
    }
    if matched.is_empty() && !qualified {
        // An unproved peer's name can explain a refusal, but cannot select
        // a program. Keep the more specific proof refusal when known.
        let refusal = apps
            .iter()
            .filter_map(|app| {
                app.proof.as_ref().err().copied().filter(|_| {
                    super::target_resolution::same_name(&app.name, target)
                        || super::target_resolution::names_in_part(&app.name, target)
                })
            })
            .min_by_key(|reason| *reason != IdentityRefusal::OperatorAppBlocked);
        if let Some(reason) = refusal {
            return Err(semantic_read_refusal(reason.reason()));
        }
    }
    let Some(&(app, grant, _, _)) = matched.first() else {
        return Ok(None);
    };
    let mut seen = BTreeSet::new();
    let programs = matched
        .iter()
        .filter(|(_, _, proof, _)| seen.insert((&proof.subject, proof.exe_device, proof.exe_inode)))
        .collect::<Vec<_>>();
    if programs.len() > 1 {
        let mut all_have_ids = true;
        let candidates = programs
            .into_iter()
            .map(|(_, grant, proof, desktop)| {
                let entry = desktop.iter().find(|entry| {
                    apps.iter()
                        .zip(desktop_names)
                        .filter(|(other, _)| {
                            other.proof.as_ref().is_ok_and(|other| {
                                other.exe_device != proof.exe_device
                                    || other.exe_inode != proof.exe_inode
                                    || other.subject != proof.subject
                            })
                        })
                        .all(|(_, entries)| entries.iter().all(|other| other.id != entry.id))
                });
                match entry {
                    Some(entry) => running_candidate(&entry.name, &entry.id, grant.pid),
                    None => {
                        all_have_ids = false;
                        running_candidate(
                            &describe_app(proof, None),
                            &grant.bundle_identity,
                            grant.pid,
                        )
                    }
                }
            })
            .collect::<Vec<_>>();
        let remedy = if all_have_ids {
            "use a unique desktop file ID"
        } else {
            "If the app you mean is listed with a desktop file ID (it ends in .desktop), use that ID. Otherwise ask the person to close the other app, then try again."
        };
        return Err(
            json!({"outcome": "ambiguous_app", "reason": "ambiguous_app", "target": target,
            "candidates": candidates, "remedy": remedy}),
        );
    }
    if matched
        .iter()
        .any(|(_, other, _, _)| grant.pid != other.pid)
    {
        return Err(
            json!({"outcome": "ambiguous", "reason": "ambiguous_app", "bundle_identity": target,
            "remedy": "quit all but one matching instance, then retry"}),
        );
    }
    Ok(Some((app, grant)))
}

/// What the person sees a proven program called: the name it registered, or
/// its file name. What is known about the program stands apart on the card,
/// see [`provenance`].
fn describe_app(app: &VerifiedApp, registered: Option<&str>) -> String {
    let file_name = || {
        app.path
            .file_name()
            .and_then(|name| clean_app_name(&name.to_string_lossy()))
    };
    registered
        .and_then(clean_app_name)
        .or_else(file_name)
        .unwrap_or_else(|| app_name_or_identity(&app.subject, ""))
}

/// Who published a proven program, for its card. Only the package manager's
/// record can say so. A program without a verified record is shown by its path,
/// because the digest in its subject tells a person nothing.
pub(crate) fn provenance(
    subject: &str,
    path: Option<&std::path::Path>,
) -> cerebellum_permissions::computer_grants::AppProvenance {
    let package = cerebellum_linux::identity::is_package_subject(subject)
        .then(|| subject.split_once(':'))
        .flatten()
        .map(|(manager, name)| {
            let kind = match manager {
                "dpkg" => "deb",
                "rpm" => "RPM",
                _ => "Snap",
            };
            format!("the installed {kind} package {name}")
        });
    cerebellum_permissions::computer_grants::AppProvenance {
        identifier: match &package {
            Some(_) => None,
            None => path.and_then(|path| clean_app_identifier(&path.to_string_lossy())),
        },
        publisher: package,
    }
}

fn is_accessibility_daemon(proof: &VerifiedApp) -> bool {
    matches!(
        proof.path.file_name().and_then(|name| name.to_str()),
        Some("dbus-daemon" | "dbus-broker" | "dbus-broker-launch")
    ) && matches!(proof.subject.split_once(':'), Some(("dpkg" | "rpm", _)))
}

// The launch resolver proved this program before deriving the grant need. No
// synthetic pid or desktop-file package is used in the grant store. The same
// snapshot is checked again before spawn and before letting the child run.
struct LaunchPackageCode(String);

impl AppCode for LaunchPackageCode {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Ok(AppIdentity {
            team_id: None,
            designated_requirement: self.0.clone(),
            ad_hoc: false,
            apple_anchored: false,
        })
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(self.0 == requirement)
    }

    fn provenance(&self) -> cerebellum_permissions::computer_grants::AppProvenance {
        provenance(&self.0, None)
    }
}

impl<B, D> ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    pub(super) async fn serve_linux_open_app<C: MonotonicClock>(
        &self,
        session: &Arc<LinuxSession>,
        request: OpenRequest,
        context: ServeContext<'_, C>,
    ) -> Value {
        use cerebellum_computer::platform::linux::launch;

        let (epoch, environment) = match desk_step!(
            "serve_linux_open_app",
            "initial Linux session refresh",
            session.refresh_with_environment().await
        ) {
            Ok((_, true, _)) => return super::screen_locked_reply(),
            Ok((epoch, false, environment)) => (epoch.serial, environment),
            Err(error) => return launch_failure(error.session_reason()),
        };
        let Some(identity) = session.identity.clone() else {
            return launch_failure("route_not_reviewed");
        };
        if context.cancel.is_cancelled() {
            return launch_failure("cancelled");
        }
        let Some(permit) = self.serializer.permits.try_resolution() else {
            return launch_failure("backend_unavailable");
        };
        let target = request.target.clone();
        let resolve_identity = identity.clone();
        let resolve_environment = environment.clone();
        let cancel = context.cancel.clone();
        let deadline = Instant::now() + LAUNCH_DISCOVERY_TIMEOUT;
        let discovery_session = session.clone();
        #[cfg(any(test, desktop_fixtures))]
        let discovery_for_test = session.launch_discovery_for_test.clone();
        let job = tokio::task::spawn_blocking(move || {
            // Timing out the await cannot interrupt a filesystem call. Keep
            // the slot until the blocking closure itself has finished.
            let _permit = permit;
            #[cfg(any(test, desktop_fixtures))]
            if let Some(discover) = discovery_for_test {
                return discover();
            }
            discovery_session.launch_discovery.resolve(
                &resolve_identity,
                &resolve_environment,
                &target,
                &|| cancel.is_cancelled() || Instant::now() >= deadline,
                semantic::launch::program_from_readings,
            )
        });
        let resolved = tokio::select! {
            biased;
            () = context.cancel.cancelled() => return launch_failure("cancelled"),
            () = tokio::time::sleep_until(deadline) => {
                return launch_failure(IdentityRefusal::AppIdentityUnproven.reason());
            }
            result = job => result,
        };
        let snapshot = match resolved {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(LaunchRefusal::NotInstalled)) => {
                return json!({"outcome":"no_installed_app_named", "target":request.target, "remedy":"use an exact desktop file ID, display name, or verified package identity"})
            }
            Ok(Err(LaunchRefusal::Ambiguous(candidates))) => {
                let candidates = candidates
                    .into_iter()
                    .map(|entry| json!({"name":entry.name, "bundle_identity":entry.id}))
                    .collect::<Vec<_>>();
                return json!({"outcome":"ambiguous_app", "target":request.target, "candidates":candidates, "remedy":"use a unique desktop file ID"});
            }
            Ok(Err(LaunchRefusal::Identity(IdentityRefusal::OperatorAppBlocked))) => {
                return super::operator_apps::refusal();
            }
            Ok(Err(reason)) => return launch_failure(reason.reason()),
            Err(_) => return launch_failure("backend_unavailable"),
        };
        let name = snapshot.name().to_owned();
        let subject = snapshot.subject().to_owned();
        let work = super::quarantine::CallWork::current();
        work.note_app(&subject);
        if super::operator_apps::title_names_operator_app(&name)
            || super::operator_apps::identity_blocked(&subject)
        {
            return super::operator_apps::refusal();
        }
        if request.url.is_some() {
            return launch_failure("launch_entry_unsupported");
        }
        if let Err(reason) = session.check_launch_session(epoch).await {
            return launch_failure(reason);
        }
        let need = GrantNeed::App {
            bundle_identity: subject.clone(),
            display_name: app_name_or_identity(&name, &subject),
            code: Arc::new(LaunchPackageCode(subject.clone())),
        };
        let grants = context.apps.computer_grants();
        let admission = match grants
            .require(&need, &context.consent, &context.cancel)
            .await
        {
            Ok(admission) => admission,
            Err(refusal) => return AppRefusal::Consent(refusal).reply(&subject),
        };
        if !grants.holds(&context.consent.caller, &need) {
            return json!({"outcome":"consent_unavailable", "remedy":"The person's permission for this app ended before the action, so nothing was done. Call again to ask them once more."});
        }
        if context.cancel.is_cancelled() {
            return launch_failure("cancelled");
        }
        let accessibility =
            if context.consent.can_ask_for_grants() && admission.accessibility.is_none() {
                session::read_accessibility_switch(&environment).await
            } else {
                None
            };
        let latch = super::open_app::arm_launch(&work, &context.cancel);
        let check = super::open_app::LaunchCheck::capture(work.clone(), &context);
        if !super::open_app::launch_live(&work, &context.cancel, work.dispatch_deadline()) {
            return super::open_app::stopped_launch_reply(&context.cancel);
        }
        let session = session.clone();
        let cancel = context.cancel.clone();
        let launch_work = work.clone();
        let launch_deadline = work.dispatch_deadline();
        let launch_latch = latch.clone();
        let opening = tokio::task::spawn_blocking(move || {
            let admit = || {
                let leave = check.admit(None)?;
                launch_latch.start().then_some(leave)
            };
            let run = || {
                if !super::open_app::launch_live(&launch_work, &cancel, launch_deadline) {
                    launch_latch.stop();
                    return Err("cancelled");
                }
                #[cfg(any(test, desktop_fixtures))]
                if let Some(spawns) = &session.launch_spawns_for_test {
                    let leave = admit().ok_or("cancelled")?;
                    check.effect(leave, || spawns.fetch_add(1, AtomicOrdering::Relaxed));
                    return Err("backend_unavailable");
                }
                let runtime = tokio::runtime::Handle::current();
                launch::release(
                    &snapshot,
                    &identity,
                    &environment,
                    || runtime.block_on(session.check_launch_session(epoch)),
                    || {
                        if !super::open_app::launch_live(&launch_work, &cancel, launch_deadline) {
                            return Err("cancelled");
                        }
                        Ok(())
                    },
                    |generation| {
                        runtime.block_on(async {
                            tokio::select! {
                                biased;
                                () = cancel.cancelled() => Err("cancelled"),
                                result = tokio::time::timeout(Duration::from_secs(3), session.place_scope(generation)) =>
                                    result.unwrap_or(Err("launch_scope_unavailable")),
                            }
                        })
                    },
                    launch::ReleaseAdmission::new(|detach| {
                        let Some(leave) = admit() else {
                            return Ok(false);
                        };
                        check.effect(leave, detach).map(|()| true)
                    }),
                )
            };
            let opened = run();
            launch_latch.complete();
            opened
        });
        // Continue observing the released child if the route stops waiting.
        let mut reply = tokio::spawn(async move {
            let _work = work;
            match opening.await {
                Ok(Ok(child)) => launch_settle_reply(child.settle().await),
                Ok(Err(reason)) => launch_failure(reason),
                Err(_) if latch.started() => launch_settle_reply(launch::Settle::Unknown),
                Err(_) => launch_failure("backend_unavailable"),
            }
        })
        .await
        .unwrap_or_else(|_| launch_failure("backend_unavailable"));
        crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
        use cerebellum_permissions::computer_grants::linux_accessibility::{self, Attempt};
        if admission.accessibility == Some(Attempt::Enabled)
            || ((accessibility == Some(true)
                || admission.accessibility == Some(Attempt::AlreadyOn))
                && linux_accessibility::switched_on())
        {
            super::hidden_apps::append_remedy(&mut reply, super::hidden_apps::REOPEN_AFTER_LAUNCH);
        } else if accessibility == Some(false) {
            // This call already had permission or its card didn't offer the
            // switch. Calling open_app again would just reuse that permission.
            super::hidden_apps::note_attempt(&mut reply, Some(Attempt::Off));
        }
        reply
    }
}

fn hidden_app_remedy(switch: Option<bool>, can_ask: bool, list: bool) -> Option<&'static str> {
    use cerebellum_permissions::computer_grants::linux_accessibility;
    super::hidden_apps::linux_remedy(
        switch,
        can_ask,
        list,
        linux_accessibility::switched_on(),
        linux_accessibility::switch_failed(),
    )
}

pub fn launch_failure(reason: &'static str) -> Value {
    match reason {
        "screen_locked" => super::screen_locked_reply(),
        "cancelled" => json!({"outcome":"cancelled"}),
        "no_supported_session" => {
            LinuxRefusal::NoSupportedSession.reply(ComputerCapability::OpenApp)
        }
        RESTART_SESSION_REASON => {
            LinuxRefusal::SessionRestartRequired.reply(ComputerCapability::OpenApp)
        }
        FLATPAK_APP => {
            json!({"outcome":"launch_failed", "reason":reason, "remedy":FLATPAK_REMEDY})
        }
        _ => json!({"outcome":"launch_failed", "reason":reason}),
    }
}

pub fn launch_settle_reply(settle: semantic::launch::Settle) -> Value {
    use semantic::launch::Settle;
    match settle {
        Settle::Running(pid) => {
            json!({"outcome":"launched_no_window", "pid":pid, "has_window":false, "frontmost":false})
        }
        Settle::Exited(exit) => {
            let detail = match exit {
                DesktopExit::Code(status) => json!({"exit_status":status}),
                DesktopExit::Signal(signal) => json!({"signal":signal}),
            };
            json!({"outcome":"launch_failed", "reason":"launch_child_exited", "detail":detail,
                "remedy":"The app's process ended right after it started. It may have handed over to a running copy. Call list_apps before you open it again."})
        }
        Settle::Unknown => json!({"outcome":"launch_failed", "reason":"launch_status_unknown",
            "remedy":"It isn't known whether the app started. Call list_apps before you open it again."}),
    }
}

/// The reason and the remedy for a Flatpak app, whether it runs or is to be
/// opened. Waiting or trying another name doesn't help, so it isn't told the
/// general remedy for an app that can't be read now.
const FLATPAK_APP: &str = "flatpak_app_unsupported";
const FLATPAK_REMEDY: &str = "This is a Flatpak app. Fonsos can't use Flatpak apps yet. If the app also comes as a package of your Linux distribution, install that one.";

pub fn semantic_read_refusal(reason: &'static str) -> Value {
    match reason {
        FLATPAK_APP => {
            json!({"outcome": "targets_unreadable", "reason": reason, "remedy": FLATPAK_REMEDY})
        }
        "screen_locked" => super::screen_locked_reply(),
        RESTART_SESSION_REASON => {
            LinuxRefusal::SessionRestartRequired.reply(ComputerCapability::ReadState)
        }
        "operator_app_blocked" => json!({"outcome": "authorization_denied", "reason": reason,
            "remedy": "choose a different application"}),
        APP_UPDATED => json!({"outcome": "targets_unreadable", "reason": reason,
            "remedy": APP_UPDATED_REMEDY}),
        _ => json!({"outcome": "targets_unreadable", "reason": reason,
            "remedy": "The apps on this desktop can't be read now. Wait a moment, then call read_state once more. If that fails too, tell the person."}),
    }
}

pub fn semantic_element_refusal(reason: &'static str) -> Value {
    match reason {
        "screen_locked" | "operator_app_blocked" => semantic_read_refusal(reason),
        RESTART_SESSION_REASON => {
            LinuxRefusal::SessionRestartRequired.reply(ComputerCapability::PressElement)
        }
        "secure_field_focused" => json!({
            "outcome": "secure_field_refused", "reason": reason,
            "remedy": "This field may hold a secret, such as a password, so it can't be used. Ask the person to fill it in themselves."}),
        // The focus check itself failed: nothing says a secure field is there,
        // only that one could not be ruled out, so the remedy is a new read.
        "focus_unreadable" => json!({
            "outcome": "secure_field_refused", "reason": reason,
            "remedy": "It couldn't be checked whether this field holds a secret, so nothing was done. Call read_state, then use the element's new id. If it's refused again, ask the person to do this step."}),
        "web_content_needs_type" => json!({"outcome": "web_content_needs_type", "reason": reason,
            "remedy": "This field belongs to a web page and can only be typed into. Call press_element on the field to place the caret, then use type."}),
        APP_UPDATED => json!({"outcome": "stale_element", "reason": reason,
            "remedy": APP_UPDATED_REMEDY}),
        _ => json!({"outcome": "stale_element", "reason": reason,
            "remedy": "The app changed after your last read, so this element id doesn't work any more. Call read_state and use a new id."}),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn poll_wait(
    session: Arc<LinuxSession>,
    work: super::quarantine::CallWork,
    grant: ProcessGrant,
    predicate: cerebellum_computer::dispatch::post_condition::PostCondition,
    timeout_ms: u64,
    cancel: CancelHandle,
    admission: GrantAdmission,
) -> Value {
    use cerebellum_computer::dispatch::{wait_until_predicate, PlatformPredicatePoller};
    match tokio::task::spawn_blocking(move || {
        let _ax = work.bound_ax();
        let mut poller = PlatformPredicatePoller::new(
            session.driver(),
            grant,
            Box::new(move || work.screen_locked()),
        );
        wait_until_predicate(&mut poller, predicate, timeout_ms, &|| {
            cancel.is_cancelled()
        })
    })
    .await
    {
        Ok(result) => {
            let terminal_reason = match &result.evidence {
                cerebellum_computer::dispatch::WaitEvidence::Indeterminate { reason, .. }
                    if matches!(
                        reason.as_str(),
                        "stale_reference" | "no_supported_session" | APP_UPDATED
                    ) =>
                {
                    Some(reason.clone())
                }
                _ => None,
            };
            let mut reply = super::wait_wire_reply(result);
            if let Some(reason) = terminal_reason {
                reply["reason"] = json!(reason);
            }
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
            reply
        }
        _ => super::wait_indeterminate_reply(None, json!({"reason": "polling_task_unavailable"})),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxRefusal {
    NoSupportedSession,
    SessionRestartRequired,
    AccessibilityBusReplaced,
    RouteNotReviewed,
    PointHitTestUnsupported,
    WaylandSeatInputUnverifiable,
    BackendUnavailable,
}

impl semantic::Session for LinuxSession {
    #[cfg(any(test, desktop_fixtures))]
    fn record_write_setter_ack_for_test(&self, elapsed: Duration) {
        if let Some(timing) = &self.write_timing_for_test {
            timing.lock().unwrap().setter_ack = Some(elapsed);
        }
    }

    fn frontmost_pid(&self) -> Option<u32> {
        let latch = self.epoch.try_lock().ok()?;
        let (epoch, locked) = latch.as_ref()?;
        let pid = epoch.x11.as_ref()?.active_pid.load(AtomicOrdering::Relaxed);
        (!locked && pid != 0).then_some(pid)
    }

    fn x11_has_no_active_window(&self) -> bool {
        let seat = self.epoch.try_lock().ok().and_then(|latch| {
            let (epoch, locked) = latch.as_ref()?;
            if *locked {
                return None;
            }
            epoch.x11.as_ref()?.seat.clone()
        });
        let _operation = x11::operation_scope();
        seat.is_some_and(|seat| seat.is_live() && seat.connection.active_window() == Ok(None))
    }

    fn hardware_input(
        &self,
    ) -> Result<(std::time::Instant, Option<std::time::Instant>), &'static str> {
        let seat = self
            .epoch
            .try_lock()
            .ok()
            .and_then(|latch| {
                let (epoch, locked) = latch.as_ref()?;
                if *locked {
                    return None;
                }
                epoch.x11.as_ref()?.seat.clone()
            })
            .ok_or(input::UNAVAILABLE)?;
        let sample = seat.sample()?;
        Ok((sample.opened, sample.last_input))
    }

    fn current(&self) -> Result<semantic::Live, &'static str> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| "no_supported_session")?;
        let (epoch, locked) =
            runtime
                .block_on(self.refresh())
                .map_err(|refusal| match refusal {
                    LinuxRefusal::AccessibilityBusReplaced => "stale_reference",
                    _ => refusal.session_reason(),
                })?;
        if locked {
            return Err("screen_locked");
        }
        if let Some(seat) = epoch.x11.as_ref().and_then(|x| x.seat.as_ref()) {
            // Capture queued input before a state read establishes its
            // comparison baseline. Observation loss does not stop AT-SPI.
            let _ = seat.sample();
        }
        let bus = epoch.bus.clone().ok_or("accessibility_tree_unavailable")?;
        Ok(semantic::Live {
            epoch: epoch.serial,
            bus,
        })
    }

    fn prove(&self, bus: &atspi::Bus, pid: u32) -> Result<VerifiedApp, IdentityRefusal> {
        self.prove_process(pid, Some(bus))
    }

    fn reprove(
        &self,
        bus: &atspi::Bus,
        pid: u32,
        generation: &str,
        subject: &str,
    ) -> Result<VerifiedApp, IdentityRefusal> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(prove) = self.proof_for_test {
            let app = prove(pid)?;
            return if app.generation_evidence() == generation && app.subject == subject {
                Ok(app)
            } else {
                Err(IdentityRefusal::StaleReference)
            };
        }
        let identity = self
            .identity
            .as_ref()
            .ok_or(IdentityRefusal::AppIdentityUnproven)?;
        bus.read_bound_app_identity(pid, identity, generation, subject)
    }
}

impl LinuxSession {
    fn prove_process(
        &self,
        pid: u32,
        bus: Option<&atspi::Bus>,
    ) -> Result<VerifiedApp, IdentityRefusal> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(prove) = self.proof_for_test {
            return prove(pid);
        }
        let identity = self
            .identity
            .as_ref()
            .ok_or(IdentityRefusal::AppIdentityUnproven)?;
        match bus {
            Some(bus) => bus.read_app_identity(pid, identity),
            None => identity.prove(pid),
        }
    }
}

impl LinuxRefusal {
    fn session_reason(self) -> &'static str {
        match self {
            Self::SessionRestartRequired => RESTART_SESSION_REASON,
            Self::BackendUnavailable => "backend_unavailable",
            _ => "no_supported_session",
        }
    }

    fn x11_seat_reason(self) -> &'static str {
        match self {
            Self::BackendUnavailable => self.session_reason(),
            _ => "no_supported_session",
        }
    }

    fn reply(self, capability: ComputerCapability) -> Value {
        use ComputerCapability::*;
        let (reason, remedy) = match self {
            Self::SessionRestartRequired => (RESTART_SESSION_REASON, RESTART_SESSION_REMEDY),
            Self::NoSupportedSession | Self::AccessibilityBusReplaced => (
                "no_supported_session",
                "use an active, verifiable Linux desktop session",
            ),
            Self::RouteNotReviewed => (
                "route_not_reviewed",
                "use a build that carries the reviews for this operation",
            ),
            Self::PointHitTestUnsupported => (
                "point_hit_test_unsupported",
                "use press_element with an accessibility element id",
            ),
            Self::WaylandSeatInputUnverifiable => (
                "wayland_seat_input_unverifiable",
                "use an accessibility action instead of seat input on Wayland",
            ),
            Self::BackendUnavailable => (
                "backend_unavailable",
                "the Linux backend for this operation is unavailable",
            ),
        };
        let outcome = match capability {
            ListApps | ReadState | Wait => "targets_unreadable",
            OpenApp => "launch_failed",
            Type | Keys => "not_servable",
            _ => "authorization_denied",
        };
        json!({"outcome": outcome, "reason": reason, "remedy": remedy})
    }
}

pub(super) fn unproven_pointer_session_reply() -> Value {
    LinuxRefusal::NoSupportedSession.reply(ComputerCapability::TakeoverClick)
}

pub struct LinuxDriver {
    session: Arc<LinuxSession>,
    resolved: Option<(ElementResolutionResult, ElementHandle)>,
    hooks: Option<Box<dyn FrontedDispatchHooks>>,
    pointer_window: Option<u32>,
    pointer_guard: Option<GlobalPointerGuard>,
    scroll_guard: Option<GlobalScrollGuard>,
}

struct KeyboardReadback {
    focus: Option<super::keystrokes::TargetFocus>,
}

thread_local! {
    static KEYBOARD_READBACK: std::cell::RefCell<Option<KeyboardReadback>> = const {
        std::cell::RefCell::new(None)
    };
}

// The dispatcher and driver run synchronously on the same blocking worker.
// Keep the snapshot within that call, including if dispatch unwinds.
pub(super) fn with_keyboard_readback<T>(
    enabled: bool,
    dispatch: impl FnOnce() -> T,
) -> (T, Option<super::keystrokes::TargetFocus>) {
    if !enabled {
        return (dispatch(), None);
    }
    struct Restore(Option<KeyboardReadback>);
    impl Drop for Restore {
        fn drop(&mut self) {
            KEYBOARD_READBACK.replace(self.0.take());
        }
    }
    let _restore = Restore(KEYBOARD_READBACK.replace(Some(KeyboardReadback { focus: None })));
    let result = dispatch();
    let focus = KEYBOARD_READBACK.take().and_then(|readback| readback.focus);
    (result, focus)
}

#[cfg(feature = "desk-probe")]
pub(super) fn trace_keyboard_bound(bound_ms: Option<u64>, app_grant: bool) {
    let (path, line) = crate::computer_capability::budgets::FRONTING_BRACKET_SOURCE;
    match (bound_ms, app_grant) {
        (Some(ms @ crate::computer_capability::budgets::X11_TYPING_FRONTING_BRACKET_MS), true) => {
            let (path, line) =
                crate::computer_capability::budgets::X11_TYPING_FRONTING_BRACKET_SOURCE;
            desk_trace::note(
                "keyboard",
                "input bound source",
                format_args!("{ms} ms — X11_TYPING_FRONTING_BRACKET_MS ({path}:{line})"),
            );
        }
        (Some(ms), true) => desk_trace::note(
            "keyboard",
            "input bound source",
            format_args!("{ms} ms — FRONTING_BRACKET_MS ({path}:{line})",),
        ),
        (Some(ms), false) => desk_trace::note(
            "keyboard",
            "input bound source",
            format_args!(
            "{ms} ms — takeover vocabulary maximum_fronting_bracket_interval_ms (100 ms fallback)",
        ),
        ),
        (None, _) => desk_trace::note(
            "keyboard",
            "input bound source",
            format_args!("no temporary-front bound for the active keyboard route",),
        ),
    }
}

impl LinuxDriver {
    /// Only authenticated desktop peer PIDs may be submitted by a backend.
    pub fn prove_app(&self, pid: u32) -> Result<VerifiedApp, IdentityRefusal> {
        self.session
            .identity
            .as_ref()
            .ok_or(IdentityRefusal::AppIdentityUnproven)?
            .prove(pid)
    }

    pub fn app_code(
        &self,
        grant: &ProcessGrant,
    ) -> Arc<dyn cerebellum_permissions::computer_grants::AppCode> {
        #[cfg(any(test, desktop_fixtures))]
        if self.session.proof_for_test.is_some() {
            return Arc::new(cerebellum_permissions::computer_grants::SignedByFixtureTeam);
        }
        let mut grant = grant.clone();
        grant.process_generation_evidence =
            semantic::kernel_generation(&grant.process_generation_evidence);
        match &self.session.identity {
            Some(reader) => Arc::new(crate::computer_capability::apps::LinuxAppCode {
                grant,
                reader: Arc::clone(reader),
            }),
            None => Arc::new(cerebellum_permissions::computer_grants::NoIdentityReader),
        }
    }

    pub fn verify_target(&self, grant: &ProcessGrant) -> Result<VerifiedApp, IdentityRefusal> {
        self.session
            .identity
            .as_ref()
            .ok_or(IdentityRefusal::AppIdentityUnproven)?
            .reprove(
                grant.pid,
                &semantic::kernel_generation(&grant.process_generation_evidence),
                &grant.bundle_identity,
            )
    }

    fn source(&self) -> Source {
        Source(self.session.clone())
    }

    fn keyboard_session(
        &self,
    ) -> Result<(Arc<Seat>, bracket::EpochCheck, Environment), &'static str> {
        if !self.session.fronting_reviewed {
            return Err("route_not_reviewed");
        }
        self.x11_seat_session()
    }

    fn x11_seat_session(
        &self,
    ) -> Result<(Arc<Seat>, bracket::EpochCheck, Environment), &'static str> {
        self.x11_seat_checks()
            .map(|(seat, check, _, environment)| (seat, check, environment))
    }

    /// The seat with two session checks: a full one that may refresh the
    /// session over other X connections, and a grab-safe one for use under
    /// the seat's server grab right before a restore request.
    fn x11_seat_checks(
        &self,
    ) -> Result<
        (
            Arc<Seat>,
            bracket::EpochCheck,
            bracket::EpochCheck,
            Environment,
        ),
        &'static str,
    > {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| "no_supported_session")?;
        let (seat, epoch, environment) = self.read_x11_seat(&runtime)?;
        let revalidate = self.grab_safe_session_check(seat.clone(), epoch.clone(), runtime.clone());
        let session = self.session.clone();
        let check: bracket::EpochCheck = Arc::new(move || {
            let (current, locked) = runtime
                .block_on(session.refresh())
                .map_err(LinuxRefusal::x11_seat_reason)?;
            if locked {
                return Err("screen_locked");
            }
            if current.serial != epoch.serial {
                return Err("stale_reference");
            }
            Ok(())
        });
        Ok((seat, check, revalidate, environment))
    }

    /// Recheck the session without any X request, so it can run while the
    /// seat holds the server grab: the published epoch serial, the retained
    /// logind session's Active and LockedHint, and the seat's liveness.
    /// Without a retained logind session only the published serial and
    /// liveness are checked.
    fn grab_safe_session_check(
        &self,
        seat: Arc<Seat>,
        epoch: Arc<Epoch>,
        runtime: tokio::runtime::Handle,
    ) -> bracket::EpochCheck {
        let session = self.session.clone();
        Arc::new(move || {
            let published = || match session.keyboard_epoch.load(AtomicOrdering::Acquire) {
                KEYBOARD_SESSION_LOCKED => Err("screen_locked"),
                serial if serial == epoch.serial => Ok(()),
                _ => Err("stale_reference"),
            };
            published()?;
            if let Some(logind) = &epoch.logind {
                let limit = Instant::now() + SESSION_READ_LIMIT;
                let limit = x11::current_deadline()
                    .map(Instant::from_std)
                    .map_or(limit, |deadline| limit.min(deadline));
                let (active, locked) = runtime
                    .block_on(async { timeout_at(limit, logind.active_and_locked()).await })
                    .map_err(|_| "no_supported_session")?
                    .map_err(|_| "no_supported_session")?;
                if locked {
                    return Err("screen_locked");
                }
                if !active {
                    return Err("no_supported_session");
                }
            }
            if !seat.is_live() {
                return Err(input::UNAVAILABLE);
            }
            #[cfg(any(test, desktop_fixtures))]
            if let Some(checkpoint) = &session.keyboard_checkpoint_for_test {
                checkpoint(0, KeyboardCheckpoint::SessionRechecked);
            }
            // A newer epoch can be published while the retained session is
            // read; check the serial again last.
            published()
        })
    }

    fn read_x11_seat(
        &self,
        runtime: &tokio::runtime::Handle,
    ) -> Result<(Arc<Seat>, Arc<Epoch>, Environment), &'static str> {
        let (epoch, locked, environment) = runtime
            .block_on(self.session.refresh_with_environment())
            .map_err(LinuxRefusal::x11_seat_reason)?;
        if locked {
            return Err("screen_locked");
        }
        if epoch.key.kind != SessionKind::X11 {
            return Err("wayland_seat_input_unverifiable");
        }
        let seat = epoch
            .x11
            .as_ref()
            .and_then(|x| x.seat.clone())
            .ok_or(input::UNAVAILABLE)?;
        Ok((seat, epoch, environment))
    }

    fn keyboard_epoch_check(
        &self,
        seat: Arc<Seat>,
        epoch: Arc<Epoch>,
        runtime: tokio::runtime::Handle,
    ) -> Result<bracket::EpochCheck, &'static str> {
        if epoch.logind.is_none() && !cfg!(any(test, desktop_fixtures)) {
            return Err("no_supported_session");
        }
        let session = self.session.clone();
        Ok(Arc::new(move || {
            let published = || match session.keyboard_epoch.load(AtomicOrdering::Acquire) {
                KEYBOARD_SESSION_LOCKED => Err("screen_locked"),
                serial if serial == epoch.serial => Ok(()),
                _ => Err("stale_reference"),
            };
            published()?;
            if let Some(logind) = &epoch.logind {
                #[cfg(feature = "desk-probe")]
                let _logind = desk_trace::phase(
                    "keyboard session",
                    "read retained logind Active and LockedHint",
                );
                let limit = Instant::now() + SESSION_READ_LIMIT;
                let limit = x11::current_deadline()
                    .map(Instant::from_std)
                    .map_or(limit, |deadline| limit.min(deadline));
                let (active, locked) = desk_step!(
                    "keyboard session",
                    "retained logind reply",
                    runtime
                        .block_on(async { timeout_at(limit, logind.active_and_locked()).await })
                        .map_err(|_| "logind read timed out")
                        .and_then(|reply| reply.map_err(|_| "logind read failed"))
                )
                .map_err(|_| "no_supported_session")?;
                if locked {
                    return Err("screen_locked");
                }
                if !active {
                    return desk_step!(
                        "keyboard session",
                        "require retained logind session to be active",
                        Err("no_supported_session")
                    );
                }
            }
            if !seat.is_live() {
                return Err(input::UNAVAILABLE);
            }
            if !epoch
                .bus
                .as_ref()
                .is_some_and(accessibility_daemon_generation_is_current)
            {
                return Err("stale_reference");
            }
            published()
        }))
    }

    fn keyboard_floor<'a>(
        focus: &'a semantic::KeyboardFocus,
        target: &bracket::Target<'_>,
        deadline: Option<std::time::Instant>,
        history: Option<&atspi::FocusHistory>,
    ) -> Result<semantic::ClassifiedFocus<'a>, &'static str> {
        let read_before = KEYBOARD_READBACK.with_borrow(|slot| {
            slot.as_ref()
                .is_some_and(|readback| readback.focus.is_none())
        });
        let (classified, handle, before) = focus.read(target, deadline, read_before, history)?;
        if read_before {
            KEYBOARD_READBACK.with_borrow_mut(|slot| {
                if let Some(readback) = slot {
                    readback.focus = Some(super::keystrokes::TargetFocus {
                        handle,
                        before,
                        had_no_value: false,
                    });
                }
            });
        }
        Ok(classified)
    }

    fn bind_window(
        seat: &Arc<Seat>,
        grant: &ProcessGrant,
    ) -> Result<(Arc<WindowRecord>, Vec<u32>), &'static str> {
        let _operation = x11::operation_scope();
        let (id, stack) = input::target_window(&seat.connection, grant)?;
        let window = seat.record(id)?;
        if !window.matches(grant) {
            return Err("stale_reference");
        }
        Ok((Arc::new(window), stack))
    }

    fn keyboard_dispatch(
        &mut self,
        request: SyntheticDispatchRequest,
        character_interval: Duration,
        max_front_ms: Option<u64>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<KeyboardDispatch, DriverError> {
        #[cfg(feature = "desk-probe")]
        let preflight =
            desk_trace::phase("keyboard", "preflight through keymap, idle and grab checks");
        let mut hooks = max_front_ms
            .map(|_| {
                self.hooks
                    .take()
                    .ok_or_else(|| input_preflight("fronting_unavailable"))
            })
            .transpose()?;
        if !self.session.fronting_reviewed {
            return Err(input_preflight("route_not_reviewed"));
        }
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| input_preflight("no_supported_session"))?;
        let (seat, session_epoch, environment) =
            self.read_x11_seat(&runtime).map_err(input_preflight)?;
        #[cfg(any(test, desktop_fixtures))]
        let polls = std::cell::Cell::new(0_u8);
        #[cfg(any(test, desktop_fixtures))]
        let observe_wait = || {
            let count = polls.get();
            polls.set(count.saturating_add(1));
            // A second poll means the first acquisition attempt found the
            // seat occupied, not merely that dispatch reached the seat.
            if count == 1 {
                if let Some(checkpoint) = &self.session.keyboard_checkpoint_for_test {
                    checkpoint(request.target.pid, KeyboardCheckpoint::WaitingForSeat);
                }
            }
            cancelled()
        };
        #[cfg(any(test, desktop_fixtures))]
        let seat_cancelled = &observe_wait;
        #[cfg(not(any(test, desktop_fixtures)))]
        let seat_cancelled = cancelled;
        let _lane = seat.take(seat_cancelled).map_err(input_preflight)?;
        let precheck = x11::operation_scope();
        let binding = Self::bind_window(&seat, &request.target);
        #[cfg(feature = "desk-probe")]
        if let Some(owned) = self.session.desk_target.get() {
            use cerebellum_linux::{process_generation, ProcessGenerationReading};
            use std::sync::atomic::Ordering;

            if !matches!(&binding, Ok((window, _)) if window.id == owned.xid)
                || request.target.pid != owned.generation.pid
                || !matches!(process_generation(request.target.pid),
                    ProcessGenerationReading::Started { boot_id, start_ticks }
                    if boot_id == owned.generation.boot_id && start_ticks == owned.generation.start_ticks)
            {
                owned.mismatch.store(true, Ordering::Release);
                return Err(input_preflight("stale_reference"));
            }
        }
        let (window, stack) = binding.map_err(input_preflight)?;
        let live = semantic::Live {
            epoch: session_epoch.serial,
            bus: session_epoch
                .bus
                .clone()
                .ok_or_else(|| input_preflight("accessibility_tree_unavailable"))?,
        };
        let focused = desk_step!(
            "keyboard",
            "bind AT-SPI root and process in preflight",
            self.source().prepare_keyboard_focus(
                &request.target,
                live,
                &seat.connection,
                window.id
            )
        )
        .map_err(input_preflight)?;
        let selected_bus = session_epoch.key.accessibility.clone();
        let epoch = self
            .keyboard_epoch_check(seat.clone(), session_epoch, runtime)
            .map_err(input_preflight)?;
        let floor =
            |target: &bracket::Target<'_>, deadline, history: Option<&atspi::FocusHistory>| {
                #[cfg(any(test, desktop_fixtures))]
                if let Some(checkpoint) = &self.session.keyboard_checkpoint_for_test {
                    checkpoint(request.target.pid, KeyboardCheckpoint::BeforeKey);
                }
                Self::keyboard_floor(&focused, target, deadline, history)
            };
        let shortcuts = keyboard::read_shortcuts(&environment, self.session.identity.as_deref());
        let plan =
            keyboard::Plan::preflight(&seat, &request.action, &shortcuts).map_err(|error| {
                match error {
                    keyboard::Refusal::Reason(reason) | keyboard::Refusal::Blocked(reason) => {
                        input_preflight(reason)
                    }
                }
            })?;
        // Evaluate the full floor against the physical modifier state before
        // applying the idle gate; a held modifier can complete a blocked chord.
        bracket::observe_idle(&seat).map_err(input_preflight)?;
        if max_front_ms.is_none()
            && !input::active(&seat.connection, window.id, &request.target)
                .map_err(input_preflight)?
        {
            return Err(input_preflight(input::FOCUS));
        }
        drop(precheck);
        #[cfg(feature = "desk-probe")]
        drop(preflight);
        let target = bracket::Target::new(&seat, &request.target, window, epoch.clone(), epoch);
        let typing = bracket::Typing {
            plan: &plan,
            interval: character_interval,
            floor: &floor,
            subscribe: &|deadline| focused.subscribe(selected_bus.as_ref()?, deadline),
            requires_focus_anchor: focused.requires_focus_anchor(),
            restore_request_reserve: (max_front_ms
                == Some(crate::computer_capability::budgets::X11_TYPING_FRONTING_BRACKET_MS)
                && matches!(request.action, SyntheticAction::TypeText { .. }))
            .then_some(Duration::from_millis(
                crate::computer_capability::budgets::RESTORE_PREPARATION_RESERVE_MS,
            )),
        };
        if let (Some(bound), Some(hooks)) = (max_front_ms, hooks.as_mut()) {
            Ok(KeyboardDispatch::Fronted(bracket::run(
                target,
                &stack,
                bound,
                cancelled,
                hooks.as_mut(),
                bracket::Work::Type(typing),
            )))
        } else {
            bracket::type_active(&target, &typing, cancelled)
                .map(KeyboardDispatch::Active)
                .map_err(DriverError::SyntheticDispatchFailed)
        }
    }
}

enum KeyboardDispatch {
    Active(DispatchResult),
    Fronted(cerebellum_computer::dispatch::BracketReport),
}

fn input_preflight(reason: &'static str) -> DriverError {
    DriverError::SyntheticDispatchFailed(bracket::failure(
        reason,
        0,
        HeldStateDisposition::NoneHeld,
    ))
}

pub(super) fn keyboard_route_refusal(reason: &'static str) -> Value {
    keyboard_reason_reply(reason, 0, HeldStateDisposition::NoneHeld, None, false)
}

pub fn keyboard_dispatch_refusal(
    refusal: &cerebellum_computer::dispatch::DispatchError,
    chord: Option<&str>,
) -> Option<Value> {
    use cerebellum_computer::dispatch::DispatchError;
    use cerebellum_computer::platform::process_event::ProcessEventRefusal;
    match refusal {
        DispatchError::SyntheticSequenceFailed {
            posts_returned,
            held_state,
            refusal: ProcessEventRefusal::WindowServerUnreadable { reason },
        } => Some(keyboard_reason_reply(
            reason,
            *posts_returned,
            *held_state,
            chord,
            false,
        )),
        DispatchError::SyntheticSequenceFailed {
            posts_returned,
            held_state,
            refusal: ProcessEventRefusal::PostCallFailed(post),
        } => {
            // A post call that failed may still have delivered its event.
            let mut reply =
                keyboard_reason_reply(&post.reason, *posts_returned, *held_state, chord, true);
            reply["effect_status"] = json!("effect_indeterminate");
            Some(reply)
        }
        _ => None,
    }
}

fn keyboard_reason_reply(
    reason: &str,
    posts: u64,
    state: HeldStateDisposition,
    chord: Option<&str>,
    post_call_failed: bool,
) -> Value {
    let blocked = matches!(
        reason,
        keyboard::LOCK_REASON | "logout" | "vt_switch" | "sysrq" | "power"
    );
    let outcome = match (state, reason) {
        (HeldStateDisposition::Unknown, _) => "held_state_unknown",
        (_, "secure_field_focused" | "focus_unreadable") => "secure_field_refused",
        (_, "observer_unavailable") => "observer_unavailable",
        (_, "user_idle_below_threshold") => "not_idle",
        (_, "human_or_ambiguous_input") => "user_seized_control",
        (_, "screen_locked") => "screen_locked",
        (_, "fronting_bound_exceeded") => "fronting_bound_exceeded",
        _ => "dispatch_failed",
    };
    let mut reply = if blocked {
        if let Some(chord) = chord {
            super::chord_blocked_refusal(chord, reason)
        } else {
            json!({"outcome": outcome, "reason": reason, "remedy": "do this yourself; no grant admits a session-ending chord"})
        }
    } else if posts > 0 || state != HeldStateDisposition::NoneHeld || post_call_failed {
        // Typing may have begun: a post returned, a key may still be held or
        // was released, or a failed post call may have gone out. The post
        // count is input events, not characters, so it is not repeated here.
        let mut remedy = super::keystrokes::INPUT_MAY_HAVE_REACHED.to_owned();
        if reason == APP_UPDATED {
            remedy = format!("{remedy} {APP_UPDATED_REMEDY}");
        }
        json!({"outcome": outcome, "reason": reason, "remedy": remedy})
    } else if reason == APP_UPDATED {
        json!({"outcome": outcome, "reason": reason, "remedy": APP_UPDATED_REMEDY})
    } else {
        json!({"outcome": outcome, "reason": reason, "remedy": "read the current desktop state before deciding whether to retry"})
    };
    reply["posts_returned"] = json!(posts);
    reply["detail"] = json!({"reason": reason, "held_state": match state {
        HeldStateDisposition::NoneHeld => "none_held",
        HeldStateDisposition::Released { .. } => "released",
        HeldStateDisposition::Unknown => "unknown",
    }});
    if posts == 0 && state == HeldStateDisposition::NoneHeld {
        reply["effect_status"] = json!("not_dispatched");
    }
    reply
}

macro_rules! unsupported {
    ($error:expr; $(fn $name:ident($($parameter:ident: $input:ty),*) -> $output:ty;)*) => {
        $(fn $name(&mut self, $($parameter: $input),*) -> $output { Err($error) })*
    };
}

impl PlatformDriver for LinuxDriver {
    fn capability_declarations(
        &self,
        context: &CapabilityAdvertisementContext,
    ) -> Vec<CapabilityDeclaration> {
        capability_declarations(context, true)
    }

    fn session_locked(&self) -> Option<bool> {
        let epoch = self.session.epoch.try_lock().ok()?;
        epoch.as_ref().map(|(_, locked)| *locked)
    }

    fn input_observer_liveness(&self) -> InputObserverLiveness {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(test) = &self.session.picture_front_for_test {
            return test.observer.clone();
        }
        if let Some(live) = self.session.epoch.try_lock().ok().and_then(|latch| {
            latch
                .as_ref()
                .filter(|(_, locked)| !locked)
                .and_then(|(epoch, _)| {
                    epoch
                        .x11
                        .as_ref()?
                        .seat
                        .as_ref()
                        .map(|seat| seat.liveness())
                })
        }) {
            return live;
        }
        InputObserverLiveness {
            session_tap_live: false,
            raw_hid_live: false,
            self_echo_filter_live: false,
        }
    }

    fn accept_fronted_dispatch_hooks(&mut self, hooks: Box<dyn FrontedDispatchHooks>) -> bool {
        #[cfg(any(test, desktop_fixtures))]
        if self.session.picture_front_for_test.is_some() {
            self.hooks = Some(hooks);
            return true;
        }
        if !self.session.fronting_reviewed {
            return false;
        }
        self.hooks = Some(hooks);
        true
    }

    fn read_fronted(
        &mut self,
        target: &ProcessGrant,
        maximum_interval_ms: u64,
        cancelled: &dyn Fn() -> bool,
        read: &mut dyn FnMut(),
    ) -> Result<cerebellum_computer::dispatch::BracketReport, DriverError> {
        let mut hooks = self
            .hooks
            .take()
            .ok_or(DriverError::Unsupported("recording Linux picture hooks"))?;
        #[cfg(any(test, desktop_fixtures))]
        if let Some(test) = self.session.picture_front_for_test.as_ref() {
            return Ok((test.bracket)(
                target,
                maximum_interval_ms,
                hooks.as_mut(),
                read,
            ));
        }
        if !self.session.fronting_reviewed {
            return Err(input_preflight("route_not_reviewed"));
        }
        let (seat, epoch, revalidate, _) = self.x11_seat_checks().map_err(input_preflight)?;
        let _lane = seat.take(cancelled).map_err(input_preflight)?;
        self.source().verify(target).map_err(input_preflight)?;
        let (window, stack) = Self::bind_window(&seat, target).map_err(input_preflight)?;
        let target = bracket::Target::new(&seat, target, window, epoch, revalidate);
        Ok(bracket::run(
            target,
            &stack,
            maximum_interval_ms,
            cancelled,
            hooks.as_mut(),
            bracket::Work::Read(read),
        ))
    }

    fn verify_attendance(
        &mut self,
        request: AttendancePreconditionRequest,
    ) -> Result<AttendancePreconditionResult, DriverError> {
        self.source()
            .verify(&request.target)
            .map_err(DriverError::StartupRefused)?;
        Ok(AttendancePreconditionResult {
            valid: self.session_locked() == Some(false),
            lease_generation: Some(request.target.process_generation_evidence),
            age_ms: Some(0),
        })
    }

    fn uses_x11_seat_keyboard(&self) -> bool {
        true
    }

    fn fronting_session(&mut self) -> Result<Box<dyn FrontingSession>, DriverError> {
        let (seat, epoch, _) = self
            .keyboard_session()
            .map_err(DriverError::StartupRefused)?;
        let source = self.source();
        Ok(Box::new(bracket::OneWay::new(seat, epoch, move |grant| {
            source.verify(grant)
        })))
    }

    fn dispatch_per_pid(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        self.dispatch_per_pid_paced(leave, request, Duration::ZERO, cancelled)
    }

    fn dispatch_per_pid_paced(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        interval: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        match self.keyboard_dispatch(request, interval, None, cancelled)? {
            KeyboardDispatch::Active(result) => Ok(result),
            KeyboardDispatch::Fronted(_) => {
                Err(DriverError::Unsupported("active X11 keyboard route"))
            }
        }
    }

    fn dispatch_fronted(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: FrontedDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cerebellum_computer::dispatch::BracketReport, DriverError> {
        match self.keyboard_dispatch(
            request.synthetic,
            Duration::ZERO,
            Some(request.maximum_interval_ms),
            cancelled,
        )? {
            KeyboardDispatch::Fronted(report) => Ok(report),
            KeyboardDispatch::Active(_) => {
                Err(DriverError::Unsupported("fronted X11 keyboard route"))
            }
        }
    }

    fn read_accessibility_tree(
        &mut self,
        request: AccessibilityTreeRequest,
    ) -> Result<AccessibilityTreeResult, DriverError> {
        self.source().accessibility_tree(request)
    }

    fn read_accessibility_element(
        &mut self,
        request: AccessibilityElementReadRequest,
    ) -> Result<AccessibilityElementReadResult, DriverError> {
        let source = self.source();
        source.scoped_read(request).map_err(|error| {
            // A read that finished checked the session before and after
            // itself. One that failed part-way, such as at its deadline, may
            // have failed because the screen locked, so ask before its own
            // error is given as the reason.
            match semantic::Session::current(&*self.session) {
                Err("screen_locked") => DriverError::StartupRefused("screen_locked"),
                _ => error,
            }
        })
    }

    fn resolve_element(
        &mut self,
        request: ElementResolutionRequest,
    ) -> Result<ElementResolutionResult, DriverError> {
        self.resolved = None;
        let (resolution, handle) = self.source().resolve(request)?;
        self.resolved = Some((resolution.clone(), handle));
        Ok(resolution)
    }

    fn dispatch_semantic(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: SemanticDispatchRequest,
    ) -> Result<DispatchResult, DriverError> {
        let (resolved, handle) = self
            .resolved
            .take()
            .filter(|(resolved, _)| *resolved == request.element)
            .ok_or(DriverError::StartupRefused("stale_reference"))?;
        if request.action != SEMANTIC_PRESS_ACTION
            || !resolved.semantic_actions.contains(&request.action)
        {
            return Err(DriverError::Unsupported("AT-SPI action"));
        }
        self.source().press(&handle).map_err(|error| match error {
            ElementActionError::PlatformRefused(reason) => DriverError::StartupRefused(reason),
            _ => DriverError::Semantic(SemanticDriverError::PathUnavailable),
        })?;
        Ok(DispatchResult {
            accepted_by_platform: true,
            effect_status: EffectStatus::EffectIndeterminate,
            unreadable_subtrees: 0,
            delivery_posts_returned: 1,
            delivery_generation_verifications: 1,
        })
    }

    fn observe_effect(
        &mut self,
        request: EffectObservationRequest,
    ) -> Result<EffectObservationResult, DriverError> {
        Ok(self.source().effect(request))
    }

    fn query_focus(&mut self, request: FocusQueryRequest) -> Result<FocusQueryResult, DriverError> {
        let (seat, _, _) = self
            .keyboard_session()
            .map_err(DriverError::StartupRefused)?;
        let _operation = x11::operation_scope();
        let (id, _) = input::target_window(&seat.connection, &request.target)
            .map_err(DriverError::StartupRefused)?;
        let active = input::active(&seat.connection, id, &request.target)
            .map_err(DriverError::StartupRefused)?;
        if active {
            let source = self.source();
            source
                .verify(&request.target)
                .map_err(DriverError::StartupRefused)?;
            let focus = source
                .focused_element(&request.target)
                .ok()
                .flatten()
                .ok_or(DriverError::StartupRefused("focus_unreadable"))?;
            source
                .action_floor(&focus, true)
                .map_err(DriverError::StartupRefused)?;
        }
        Ok(FocusQueryResult {
            matches_target: active,
        })
    }

    fn accept_linux_pointer_window(&mut self, window: u32) -> bool {
        if !self.session.fronting_reviewed || !self.session.takeover_reviewed || window == 0 {
            return false;
        }
        self.pointer_window = Some(window);
        true
    }

    fn accept_pointer_fronting(&mut self, guard: GlobalPointerGuard) -> bool {
        if !self.session.fronting_reviewed
            || !self.session.takeover_reviewed
            || !self.session.has_unlocked_x11()
        {
            return false;
        }
        self.pointer_guard = Some(guard);
        true
    }

    fn accept_global_scroll_guard(&mut self, guard: GlobalScrollGuard) -> bool {
        if !self.session.takeover_reviewed || !self.session.has_unlocked_x11() {
            return false;
        }
        self.scroll_guard = Some(guard);
        true
    }

    fn dispatch_global(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: GlobalDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        use cerebellum_computer::dispatch::BracketStop;
        let fail = |reason| {
            DriverError::SyntheticDispatchFailed(bracket::failure(
                reason,
                0,
                HeldStateDisposition::NoneHeld,
            ))
        };
        if !self.session.takeover_reviewed || !request.action_is_admitted() {
            return Err(fail("route_not_reviewed"));
        }
        let action = request.synthetic.action;
        let grant = request.synthetic.target;
        let pointer_guard = self.pointer_guard.take();
        let scroll_guard = self.scroll_guard.take();
        let exact = self.pointer_window.take();
        let mut hooks = self.hooks.take();
        let fronting = pointer_guard.is_some();
        let scroll = matches!(action, SyntheticAction::Scroll { .. });
        if fronting != hooks.is_some()
            || fronting && !self.session.fronting_reviewed
            || (scroll && !fronting) != scroll_guard.is_some()
            || !fronting && matches!(action, SyntheticAction::ClickPointer { .. })
            || exact.is_some() != (fronting && !scroll)
        {
            return Err(fail(pointer::UNVERIFIABLE));
        }
        let (seat, epoch, revalidate, _) = self.x11_seat_checks().map_err(fail)?;
        let _lane = seat.take(cancelled).map_err(fail)?;
        let precheck = x11::operation_scope();
        let source = self.source();
        source
            .verify(&grant)
            .map_err(|reason| fail(pointer::target_refusal(reason)))?;
        let x = &seat.connection;
        let id = match (exact, fronting) {
            (Some(id), true) => id,
            (None, true) => pointer::scroll_client(x, &grant).map_err(fail)?,
            _ => pointer::active_client(x, &grant).map_err(fail)?,
        };
        let stack = x.client_stack().map_err(|_| fail(pointer::UNVERIFIABLE))?;
        if !stack.contains(&id) || pointer::client_geometry(x, id, &grant).is_err() {
            return Err(fail(pointer::UNVERIFIABLE));
        }
        let window = Arc::new(seat.record(id).map_err(|_| fail(pointer::UNVERIFIABLE))?);
        if !window.matches(&grant) {
            return Err(fail(pointer::UNVERIFIABLE));
        }
        let target = bracket::Target::new(&seat, &grant, window, epoch, revalidate);
        let gesture = pointer::Gesture::plan(
            &seat,
            &action,
            Duration::from_millis(request.minimum_inter_post_interval_ms.into()),
        )
        .map_err(fail)?;
        if cancelled() {
            return Err(fail("cancelled"));
        }
        if let Some(guard) = &pointer_guard {
            (guard.0)(std::time::Instant::now() + Duration::from_millis(300)).map_err(fail)?;
        }
        x.probe_active_pointer()
            .map_err(|_| fail(pointer::UNVERIFIABLE))?;
        drop(precheck);
        let posting = pointer::Posting {
            gesture,
            source: &source,
            pointer_guard,
            scroll_guard,
        };
        let report = if let Some(hooks) = hooks.as_deref_mut() {
            let maximum_interval_ms = 300;
            #[cfg(any(test, desktop_fixtures))]
            let maximum_interval_ms = self
                .session
                .pointer_fronting_interval_ms_for_test
                .unwrap_or(maximum_interval_ms);
            let report = bracket::run(
                target,
                &stack,
                maximum_interval_ms,
                cancelled,
                hooks,
                bracket::Work::Pointer(posting),
            );
            match report.stop {
                Some(BracketStop::PostFailed(failure)) => {
                    return Err(DriverError::SyntheticDispatchFailed(failure))
                }
                Some(BracketStop::Cancelled) => return Err(fail("cancelled")),
                Some(BracketStop::ObserverUnavailable) => return Err(fail(input::UNAVAILABLE)),
                Some(_) => return Err(fail(pointer::UNVERIFIABLE)),
                None => report,
            }
        } else {
            posting
                .active(&target, cancelled)
                .map_err(DriverError::SyntheticDispatchFailed)?
        };
        Ok(DispatchResult {
            accepted_by_platform: true,
            effect_status: EffectStatus::EffectIndeterminate,
            unreadable_subtrees: 0,
            delivery_posts_returned: report.posts_returned,
            delivery_generation_verifications: report.generation_verifications,
        })
    }

    fn fronting_snapshot(
        &mut self,
        target: &ProcessGrant,
    ) -> Result<FrontingSnapshot, DriverError> {
        let (seat, _, _) = self
            .keyboard_session()
            .map_err(DriverError::StartupRefused)?;
        let _operation = x11::operation_scope();
        let x = &seat.connection;
        let (id, stack) = input::target_window(x, target).map_err(DriverError::StartupRefused)?;
        let active = x
            .active_window()
            .map_err(|_| DriverError::StartupRefused(input::FOCUS))?;
        let active_pid = active
            .map(|window| x.window_generation(window))
            .transpose()
            .map_err(|_| DriverError::StartupRefused(input::FOCUS))?;
        Ok(FrontingSnapshot {
            captured_at_ms: X11_CLOCK
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_millis() as u64,
            frontmost_application_identity: active_pid.map(|(pid, _)| pid.to_string()),
            target_windows: vec![FrontingWindow {
                observation_window_id: id.to_string(),
                owning_process_generation: target.process_generation_evidence.clone(),
                activation_state: if active == Some(id) {
                    "active"
                } else {
                    "background"
                }
                .into(),
                z_order: stack.iter().position(|&window| window == id).unwrap_or(0) as i32,
            }],
            completeness: true,
        })
    }

    fn observe_input(
        &mut self,
        _request: InputObservationRequest,
    ) -> Result<InputObservationResult, DriverError> {
        let (seat, _, _) = self
            .keyboard_session()
            .map_err(DriverError::StartupRefused)?;
        let sample = seat.sample().map_err(DriverError::StartupRefused)?;
        Ok(InputObservationResult {
            human_or_ambiguous_input: sample.last_input.is_some_and(|at| {
                at.elapsed()
                    < Duration::from_millis(
                        cerebellum_computer::dispatch::OBSERVED_DISPATCH_IDLE_MS,
                    )
            }),
            detection_latency_ms: 0,
        })
    }
}

pub struct LinuxCaptureBackend;

impl CaptureBackend for LinuxCaptureBackend {
    fn platform_support(&self) -> Result<(), BackendError> {
        Err(BackendError::UnsupportedOnPlatform)
    }

    fn screen_recording_liveness(&self) -> PermissionLiveness {
        PermissionLiveness::Unresolved
    }

    unsupported!(BackendError::UnsupportedOnPlatform;
        fn enumerate_windows(_target: &ProcessGrant) -> Result<Vec<EnumeratedWindow>, BackendError>;
        fn poll_window_change(_target: &ProcessGrant) -> Result<Option<WindowChange>, BackendError>;
        fn capture_window(_request: &WindowCaptureRequest) -> Result<WindowCaptureFrame, BackendError>;
        fn capture_display(_request: &BroadDisplayCaptureRequest) -> Result<CaptureArtifact, BackendError>;
        fn begin_teardown() -> Result<BackendTeardownProgress, BackendError>;
        fn poll_teardown(_elapsed_ms: u64) -> Result<BackendTeardownProgress, BackendError>;
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_program_is_shown_by_its_name_alone_and_its_record_apart() {
        let app = |subject: &str, file: &str| VerifiedApp {
            generation: ProcessGeneration {
                pid: 1,
                boot_id: Default::default(),
                start_ticks: 1,
            },
            exe_device: 1,
            exe_inode: 1,
            path: format!("/opt/{file}").into(),
            subject: subject.into(),
        };
        let cut = format!("{}…", "x".repeat(117));
        let long = "x".repeat(300);
        let shown =
            |app: &VerifiedApp| provenance(&app.subject, Some(&app.path)).shown(&app.subject);
        let unverified = app("sha256:00", "editor");
        assert_eq!(describe_app(&unverified, Some(&long)), cut);
        assert_eq!(
            describe_app(&unverified, Some("Files (dpkg:nautilus)")),
            "Files dpkg nautilus"
        );
        assert_eq!(shown(&unverified), ["unknown", "/opt/editor"]);
        // A hidden character shows as a digest behind the path.
        let hidden = shown(&app("sha256:00", "\u{200b}editor"));
        assert!(hidden[1].starts_with("/opt/editor…"), "{}", hidden[1]);
        for (subject, publisher) in [
            ("dpkg:editor", "the installed deb package editor"),
            ("rpm:editor", "the installed RPM package editor"),
            ("snap:editor", "the installed Snap package editor"),
        ] {
            let packaged = app(subject, "editor");
            assert_eq!(describe_app(&packaged, Some(&long)), cut);
            assert_eq!(shown(&packaged), [publisher, subject]);
        }
        // The file name stands in for a name that shows nothing, and is cut too.
        for registered in [None, Some("\u{200b}")] {
            assert_eq!(
                describe_app(&app("dpkg:editor", &long), registered),
                cut,
                "{registered:?}"
            );
        }
    }

    #[test]
    fn a_program_path_with_hidden_characters_is_cleaned_and_marked() {
        use cerebellum_ability::label::is_invisible;
        let subject = "sha256:00";
        let described = |path: &str| {
            let provenance = provenance(subject, Some(std::path::Path::new(path)));
            let [publisher, shown] = provenance.shown(subject);
            assert_eq!(publisher, "unknown");
            // The card shows the line as it left this function.
            assert_eq!(provenance.identifier.as_ref(), Some(&shown), "{path:?}");
            shown
        };
        let known = "/opt/tools/editor";
        assert_eq!(described(known), known);
        for hidden in [
            "/opt/\u{200b}tools/editor",
            "/opt/tools/\u{202e}editor",
            "/opt/tools/editor\u{2066}",
        ] {
            let shown = described(hidden);
            assert!(!shown.contains(is_invisible), "{shown:?}");
            let digest = shown
                .strip_prefix(known)
                .and_then(|rest| rest.strip_prefix('…'))
                .and_then(|rest| rest.strip_suffix('…'))
                .unwrap_or_else(|| panic!("{hidden:?} is shown as {shown}"));
            assert_eq!(digest.len(), 16, "{shown}");
            // A file whose real name is that whole line still looks different.
            let copied = described(&shown);
            assert_ne!(copied, shown);
            assert!(!copied.contains(&format!("…{digest}…")), "{copied}");
        }
    }

    #[test]
    fn linux_identity_reader_binds_exactly_with_k1() {
        let bound = compiled_reviews().bound(LinuxReleaseInputs::IDENTITY);
        assert_eq!(
            crate::computer_capability::apps::PlatformResolver::HAS_APP_IDENTITY_READER,
            bound
        );
        let driver = Arc::new(LinuxSession::new(false, Arc::default())).driver();
        let placeholder = ProcessGrant {
            pid: 0,
            bundle_identity: "dpkg:fixture".into(),
            process_generation_evidence: "fixture".into(),
        };
        assert_eq!(
            driver.prove_app(placeholder.pid),
            Err(IdentityRefusal::AppIdentityUnproven)
        );
        assert_eq!(
            driver.app_code(&placeholder).identity().unwrap_err(),
            cerebellum_permissions::computer_grants::AppIdentityUnreadable::NoReader
        );
    }

    use super::fixtures::read_with;

    #[tokio::test]
    async fn linux_session_read_timeout_reports_backend_unavailable() {
        let mut session = LinuxSession::new(false, Arc::default());
        let reads = AtomicUsize::new(0);
        session.read = Box::new(move || {
            if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                Box::pin(std::future::ready(Ok(read_with(
                    SessionKind::Wayland,
                    "1",
                    "bus",
                    Default::default(),
                ))))
            } else {
                Box::pin(std::future::pending())
            }
        });
        session.refresh().await.unwrap();
        assert_ne!(session.keyboard_epoch.load(Ordering::Acquire), 0);

        let refused = session
            .refusal(ComputerCapability::ReadState)
            .await
            .unwrap();
        assert_eq!(refused["outcome"], "targets_unreadable", "{refused}");
        assert_eq!(refused["reason"], "backend_unavailable", "{refused}");
        assert!(session.epoch.lock().await.is_none());
        assert_eq!(session.keyboard_epoch.load(Ordering::Acquire), 0);

        let reason = tokio::task::spawn_blocking(move || semantic::Session::current(&session))
            .await
            .unwrap()
            .err();
        assert_eq!(reason, Some("backend_unavailable"));
    }

    #[tokio::test]
    async fn latch_remembers_only_the_current_epoch_and_rereads_the_lock() {
        use std::collections::VecDeque;
        let kind = SessionKind::Wayland;
        let unresolved = PermissionLivenessReport::default();
        let live = permissions::live_for_test();
        let first = read_with(kind, "1", "bus-one", unresolved.clone());
        let mut same = read_with(kind, "1", "bus-one", live.clone());
        same.desktop.locked = true;
        // Xwayland has no X11 epoch component.
        same.x11_connection = Some(31);
        // A replacement daemon can report the same D-Bus ID.
        let mut replaced_bus = read_with(kind, "1", "bus-one", live.clone());
        replaced_bus
            .desktop
            .accessibility
            .as_mut()
            .unwrap()
            .daemon
            .generation = "second".into();
        let replaced_session = read_with(SessionKind::X11, "2", "bus-two", unresolved);
        let mut reconnected_x11 = read_with(SessionKind::X11, "2", "bus-two", live);
        reconnected_x11.x11_connection = Some(2);
        let readings = std::sync::Mutex::new(VecDeque::from([
            Err(session::NoSupportedSession),
            Ok(first),
            Ok(same),
            Ok(replaced_bus),
            Ok(replaced_session),
            Ok(reconnected_x11),
            Err(session::NoSupportedSession),
        ]));
        let mut session = LinuxSession::new(true, Arc::default());
        session.read = Box::new(move || {
            Box::pin(std::future::ready(
                readings.lock().unwrap().pop_front().unwrap(),
            ))
        });
        assert!(matches!(
            session.refresh().await,
            Err(LinuxRefusal::NoSupportedSession)
        ));
        let (first, unlocked) = session.refresh().await.unwrap();
        assert!(!unlocked);
        let (same, locked) = session.refresh().await.unwrap();
        assert!(locked);
        assert!(Arc::ptr_eq(&first, &same));
        assert_eq!(
            same.permissions.state(PermissionService::Accessibility),
            PermissionLiveness::Unresolved
        );
        let (replaced_bus, _) = session.refresh().await.unwrap();
        assert!(!Arc::ptr_eq(&first, &replaced_bus));
        assert_eq!(
            replaced_bus
                .permissions
                .state(PermissionService::Accessibility),
            PermissionLiveness::Live
        );
        let (replaced_session, _) = session.refresh().await.unwrap();
        assert!(!Arc::ptr_eq(&replaced_bus, &replaced_session));
        let (reconnected, _) = session.refresh().await.unwrap();
        assert!(!Arc::ptr_eq(&replaced_session, &reconnected));
        assert!(matches!(
            session.refresh().await,
            Err(LinuxRefusal::NoSupportedSession)
        ));
        assert!(session.epoch.lock().await.is_none());
    }
}
