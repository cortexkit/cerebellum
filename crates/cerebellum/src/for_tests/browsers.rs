//! Isolated access to the module paths used by browser integration tests.

use crate::*;
use cerebellum_browser::browser_choice::{BrowserSettings, BrowserTiming, PlaneInputs};

#[cfg(all(windows, windows_agent_browser_reviewed))]
pub mod windows;

pub mod tests {
    pub use super::super::browser_consent::{
        bind_identity_for_test, capture_initial_reply, capture_late, ScriptedConsent,
    };
}

pub mod held_browser {
    pub use super::super::held_browser::{
        assert_held, decode, exchange_held as exchange, fixture_service, late_key, Page,
    };
    pub mod press_key {
        pub use super::super::super::held_browser::{key, model_body, read_control_at};
    }
}

pub mod isolated_grants_tests {
    pub use crate::isolated_grants_tests::{
        accept_site, approve_site, approve_website, ChromeReceipt,
    };
}

pub mod computer_grants_wire_tests {
    pub use super::super::browser_consent::drain_call;
}

pub mod private_content_marks_tests {
    pub async fn query(planes: &crate::Planes, scope: &str) -> serde_json::Value {
        super::require_browser_planes(planes);
        super::super::browser_marks::query(planes, scope).await
    }
}

pub mod permissions {
    pub async fn operator_revoke_response(planes: &crate::Planes, id: &str) -> serde_json::Value {
        super::require_browser_planes(planes);
        crate::for_tests::browser_permissions::operator_revoke_response(planes, id).await
    }

    pub async fn revoke_without_device_check(
        planes: &crate::Planes,
        id: &str,
        requested_at_ms: Option<u64>,
    ) -> Result<(crate::permission_revoke::RevokeOutcome, bool), crate::permission_revoke::StoreError>
    {
        super::require_browser_planes(planes);
        crate::permissions::revoke_without_device_check(planes, id, requested_at_ms).await
    }
}

pub mod released_admission {
    pub fn worker_stamp() -> subc_protocol::scope::ScopeStamp {
        crate::agent_data::test_fixture::worker_stamp()
    }

    pub fn bind_worker(planes: &crate::Planes, channel: u16, epoch: u32) {
        super::require_browser_planes(planes);
        planes
            .routes
            .insert(channel, epoch, crate::agent_data::test_fixture::worker());
    }

    pub fn worker_head() -> serde_json::Value {
        crate::agent_data::test_fixture::worker_head()
    }

    pub async fn release_fixture_agent(planes: &crate::Planes) {
        super::require_browser_planes(planes);
        crate::agent_data::test_fixture::release_fixture_agent(planes).await;
    }
}

pub mod turn_stop_vectors {
    pub use crate::turn_stop_vectors::{cancel, check};
}

pub fn short_test_browser_config() -> BrowserConfig {
    Planes::short_test_browser_config()
}

pub fn isolated_test_planes(health: &Arc<HealthState>) -> Planes {
    browser_planes(Arc::clone(health), Some(short_test_browser_config()))
        .with_synthetic_browser_dispatch()
}

pub fn browser_planes(health: Arc<HealthState>, config: Option<BrowserConfig>) -> Planes {
    let settings = config.map_or_else(BrowserSettings::default, |config| BrowserSettings {
        timing: BrowserTiming::from_config(&config),
        choice: browser_choice::BrowserChoice::Explicit(BrowserSurface::Available(config)),
    });
    construct_browser_planes(health, PlaneInputs::new(settings, false))
}

pub fn construct_browser_planes(health: Arc<HealthState>, mut input: PlaneInputs) -> Planes {
    cerebellum_browser::for_tests::block_native_launch(&mut input);
    mark_browser_planes(Planes::with_browser_state_impl(
        health,
        JournalPersistence::Isolated,
        None,
        None,
        input,
    ))
}

/// Hosted Chrome checks exercise the native launcher, but still keep the
/// module's journal, grants, and browser profiles away from the person's home.
#[cfg(any(target_os = "linux", all(windows, windows_agent_browser_reviewed)))]
pub fn hosted_browser_planes(health: Arc<HealthState>, input: PlaneInputs) -> Planes {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    mark_browser_planes(Planes::with_browser_state_impl(
        health,
        JournalPersistence::Isolated,
        None,
        None,
        input,
    ))
}

