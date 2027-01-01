use super::{app_use::LiveAppUse, fronting::FrontingLock, preview::PreviewPlane, *};
use cerebellum_computer::platform::ProcessGrant;

#[cfg(any(target_os = "macos", windows))]
pub fn with_substitute_desktop(
    plane: RunningComputerPlane,
    source: Arc<dyn AppStateSource>,
    locked: Option<bool>,
) -> RunningComputerPlane {
    #[cfg(target_os = "macos")]
    let plane = ComputerPlane {
        substitute_desktop_for_test: true,
        ..plane
    };
    plane
        .with_app_state_source(source)
        .with_session_lock_for_test(locked)
}

#[cfg(target_os = "macos")]
pub fn has_substitute_desktop(plane: &RunningComputerPlane) -> bool {
    plane.substitute_desktop_for_test
}

#[cfg(target_os = "macos")]
pub fn assert_not_native_desktop(desktop_fixture: bool) {
    assert!(
        !desktop_fixture,
        "a desktop fixture tried to use the native desktop"
    );
}

#[cfg(target_os = "macos")]
pub fn assert_substitute_desktop(desktop_fixture: bool, plane: &RunningComputerPlane) {
    assert_not_native_desktop(desktop_fixture && !has_substitute_desktop(plane));
}

/// Scripted readings for a plane used by a wire test.
pub trait ComputerPlaneFixture: Sized {
    fn with_app_use(self, live: LiveAppUse) -> Self;
    fn with_fronting_lock(self, lock: FrontingLock) -> Self;
    fn with_preview(self, preview: PreviewPlane) -> Self;
    #[cfg(any(target_os = "macos", windows))]
    fn with_session_lock_for_test(self, state: Option<bool>) -> Self;
    #[cfg(any(target_os = "macos", windows))]
    fn with_session_locks_for_test(self, states: Vec<Option<bool>>) -> Self;
    #[cfg(windows)]
    fn with_wire_dispatch_for_test(self) -> Self;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn with_measured_pointer_recovery_for_test(self) -> Self;
    fn finish_reply(
        &self,
        capability: ComputerCapability,
        reply: Value,
    ) -> Result<Value, CapabilityResultValidationError>;
}

impl<B, D> ComputerPlaneFixture for ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    fn with_app_use(self, live: LiveAppUse) -> Self {
        self.with_app_use(live)
    }

    fn with_fronting_lock(self, lock: FrontingLock) -> Self {
        self.with_fronting_lock(lock)
    }

    fn with_preview(self, preview: PreviewPlane) -> Self {
        self.with_preview(preview)
    }

    #[cfg(any(target_os = "macos", windows))]
    fn with_session_lock_for_test(self, state: Option<bool>) -> Self {
        self.with_session_lock_for_test(state)
    }

    #[cfg(any(target_os = "macos", windows))]
    fn with_session_locks_for_test(self, states: Vec<Option<bool>>) -> Self {
        self.with_session_locks_for_test(states)
    }

    #[cfg(windows)]
    fn with_wire_dispatch_for_test(self) -> Self {
        self.with_wire_dispatch_for_test()
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn with_measured_pointer_recovery_for_test(self) -> Self {
        self.with_measured_pointer_recovery_for_test()
    }

    fn finish_reply(
        &self,
        capability: ComputerCapability,
        reply: Value,
    ) -> Result<Value, CapabilityResultValidationError> {
        self.finish_reply(capability, reply)
    }
}

/// The read behind `computer.read_state`, without the queue before it.
#[cfg(ability_package_host_reviewed)]
pub async fn read_state_unqueued<B, D, C>(
    plane: &ComputerPlane<B, D>,
    arguments: &Value,
    context: ServeContext<'_, C>,
    make_backend: impl FnOnce(&ProcessGrant) -> B,
) -> Value
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
    C: MonotonicClock,
{
    plane
        .serve_read_state(arguments, context, make_backend)
        .await
}

pub fn app_use_on_plane<B, D>(plane: &ComputerPlane<B, D>) -> &LiveAppUse {
    &plane.app_use
}

pub fn app_use_seen<B, D>(
    plane: &ComputerPlane<B, D>,
) -> Vec<Option<cerebellum_core::config::AppUse>> {
    plane.app_use_seen_for_test.lock().unwrap().clone()
}

pub fn held_input_for<B, D>(plane: &ComputerPlane<B, D>) -> &Arc<held_input::HeldInput> {
    &plane.held_input
}

pub fn serializer_for<B, D>(plane: &ComputerPlane<B, D>) -> &serialize::Serializer {
    &plane.serializer
}

pub fn withholding_detail(stage: image_withholding::ImageWithholding) -> Value {
    stage.detail()
}

#[cfg(windows)]
pub fn wire_dispatch_is_scripted<B, D>(plane: &ComputerPlane<B, D>) -> bool {
    plane.wire_dispatch_for_test
}

#[cfg(windows)]
pub fn takeover_pointer_fronting_is_admitted<B, D>(plane: &ComputerPlane<B, D>) -> bool {
    plane.takeover_pointer_fronting_admitted
}

#[cfg(windows)]
pub fn pretend_windows_background_restore_is_admitted<B, D>(
    plane: &mut ComputerPlane<B, D>,
    admitted: bool,
) {
    plane.windows_background_restore_admitted = admitted;
}

#[cfg(windows)]
pub fn make_scripted_driver<B, D>(
    plane: &mut ComputerPlane<B, D>,
    make: impl Fn() -> D + Send + Sync + 'static,
) {
    plane.make_synthetic_driver = Arc::new(make);
}

