use super::*;

pub struct SessionObservation(Arc<Epoch>);

impl SessionObservation {
    pub fn serial(&self) -> u64 {
        self.0.serial
    }
    pub fn bus(&self) -> Option<atspi::Bus> {
        self.0.bus.clone()
    }
    pub fn same_session_as(&self, other: &Self) -> bool {
        self.0.key == other.0.key
    }
    pub fn seat(&self) -> Option<Arc<Seat>> {
        self.0.x11.as_ref()?.seat.clone()
    }
    pub fn desktop(&self) -> Option<Arc<picture::Desktop>> {
        Some(self.0.x11.as_ref()?.desktop.clone())
    }
}

pub async fn refresh_session(
    session: &LinuxSession,
) -> Result<(SessionObservation, bool), impl std::fmt::Debug> {
    session
        .refresh()
        .await
        .map(|(epoch, locked)| (SessionObservation(epoch), locked))
}

pub async fn can_discover_session(session: &LinuxSession) -> bool {
    session.discover().await.is_ok()
}

pub async fn select_app(
    session: &Arc<LinuxSession>,
    target: &str,
    can_ask: bool,
) -> Result<(ProcessGrant, String), Value> {
    session.select(target, can_ask).await
}

pub fn pretend_keyboard_session_serial(session: &LinuxSession, serial: u64) {
    session
        .keyboard_epoch
        .store(serial, AtomicOrdering::Release);
}

pub fn published_keyboard_serial(session: &LinuxSession) -> u64 {
    session.keyboard_epoch.load(AtomicOrdering::Acquire)
}

pub fn pretend_picture_readings(
    session: &mut LinuxSession,
    connect_x11: bool,
    capture: bool,
    front: Option<Arc<PictureFrontTest>>,
) {
    if connect_x11 {
        session.connect_x11 = true;
    }
    session.capture_reviewed = capture;
    session.picture_front_for_test = front;
}

pub async fn daemon_proof_pending(session: &LinuxSession) -> bool {
    session.daemon_proof.lock().await.is_some()
}

pub async fn linux_capability_refusal(
    session: &LinuxSession,
    capability: ComputerCapability,
) -> Option<Value> {
    session.refusal(capability).await
}

pub fn read_with(
    kind: SessionKind,
    id: &str,
    a11y_id: &str,
    permissions: PermissionLivenessReport,
) -> SessionReading {
    SessionReading {
        desktop: DesktopSession {
            id: id.into(),
            kind,
            locked: false,
            environment: Default::default(),
            accessibility: Some(AccessibilityBus {
                address: "fixture-bus".into(),
                id: a11y_id.into(),
                daemon: atspi::DaemonPeer {
                    pid: 1,
                    uid: 0,
                    generation: "first".into(),
                },
            }),
        },
        x11_connection: Some(1),
        logind: None,
        permissions,
    }
}

pub fn pretend_session_reads(session: &mut LinuxSession, read: Box<SessionReader>) {
    session.read = read;
}

pub fn wrap_session_reads(
    session: &mut LinuxSession,
    wrap: impl FnOnce(Box<SessionReader>) -> Box<SessionReader>,
) {
    let read = std::mem::replace(&mut session.read, Box::new(|| unreachable!()));
    session.read = wrap(read);
}

pub fn linux_session(require_accessibility: bool, admitted: Arc<BTreeSet<String>>) -> LinuxSession {
    LinuxSession::new(require_accessibility, admitted)
}

pub fn scripted_linux_driver(session: &Arc<LinuxSession>) -> LinuxDriver {
    session.driver()
}

pub fn driver_app_source(driver: &LinuxDriver) -> Source {
    driver.source()
}

pub fn recheck_grabbed_session(driver: &LinuxDriver) -> Result<(), &'static str> {
    let (_, _, revalidate, _) = driver.x11_seat_checks().unwrap();
    revalidate()
}

pub fn linux_admissions(session: &LinuxSession) -> &Arc<BTreeSet<String>> {
    &session.admitted
}