fn mark_browser_planes(planes: Planes) -> Planes {
    #[cfg(module_fixtures)]
    let planes = Planes {
        browser_fixture: true,
        ..planes
    };
    planes
}

pub(super) fn require_browser_planes(planes: &Planes) {
    // The library tests share these helpers with older isolated constructors.
    // A standalone integration program must supply planes marked as fixtures.
    #[cfg(all(module_fixtures, not(test)))]
    assert!(
        planes.browser_fixture,
        "browser fixture access needs isolated browser planes"
    );
    #[cfg(any(test, not(module_fixtures)))]
    let _ = planes;
}

pub struct BrowserTestRoutes<'a>(&'a RouteBindings);

impl BrowserTestRoutes<'_> {
    pub(super) fn for_ability_fixture(routes: &RouteBindings) -> BrowserTestRoutes<'_> {
        BrowserTestRoutes(routes)
    }

    pub fn get(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        self.0.get(channel, epoch)
    }

    pub fn insert(&self, channel: u16, epoch: u32, facts: AcceptedBindFacts) {
        self.0.insert(channel, epoch, facts);
    }

    #[cfg(all(windows, windows_agent_browser_reviewed))]
    pub fn insert_for_test(&self, channel: u16, epoch: u32, facts: AcceptedBindFacts) {
        self.0.insert_for_test(channel, epoch, facts);
    }

    pub fn remove(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        self.0.remove(channel, epoch)
    }

    pub fn bind_sequence(&self, channel: u16, epoch: u32) -> Option<u64> {
        self.0.bind_sequence(channel, epoch)
    }

    pub fn accepted_bind_for_test(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        self.0.accepted_bind_for_test(channel, epoch)
    }
}

pub struct BrowserTestCancellations<'a>(&'a RequestCancellations);

impl BrowserTestCancellations<'_> {
    pub fn get(&self, key: (u16, u32, u64)) -> Option<CancelHandle> {
        self.0.get(key)
    }

    pub fn register(&self, key: (u16, u32, u64)) -> RegisteredBrowserCall {
        RegisteredBrowserCall(self.0.register(key))
    }
}

pub struct RegisteredBrowserCall(RequestCancellationGuard);

impl RegisteredBrowserCall {
    pub fn handle(&self) -> &CancelHandle {
        self.0.handle()
    }
}

pub trait BrowserTestPlanes {
    fn test_routes(&self) -> BrowserTestRoutes<'_>;
    fn reset_test_routes(&mut self);
    fn test_cancellations(&self) -> BrowserTestCancellations<'_>;
    fn test_consent(&self) -> &Arc<cingulate_client::desk::ConsentDesk>;
    fn set_test_consent(&mut self, desk: Arc<cingulate_client::desk::ConsentDesk>);
    fn test_scopes(&self) -> &Arc<scope_watch::ScopeRevocation>;
    fn set_test_scopes(&mut self, scopes: Arc<scope_watch::ScopeRevocation>);
    fn test_grants(&self) -> &Arc<agent_grants::AgentGrants>;
    fn test_websites(&self) -> &website_grants::Websites;
    fn test_calls(&self) -> &Arc<journal::call_records::CallRecords>;
    fn test_activity(&self) -> &cerebellum_core::activity::ActivityLog;
    fn test_approvals(&self) -> &Arc<std::sync::RwLock<computer_grants::ApprovalSettings>>;
    fn test_health(&self) -> &Arc<HealthState>;
    fn test_signed_in(&self) -> &Arc<browser_signed_in::SignedInDomains>;
    fn test_user_browser_cards(&self) -> &Arc<user_browser::SiteCardHolders>;
    fn test_chrome_services<'a>(
        &'a self,
        cancellation: &'a user_browser::RequestCancel<'a>,
    ) -> user_browser::Services<'a>;
    fn set_test_activity(&mut self, log: cerebellum_core::activity::ActivityLog);
    fn set_test_management(&mut self, management: ManagementPlane);
    fn test_browser_choice(&self) -> browser_choice::BrowserChoice;
    fn test_runtime_browser(&self) -> Option<BrowserSurface>;
    fn test_browser_recovery(&self, project: &str) -> Result<(), launch_recovery::ClearRefusal>;
}