#[cfg(windows)]
pub fn read_native_app_state<B, D>(
    plane: &ComputerPlane<B, D>,
    grant: &ProcessGrant,
    bounds: cerebellum_computer::app_state::source::ReadBounds,
) -> Result<
    cerebellum_computer::app_state::source::RawAppState,
    cerebellum_computer::app_state::source::AppStateReadError,
> {
    plane.app_state_source.read_app_state(grant, bounds)
}

pub fn worker_registry<B, D>(plane: &ComputerPlane<B, D>) -> &Arc<quarantine::ExecutionQuarantine> {
    &plane.serializer.quarantine
}

pub fn log_desktop_activity<B, D>(plane: &mut ComputerPlane<B, D>, log: ActivityLog) {
    plane.activity = log;
}

pub fn pretend_pointer_recovery_measured<B, D>(plane: &mut ComputerPlane<B, D>, measured: bool) {
    plane.down_gesture_recovery_measured = measured;
}

pub fn executable_reader<B, D>(plane: &ComputerPlane<B, D>) -> &ExecutableReader {
    &plane.process_executable
}

pub fn pretend_process_executable<B, D>(plane: &mut ComputerPlane<B, D>, reader: ExecutableReader) {
    plane.process_executable = reader;
}

pub fn app_state_source<B, D>(plane: &ComputerPlane<B, D>) -> &Arc<dyn AppStateSource> {
    &plane.app_state_source
}

pub fn pretend_app_state<B, D>(plane: &mut ComputerPlane<B, D>, source: Arc<dyn AppStateSource>) {
    plane.app_state_source = source;
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn queued_positions(serializer: &serialize::Serializer, count: usize) -> bool {
    serializer.has_positions(count)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn entered_positions(
    serializer: &serialize::Serializer,
) -> Vec<cerebellum_core::journal::ComputerOrderRecord> {
    serializer.entries()
}

pub fn serializer_permits(
    serializer: &serialize::Serializer,
) -> &cerebellum_core::blocking_permits::PermitPool {
    &serializer.permits
}

pub fn fronting_lock_for<B, D>(plane: &ComputerPlane<B, D>) -> &fronting::FrontingLock {
    &plane.fronting_lock
}

pub fn isolate_fronting_lock<B, D>(plane: &mut ComputerPlane<B, D>) {
    plane.fronting_lock = FrontingLock::isolated();
}

#[cfg(target_os = "linux")]
pub fn linux_session_for<B, D>(plane: &ComputerPlane<B, D>) -> Option<&Arc<linux::LinuxSession>> {
    plane.linux_session.as_ref()
}

#[cfg(target_os = "linux")]
pub fn with_scripted_linux_session<B, D>(
    mut plane: ComputerPlane<B, D>,
    session: Arc<linux::LinuxSession>,
) -> ComputerPlane<B, D> {
    plane.linux_session = Some(session);
    plane
}

pub fn preview_for<B, D>(plane: &ComputerPlane<B, D>) -> &preview::PreviewPlane {
    &plane.preview
}

pub async fn serve_open_app<B, D, C>(
    plane: &ComputerPlane<B, D>,
    arguments: &Value,
    context: ServeContext<'_, C>,
) -> Value
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
    C: MonotonicClock,
{
    plane.serve_open_app(arguments, context).await
}

pub fn uses_linux_semantics<B, D>(plane: &ComputerPlane<B, D>) -> bool
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    plane.uses_linux_semantics()
}

pub async fn resolve_target_name<B, D>(
    plane: &ComputerPlane<B, D>,
    target: &str,
) -> Result<String, Value>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    plane.resolve_target_name(target).await
}

pub async fn read_window_image<B, D>(
    plane: &ComputerPlane<B, D>,
    grant: &ProcessGrant,
    witness: &cerebellum_core::dispatch_witness::DispatchWitness,
    backend: Option<read_state::ReadBackend<B>>,
    plan: read_image::ImageReadPlan,
) -> Result<
    (
        Option<cerebellum_computer::app_state::image::ReleasedImage>,
        Option<(
            cerebellum_computer::app_state::image::ImageUnavailable,
            Option<Value>,
            Option<&'static str>,
        )>,
        Option<cerebellum_computer::app_state::image::ImageFronting>,
        Option<fronting::Fronting>,
    ),
    cerebellum_computer::app_state::image::ImageUnavailable,
>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    plane.read_window_image(grant, witness, backend, plan).await
}

pub fn pretend_screen_lock_reads<B, D>(
    plane: &mut ComputerPlane<B, D>,
    lock: screen_lock::LockReader,
) {
    plane.session_lock_for_test = Some(lock);
}

pub fn scripted_screen_watch(lock: screen_lock::LockReader) -> screen_lock::ScreenWatch {
    screen_lock::ScreenWatch::new(lock)
}

pub fn launch_history_for<B, D>(
    plane: &ComputerPlane<B, D>,
) -> &crate::open_app_history::LaunchHistory {
    &plane.launch_history
}

pub fn pretend_permission_readings<B, D>(
    plane: &mut ComputerPlane<B, D>,
    permissions: permissions::CallPermissions,
) {
    plane.permissions = permissions;
}

#[cfg(windows)]
pub fn pretend_windows_app_state<B, D>(
    plane: &mut ComputerPlane<B, D>,
    source: Option<cerebellum_computer::platform::windows::app_state::WindowsAppStateSource>,
) {
    plane.windows_app_state_for_test = source;
}

#[cfg(windows)]
pub fn pretend_windows_driver<B, D>(
    plane: &mut ComputerPlane<B, D>,
    driver: Arc<dyn Fn() -> D + Send + Sync>,
) {
    plane.make_synthetic_driver = driver;
}