pub fn pretend_admitted(session: &mut LinuxSession, admissions: &[&str]) {
    Arc::make_mut(&mut session.admitted).extend(admissions.iter().map(|name| (*name).to_owned()));
}

pub fn takeover_reviewed(session: &LinuxSession) -> bool {
    session.takeover_reviewed
}

pub async fn cached_accessibility_bus(session: &LinuxSession) -> Option<atspi::Bus> {
    session.epoch.lock().await.as_ref()?.0.bus.clone()
}

pub fn observed_desktop(
    desktop: DesktopSession,
    logind: Option<session::LogindSession>,
    x11_connection: Option<u64>,
    permissions: PermissionLivenessReport,
) -> SessionReading {
    SessionReading {
        desktop,
        logind,
        x11_connection,
        permissions,
    }
}

pub fn without_accessibility(mut reading: SessionReading) -> SessionReading {
    reading.desktop.accessibility = None;
    reading
}

pub fn pretend_seat_is(
    session: &mut LinuxSession,
    front: Option<bool>,
    capture: Option<bool>,
    takeover: Option<bool>,
) {
    session.connect_x11 = true;
    if let Some(front) = front {
        session.fronting_reviewed = front;
    }
    if let Some(capture) = capture {
        session.capture_reviewed = capture;
    }
    if let Some(takeover) = takeover {
        session.takeover_reviewed = takeover;
    }
}

pub fn pretend_window_authority(session: &mut LinuxSession, proof: X11ProofForTest) {
    session.x11_proof_for_test = Some(proof);
}

pub fn pretend_daemon_image(session: &mut LinuxSession, proof: Arc<DaemonProofForTest>) {
    session.daemon_proof_for_test = Some(proof);
}

pub fn pretend_daemon_readings(session: &mut LinuxSession, readings: Arc<DaemonReadings>) {
    session.daemon_readings = Some(readings);
}

pub fn pretend_desktop_names(
    session: &mut LinuxSession,
    names: Option<fn(&semantic::Application) -> Vec<DesktopName>>,
) {
    session.desktop_names_for_test = names;
}

pub fn pretend_desktop_inventory(
    session: &mut LinuxSession,
    inventory: fn() -> Vec<semantic::Application>,
) {
    session.inventory_for_test = Some(inventory);
}

pub fn pretend_app_identity(
    session: &mut LinuxSession,
    proof: fn(u32) -> Result<VerifiedApp, IdentityRefusal>,
) {
    session.proof_for_test = Some(proof);
}

pub fn pretend_launch_discovery(session: &mut LinuxSession, discover: Arc<LaunchDiscoveryForTest>) {
    session.launch_discovery_for_test = Some(discover);
}

pub fn pretend_scope_placement(session: &mut LinuxSession, place: Arc<ScopePlacer>) {
    session.scope_for_test = Some(place);
}

pub fn pretend_atspi_timing(
    session: &mut LinuxSession,
    timing: Arc<std::sync::Mutex<WriteTimingForTest>>,
) {
    session.write_timing_for_test = Some(timing);
}

pub fn pretend_keyboard_checkpoint(
    session: &mut LinuxSession,
    checkpoint: Option<Arc<TestKeyboardCheckpoint>>,
) {
    session.keyboard_checkpoint_for_test = checkpoint;
}

pub fn track_launches(session: &mut LinuxSession, spawns: Arc<std::sync::atomic::AtomicUsize>) {
    session.launch_spawns_for_test = Some(spawns);
}

pub fn set_pointer_fronting_interval(session: &mut LinuxSession, interval: Option<u64>) {
    session.pointer_fronting_interval_ms_for_test = interval;
}

pub fn observe_native_atspi_daemon(session: &mut LinuxSession) {
    session.trace_atspi_daemon_for_test = true;
}

pub fn pretend_identity_reader(session: &mut LinuxSession, reader: Arc<IdentityReader>) {
    session.identity = Some(reader);
}