impl BrowserTestPlanes for Planes {
    fn test_routes(&self) -> BrowserTestRoutes<'_> {
        require_browser_planes(self);
        BrowserTestRoutes(&self.routes)
    }

    fn reset_test_routes(&mut self) {
        require_browser_planes(self);
        self.routes = Arc::default();
    }

    fn test_cancellations(&self) -> BrowserTestCancellations<'_> {
        require_browser_planes(self);
        BrowserTestCancellations(&self.cancellations)
    }

    fn test_consent(&self) -> &Arc<cingulate_client::desk::ConsentDesk> {
        require_browser_planes(self);
        &self.consent
    }

    fn set_test_consent(&mut self, desk: Arc<cingulate_client::desk::ConsentDesk>) {
        require_browser_planes(self);
        self.consent = desk;
    }

    fn test_scopes(&self) -> &Arc<scope_watch::ScopeRevocation> {
        require_browser_planes(self);
        &self.scopes
    }

    fn set_test_scopes(&mut self, scopes: Arc<scope_watch::ScopeRevocation>) {
        require_browser_planes(self);
        self.scopes = scopes;
    }

    fn test_grants(&self) -> &Arc<agent_grants::AgentGrants> {
        require_browser_planes(self);
        self.management.agent_grants()
    }

    fn test_websites(&self) -> &website_grants::Websites {
        require_browser_planes(self);
        &self.management.websites
    }

    fn test_calls(&self) -> &Arc<journal::call_records::CallRecords> {
        require_browser_planes(self);
        &self.calls
    }

    fn test_activity(&self) -> &cerebellum_core::activity::ActivityLog {
        require_browser_planes(self);
        &self.activity
    }

    fn test_approvals(&self) -> &Arc<std::sync::RwLock<computer_grants::ApprovalSettings>> {
        require_browser_planes(self);
        &self.approvals
    }

    fn test_health(&self) -> &Arc<HealthState> {
        require_browser_planes(self);
        &self.health
    }

    fn test_signed_in(&self) -> &Arc<browser_signed_in::SignedInDomains> {
        require_browser_planes(self);
        &self.signed_in
    }

    fn test_user_browser_cards(&self) -> &Arc<user_browser::SiteCardHolders> {
        require_browser_planes(self);
        &self.user_browser_cards
    }

    fn test_chrome_services<'a>(
        &'a self,
        cancellation: &'a user_browser::RequestCancel<'a>,
    ) -> user_browser::Services<'a> {
        require_browser_planes(self);
        self.chrome_services(cancellation)
    }

    fn set_test_activity(&mut self, log: cerebellum_core::activity::ActivityLog) {
        require_browser_planes(self);
        self.activity = log;
    }

    fn set_test_management(&mut self, management: ManagementPlane) {
        require_browser_planes(self);
        self.management = Arc::new(management);
    }

    fn test_browser_choice(&self) -> browser_choice::BrowserChoice {
        require_browser_planes(self);
        self.browser_choice.clone()
    }

    fn test_runtime_browser(&self) -> Option<BrowserSurface> {
        require_browser_planes(self);
        self.runtime_browser.clone()
    }

    fn test_browser_recovery(&self, project: &str) -> Result<(), launch_recovery::ClearRefusal> {
        require_browser_planes(self);
        self.management
            .profiles
            .launch_recovery_registry()
            .preview(project, None)
            .map(drop)
    }
}

pub async fn handle_route_request(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    require_browser_planes(planes);
    crate::handle_route_request(frame, writer, planes).await
}

pub async fn handle_frame(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<bool, ModuleError> {
    require_browser_planes(planes);
    crate::handle_frame(frame, writer, planes).await
}

pub mod browser_queue {
    pub use crate::browser_queue::{scope, take_texts_read, QueueRefusal};

    pub struct QueuePlace {
        _lane: crate::browser_queue::BrowserLane,
    }

    pub async fn enter(
        frame: &crate::Frame,
        planes: &crate::Planes,
    ) -> Result<Option<QueuePlace>, QueueRefusal> {
        super::require_browser_planes(planes);
        crate::browser_queue::enter(frame, planes)
            .await
            .map(|place| place.map(|lane| QueuePlace { _lane: lane }))
    }

    pub fn arrive(
        frame: &crate::Frame,
        planes: &crate::Planes,
    ) -> Option<crate::browser_queue::Arrival> {
        super::require_browser_planes(planes);
        crate::browser_queue::arrive(frame, planes)
    }
}

pub mod tool_result {
    pub use crate::tool_result::{encode, model_view_problems};
}

pub mod browser_startup {
    pub use crate::browser_startup::{additional_result_schemas, MODULE_RESULT_SCHEMAS};

    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    pub fn publish_startup_with(
        planes: &crate::Planes,
        timing: super::BrowserTiming,
        real_module: bool,
        open: impl FnOnce(
            crate::BrowserConfig,
            crate::JournalPersistence,
            &crate::launch_recovery::LaunchRecoveryRegistry,
        ),
    ) {
        super::require_browser_planes(planes);
        crate::browser_startup::publish_startup_with(planes, timing, real_module, open);
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    pub async fn open_launch_recovery_clear(
        planes: &crate::Planes,
        project: &str,
        target: Option<u64>,
        disclose: bool,
    ) -> (serde_json::Value, Option<()>) {
        super::require_browser_planes(planes);
        let (reply, question) = planes
            .management
            .profiles
            .open_launch_recovery_clear(project, target, disclose)
            .await;
        (reply, question.map(drop))
    }
}

pub mod tool_provider {
    pub use crate::tool_provider::browser_tools;
}

pub mod settings {
    pub use crate::computer_grants::ApprovalSettings;
    pub use crate::settings::{config_declaration, config_review};
    use subc_client_rs::config::ConfigView;

    pub fn browser_settings(view: &ConfigView) -> Result<super::BrowserSettings, String> {
        crate::settings::StartupSettings::from_view(view).map(|settings| settings.browser)
    }

    pub fn approval_settings(view: &ConfigView) -> Result<ApprovalSettings, String> {
        crate::settings::config_apply(view).map(|settings| settings.approvals)
    }
}

pub mod permission_scope_dispatch {
    pub mod test_support {
        pub use crate::permission_scope_dispatch::test_support::{describe, live_head};
    }
}

pub mod module_runtime {
    pub mod revokes {
        pub mod test_feed {
            pub use crate::module_runtime::revokes::test_feed::{offline, recovering};
        }
    }
}

pub mod deleted_fonso {
    pub async fn remove_for_test(planes: &crate::Planes, agent: &str) {
        super::require_browser_planes(planes);
        crate::deleted_fonso::remove_for_test(planes, agent).await;
    }
}

pub mod codemode {
    pub fn user_browser_route(
        planes: &crate::Planes,
        channel: u16,
        epoch: u32,
    ) -> Result<crate::user_browser_bridge::Route, impl std::fmt::Debug> {
        super::require_browser_planes(planes);
        crate::codemode::user_browser_route(planes, channel, epoch)
    }
}

pub const REVIEWED_BROWSER_DEFINITION_SHA256: &str =
    crate::flat_tools::REVIEWED_BROWSER_DEFINITION_SHA256;

pub use crate::egress::StoredTestBarrier;

pub fn script_stored_reply_barrier(planes: &Planes, barrier: Option<StoredTestBarrier>) {
    require_browser_planes(planes);
    *planes.egress_deadlines.stored_test_barrier.lock().unwrap() = barrier;
}

pub async fn resolve_test_picture(
    planes: &Planes,
    handle: &str,
    scope: scope_watch::ScopeKey,
) -> bool {
    require_browser_planes(planes);
    let requested = crate::broker_scopes::Requested {
        scope,
        parent: None,
    };
    planes
        .image_handles
        .resolve_live(handle, &requested, &planes.scopes, None)
        .await
        .is_some()
}

pub async fn resume_scripted_open_grant(planes: &Planes, args: &Value) -> Value {
    require_browser_planes(planes);
    let facts = planes.routes.get(1, 1).unwrap();
    let registration = planes.cancellations.register((1, 1, 90));
    let (writer, _replies) = mpsc::channel(1);
    let cancellation = |request| planes.cancellations.get(request);
    let reply = crate::browser_held::with_context(
        Some(crate::browser_held::resume_context_for_test()),
        crate::user_browser::serve(
            &planes.chrome_services(&cancellation),
            &facts,
            &writer,
            (1, 1, 90),
            crate::user_browser_bridge::Route {
                channel: 1,
                epoch: 1,
            },
            "open_grant",
            args,
        ),
    )
    .await;
    drop(registration);
    reply
}

/// Overlay a reply from an actual page read onto a simulated settled continuation.
/// The retained page proof stays in the journal path that consumes it.
pub fn settle_scripted_page_reply(planes: &Planes, key: &str, origin: &str, channel: u16) {
    use journal::call_records::{DispatchEvidence, HandoffEnding, Lookup};
    require_browser_planes(planes);
    let calls = &planes.calls;
    let carrier = "reserved:basal";
    let Lookup::Own(snapshot) = calls.lookup(carrier, key) else {
        panic!("the keyed snapshot has no record");
    };
    let retained = snapshot.reply.unwrap();
    let proof = retained
        .page_proof()
        .expect("the page read used page grants");
    let now = wall_clock_ms();
    calls
        .hold_handoff(carrier, key, key, snapshot.scope.unwrap(), origin, now)
        .unwrap();
    calls
        .finish_handoff(carrier, key, HandoffEnding::Unknown, now)
        .unwrap();
    calls
        .finish_browser_request(
            carrier,
            key,
            retained.readdressed(1, channel, 1, 1),
            DispatchEvidence::default(),
            grant_enforcement::reply_release::Release::Page(proof),
            now,
        )
        .unwrap();
}

pub fn install_test_bind(planes: &Planes, frame: &Frame) {
    require_browser_planes(planes);
    crate::install_test_bind(&planes.routes, frame);
}

pub use crate::wall_clock_ms_for_test as wall_clock_ms;
pub use cerebellum_browser::browser_choice;
pub use cerebellum_browser::browser_config::browser_build_admits;
pub use cerebellum_browser::for_tests::ConstructionHooks;
pub use subc_protocol::Priority;

pub use super::browser_consent::detach_saved_website_offer;
pub use crate::for_tests::with_process_gauges;

pub async fn send_browser_hello(
    writer: &mpsc::Sender<Frame>,
    fixture: BrowserSurface,
    production: bool,
) -> Result<(), ModuleError> {
    crate::send_hello(
        writer,
        &ModuleConfig {
            connection_file_path: Default::default(),
            module_id: DEFAULT_MODULE_ID.into(),
            health: HealthConfig::default(),
            agent_cursor: false,
            browser: BrowserSettings {
                choice: browser_choice::BrowserChoice::Explicit(fixture),
                ..BrowserSettings::default()
            },
        },
        production,
        false,
    )
    .await
}

#[cfg(unix)]
pub async fn serve_test_connection<R, W>(
    read: &mut R,
    write: W,
    planes: Planes,
) -> Result<(), ModuleError>
where
    R: AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    require_browser_planes(&planes);
    let config = ModuleConfig {
        connection_file_path: Default::default(),
        module_id: DEFAULT_MODULE_ID.into(),
        health: HealthConfig::default(),
        agent_cursor: false,
        browser: BrowserSettings::default(),
    };
    serve_until_disconnect(read, write, &config, planes, None, None).await
}

pub async fn handle_browser_control(
    name: &str,
    arguments: &Value,
    facts: &AcceptedBindFacts,
    planes: &Planes,
) -> Value {
    require_browser_planes(planes);
    crate::tool_dispatch::handle_browser_control(name, arguments, facts, planes).await
}

pub mod terminal_arbiter {
    use super::*;

    pub use crate::HeldState;

    /// The browser-extension test double can stop the call between plans and
    /// read dispatch evidence without being able to arm or commit a witness.
    #[derive(Clone)]
    pub struct BrowserTerminal(Arc<TerminalArbiter>);

    impl BrowserTerminal {
        pub fn stop(&self, cause: crate::TerminalCause) -> bool {
            self.0.stop(cause)
        }

        pub fn gate_dispatched(&self) -> bool {
            self.0
                .gate_dispatched
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        pub fn witness_committed(&self) -> bool {
            self.0.witness.committed()
        }

        pub fn possibly_dispatched(&self) -> bool {
            self.0.state.lock().unwrap().possibly_dispatched
        }
    }

    pub fn start_arbitrated_route(
        planes: &Arc<Planes>,
        frame: Frame,
        limit: Duration,
        observe_before_start: impl FnOnce(BrowserTerminal),
    ) -> (mpsc::Receiver<Frame>, tokio::task::JoinHandle<()>) {
        require_browser_planes(planes);
        let terminal = Arc::new(TerminalArbiter::new(frame.clone()));
        observe_before_start(BrowserTerminal(Arc::clone(&terminal)));
        let key = (frame.header.channel, frame.header.epoch, frame.header.corr);
        let cancellation = planes.cancellations.register(key);
        cancellation.bind_call(&terminal);
        let (writer, replies) = mpsc::channel(16);
        let (proxy, outgoing) = mpsc::channel(16);
        let arrival = crate::browser_queue::arrive(&frame, planes);
        let guard = Arc::new(planes.health.enter_request());
        let now = tokio::time::Instant::now();
        let worker_planes = Arc::clone(planes);
        let task = tokio::spawn(crate::terminal_arbiter::run_arbitrated_route(
            Box::pin(async move {
                crate::browser_queue::scope(
                    arrival,
                    crate::handle_route_request(frame, &proxy, &worker_planes),
                )
                .await
            }),
            outgoing,
            writer,
            (**planes).clone(),
            cancellation,
            guard,
            terminal,
            now + limit,
            now + Duration::from_millis(crate::budgets::BROWSER_REPLY_MAX_MS),
        ));
        (replies, task)
    }
}

pub fn start_consent_drain(planes: &Planes) {
    require_browser_planes(planes);
    planes.drain_signal.send_replace(true);
}

pub fn observed_approval_settings(planes: &Planes) -> computer_grants::ApprovalSettings {
    require_browser_planes(planes);
    planes.approval_settings()
}

/// Park replay delivery on the fixture's restore, then report that it ran.
pub fn script_replay_restore(
    planes: &mut Planes,
    obligation: impl Fn() -> computer_capability::restore::RestoreObligation + Send + Sync + 'static,
    before_restore: impl Fn() + Send + Sync + 'static,
) -> Arc<std::sync::atomic::AtomicUsize> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    require_browser_planes(planes);
    let restores = Arc::new(AtomicUsize::new(0));
    let restored = Arc::clone(&restores);
    let before_restore = Arc::new(before_restore);
    planes.route_test_handler = Some(Arc::new(move || {
        let terminal = TerminalArbiter::current().unwrap();
        let cell = terminal.register_restore(obligation()).unwrap();
        assert!(cell.begin_front_attempt(0));
        cell.front_confirmed();
        cell.front_attempt_returned();
        let before_restore = Arc::clone(&before_restore);
        let restored = Arc::clone(&restored);
        // The route runs this only after it has chosen the stored reply.
        terminal.set_release(async move {
            before_restore();
            assert_eq!(
                cell.decide().restore,
                computer::dispatch::RestoreStatus::Restored
            );
            restored.fetch_add(1, Ordering::Relaxed);
            HeldState::NoneHeld
        });
        Box::pin(async {})
    }));
    restores
}

pub async fn revoke_scope(planes: &Planes, conversations: &std::collections::BTreeSet<String>) {
    require_browser_planes(planes);
    crate::revoke_scope(planes, conversations).await;
}

pub fn watch_retained_consent_scopes(planes: &Planes, writer: &mpsc::Sender<Frame>) {
    require_browser_planes(planes);
    crate::watch_retained_consent_scopes(planes, writer);
}
