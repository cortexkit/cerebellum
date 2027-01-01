//! The long-lived module planes and how their shared state is assembled.

use super::*;
use crate::browser_choice::{
    BrowserChoice, BrowserSettings, BrowserTiming, PlaneInputs, SessionInputs,
};
use cerebellum_core::activity::ActivityLog;

pub(crate) fn assemble_fleet(
    data_home: Option<&std::path::Path>,
    machine: Option<String>,
    mac_exclusion: impl FnOnce() -> Box<dyn cerebellum_core::backup_exclusion::BackupExclusion>,
) -> crate::fleet_permissions::Fleet {
    crate::fleet_permissions::Fleet::production(
        data_home,
        machine,
        cfg!(target_os = "macos").then(mac_exclusion),
        crate::restored::waits,
    )
}

#[test]
fn module_assembly_requires_backup_exclusion_for_the_mark_only_on_macos() {
    use cerebellum_core::backup_exclusion::{BackupExclusion, ToolError};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    struct Fails;
    impl BackupExclusion for Fails {
        fn tool_name(&self) -> &'static str {
            "fixture"
        }
        fn add_exclusion(&self, _: &Path) -> Result<(), ToolError> {
            ATTEMPTS.fetch_add(1, Ordering::SeqCst);
            Err(ToolError::Failed)
        }
        fn is_excluded(&self, _: &Path) -> Result<bool, ToolError> {
            Err(ToolError::Failed)
        }
    }

    let scratch = cortexkit_test_support::ScratchDir::new("fleet-assembly");
    let fleet = assemble_fleet(Some(scratch.path()), Some("machine".into()), || {
        Box::new(Fails)
    });
    crate::fleet_permissions::tests::check_assembled_mark(&fleet, &ATTEMPTS);
}

#[cfg(any(test, module_fixtures))]
pub type RouteTestHandler =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;

/// The long-lived state a running module serves requests from.
///
/// Bundled rather than passed separately because these travel together
/// everywhere: the loop, the frame dispatcher, and each surface's handler all
/// need the same set, and threading them one by one meant every new one touched
/// every signature in the chain.
/// A caller cannot replace the clock while existing grants still use it.
///
/// ```compile_fail,E0616
/// fn replace_clock(planes: &mut cerebellum::Planes, other: &cerebellum::Planes) {
///     planes.lease_clock = other.lease_clock.clone();
/// }
/// ```
pub struct Planes {
    pub(super) agent_data: Arc<agent_data::Participant>,
    pub(super) catalog: Option<Arc<ability_catalog::Consumer>>,
    pub(super) deleted_fonsos: Arc<deleted_fonso::Ended>,
    pub(super) permission_setup: Arc<permission_setup::Signals>,
    #[cfg(any(target_os = "macos", test))]
    pub(super) permission_requests: Option<Arc<management_dispatch::permission_request::Tasks>>,
    #[cfg(any(test, module_fixtures, mail_source_reviewed))]
    pub(super) mail_address: Option<Arc<mail_address::MailWorker>>,
    #[cfg(any(test, module_fixtures, mail_source_reviewed))]
    pub(crate) assigned_mail: Option<mail_address::source::tool::Config>,
    #[cfg(any(test, module_fixtures, mail_source_reviewed))]
    pub(super) mail_source: Arc<management_dispatch::mail_source::Connection>,
    #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
    pub(super) permission_notices: Arc<permission_notice::PermissionNotices>,
    #[cfg(any(test, module_fixtures))]
    pub(super) route_test_handler: Option<RouteTestHandler>,
    /// A cursor coordinator for the frame loop's end signals, on every
    /// platform, without building a computer plane.
    #[cfg(any(test, module_fixtures))]
    pub(super) cursor_for_test: Option<computer_capability::cursor::Coordinator>,
    /// Explicit frame-loop fixture injection. Ordinary tests retain the native
    /// plane and driver, rather than changing the platform for the whole suite.
    #[cfg(all(any(test, module_fixtures), target_os = "macos"))]
    pub(super) computer_for_test: Option<Arc<computer_capability::ScriptedComputerPlane>>,
    #[cfg(module_fixtures)]
    pub(super) desktop_fixture: bool,
    #[cfg(module_fixtures)]
    pub(super) browser_fixture: bool,
    pub health: Arc<HealthState>,
    /// What the Fonsos did, to find faults. No action waits for it or is refused
    /// because of it.
    pub(crate) activity: cerebellum_core::activity::ActivityLog,
    pub(super) private_content: Arc<private_content::PrivateContent>,
    /// Screenshot bytes a codemode program may hand to the model-call broker by handle.
    pub(super) image_handles: Arc<image_handles::ImageHandles>,
    pub(super) signed_in: Arc<browser_signed_in::SignedInDomains>,
    pub(super) cancellations: RequestCancellations,
    pub(super) operator_confirm: Arc<crate::agent_grants::app_use_approval::operator_confirm::Wire>,
    pub(super) run_calls: codemode::RunCalls,
    pub(super) browser_resumes: Arc<browser_held::Tasks>,
    pub(super) browser_queue: Arc<call_queue::ConversationQueue>,
    pub(super) draining: Arc<std::sync::atomic::AtomicBool>,
    /// The same drain, as a signal a waiting task can await: a call parked on
    /// a person's answer must stop at once when the module drains, not at the
    /// end of its wait.
    pub(super) drain_signal: Arc<tokio::sync::watch::Sender<bool>>,
    pub(super) drain_notice: Arc<std::sync::OnceLock<(subc_protocol::RouteCloseReason, u64)>>,
    pub routes: Arc<RouteBindings>,
    pub browser: Arc<BrowserPlane>,
    pub(crate) browser_choice: browser_choice::BrowserChoice,
    pub(super) browser_timing: browser_choice::BrowserTiming,
    #[cfg(any(test, all(module_fixtures, windows, windows_agent_browser_reviewed)))]
    pub(super) browser_detection_for_test:
        Option<management_dispatch::browser_detect::TestDetector>,
    pub browser_config: Option<BrowserConfig>,
    #[cfg(any(test, module_fixtures))]
    pub(super) synthetic_browser_dispatch: bool,
    pub(super) runtime_browser: Option<BrowserSurface>,
    pub sessions: browser_session::BrowserSessions,
    pub user_browser: user_browser_bridge::UserBrowserBridge,
    pub(super) lease_clock: Arc<cerebellum_core::clock::SystemClock>,
    pub launch_service: Option<Arc<dyn browser_session::BrowserSessionLauncher>>,
    pub management: Arc<ManagementPlane>,
    /// Cards cerebellum raised and whether their answers have been acted on;
    /// the registry is shared by routes and persisted by the configured store.
    pub consent: Arc<cingulate_client::desk::ConsentDesk>,
    /// Serializes answer-feed reads per session and calls each flow's adapter
    /// to elect one caller to store the answer's permission or approval.
    pub consent_drain: Arc<consent_drain::ConsentDrain>,
    /// The user-browser site cards that calls in this process are raising or
    /// waiting on. Only the waiting call acts on such a card's answer, so the
    /// session drain must not withdraw these cards as abandoned.
    pub(crate) user_browser_cards: Arc<user_browser::SiteCardHolders>,
    pub(super) approvals: Arc<std::sync::RwLock<settings::ApprovalSettings>>,
    #[cfg(any(test, module_fixtures))]
    pub(crate) consent_test: Option<Arc<computer_grants::tests::CardService>>,
    /// The computer plane or the single typed reason it was withheld.
    ///
    /// Keeping the outcome in one field prevents availability and its diagnostic
    /// from drifting into contradictory states.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub computer: Result<
        Arc<computer_capability::RunningComputerPlane>,
        computer_capability::ComputerPlaneUnavailable,
    >,
    /// The computer capabilities this build's release gates admit.
    ///
    /// Held so that DISPATCH can consult the same admission the manifest is
    /// built from. Advertisement already derives from dispatchability; without
    /// this the derivation runs one way only, and a build whose release
    /// identifiers are unbound advertises nothing while still serving a
    /// capability a caller names directly.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub computer_admitted: Arc<std::collections::BTreeSet<String>>,
    /// `browser.capture_login`: one capture at a time, and its residue.
    pub capture: Arc<login_capture::CaptureModule>,
    /// One record per call that arrived with a `call_key`, so a resend is
    /// answered from it instead of running again.
    pub calls: Arc<journal::call_records::CallRecords>,
    /// Shared by keyed admissions and settlements on both tool planes. A timed
    /// out blocking write keeps its permit until the write actually ends.
    pub(super) call_record_workers: Arc<CallRecordWorkers>,
    pub(super) egress_deadlines: Arc<ConnectionDeadlines>,
    /// Session scopes whose routes closed and whose end is not yet settled,
    /// and this module's channel-0 questions to the daemon about them.
    pub scopes: Arc<scope_watch::ScopeRevocation>,
}

pub use cerebellum_core::journal::{JournalPersistence, PlaneJournalStorage};

/// The planes the tool-request test helpers drive: `Planes::new`'s short test
/// browser config, with in-memory stores. A durable plane would write the
/// launch journal into the operator's data home, where real browser profiles live.
#[cfg(any(test, module_fixtures))]
pub(super) fn isolated_test_planes(health_state: &Arc<HealthState>) -> Planes {
    let planes = Planes::with_browser_config_journaling(
        Arc::clone(health_state),
        Some(Planes::short_test_browser_config()),
        JournalPersistence::Isolated,
    );
    #[cfg(test)]
    let planes = planes.with_synthetic_browser_dispatch();
    planes
}

impl Planes {
    #[doc(hidden)]
    #[cfg(any(test, module_fixtures))]
    pub fn activity_lines_for_test(&self) -> String {
        assert!(self.activity.flush(Duration::from_secs(2)));
        self.activity.lines()
    }
    /// Share the clock used by existing leases without replacing its epoch.
    pub fn lease_clock(&self) -> &Arc<cerebellum_core::clock::SystemClock> {
        &self.lease_clock
    }

    /// Attach an isolated grant store to the service's clock before issuing timed approvals.
    #[doc(hidden)]
    pub fn attach_grant_clock(
        &self,
        grants: agent_grants::AgentGrants,
    ) -> agent_grants::AgentGrants {
        grants.with_lease_clock(self.lease_clock().clone())
    }

    pub(crate) fn approval_settings(&self) -> settings::ApprovalSettings {
        *self
            .approvals
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn chrome_services<'a>(
        &'a self,
        cancellation: &'a user_browser::RequestCancel<'a>,
    ) -> user_browser::Services<'a> {
        user_browser::Services {
            activity: &self.activity,
            agent_grants: self.management.agent_grants(),
            approvals: &self.approvals,
            cancellation,
            consent: &self.consent,
            consent_drain: &self.consent_drain,
            drain_signal: &self.drain_signal,
            navigation_settle_limit: self.browser.navigation_settle_limit(),
            routes: self.routes.clone(),
            user_browser: &self.user_browser,
            user_browser_cards: &self.user_browser_cards,
            fleet_identity: self
                .management
                .abilities
                .ability_fleet_identity()
                .map(Arc::as_ref),
            websites: &self.management.websites,
        }
    }

    pub(crate) fn ability_pick_source(&self) -> crate::ability::choices::PickSource<'_> {
        crate::ability::choices::PickSource {
            plane: &self.management.abilities.abilities,
            activity: &self.activity,
        }
    }

    #[cfg(ability_package_host_reviewed)]
    pub(crate) fn ability_invocation(&self) -> ability_runtime::InvocationServices {
        let services = ability_runtime::InvocationServices::new(
            tool_dispatch::inner::host(self),
            self.routes.clone(),
            ability_runtime::BrowserServices {
                browser: self.browser.clone(),
                browser_config: self.browser_config.clone(),
                sessions: self.sessions.clone(),
            },
            self.management.abilities.abilities.clone(),
            self.management.apps.clone(),
            self.computer.as_ref().ok().cloned(),
        );
        #[cfg(all(any(test, module_fixtures), target_os = "macos"))]
        let services = cerebellum_ability_service::for_tests::runtime::scripted_computer(
            services,
            self.computer_for_test.clone(),
        );
        #[cfg(all(module_fixtures, target_os = "macos"))]
        let services = cerebellum_ability_service::for_tests::runtime::desktop_fixture(
            services,
            self.desktop_fixture,
        );
        services
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub(crate) fn computer_arrival_inputs(&self) -> crate::computer_order::ArrivalInputs<'_> {
        crate::computer_order::ArrivalInputs {
            routes: &self.routes,
            computer: self.computer.as_deref().ok(),
            #[cfg(not(target_os = "linux"))]
            computer_admitted: &self.computer_admitted,
            #[cfg(all(any(test, module_fixtures), target_os = "macos"))]
            computer_for_test: self.computer_for_test.as_deref(),
        }
    }

    pub(super) fn browser_admitted(&self) -> bool {
        if self.runtime_browser.is_some() {
            browser_build_admits()
        } else {
            self.browser_config.is_some() && browser_build_admits()
        }
    }

    pub(super) fn browser_dispatch_admitted(&self) -> bool {
        #[cfg(any(test, module_fixtures))]
        if self.synthetic_browser_dispatch {
            return self.runtime_browser.is_some() || self.browser_config.is_some();
        }
        self.browser_admitted()
    }

    #[cfg(windows)]
    pub(super) fn enforce_windows_browser_refusals(&self) -> bool {
        #[cfg(any(test, module_fixtures))]
        {
            !self.synthetic_browser_dispatch
        }
        #[cfg(not(any(test, module_fixtures)))]
        {
            true
        }
    }

    #[cfg(any(test, module_fixtures))]
    pub(super) fn with_synthetic_browser_dispatch(mut self) -> Self {
        self.synthetic_browser_dispatch = true;
        self
    }

    /// Configure how agent calls open Cingulate routes and persist the cards
    /// cerebellum raised, so a later call can apply their answers.
    pub fn with_cingulate(
        mut self,
        opener: Arc<dyn cingulate_client::route::CingulateOpener>,
        store: Arc<dyn cingulate_client::desk::RegistryStore>,
    ) -> Self {
        // The desk reads the plane's elapsed lease clock, the one its grant
        // store's website leases run on, when an answer arrives, so a timed
        // website answer is bounded on the same clock as its lease. The desk
        // keeps the clock, not the store. Unit tests may give the store a
        // test clock before installing the desk; the desk then shares it.
        let desk = cingulate_client::desk::ConsentDesk::with_store(opener, store)
            .with_receipt_clock(self.lease_clock.clone());
        #[cfg(test)]
        let desk = desk.with_store_clock(self.management.agent_grants());
        #[cfg(all(module_fixtures, not(test)))]
        let desk = if self.desktop_fixture || self.browser_fixture {
            desk.with_store_clock(self.management.agent_grants())
        } else {
            desk
        };
        self.consent = Arc::new(desk);
        self.management
            .apps
            .computer_grants()
            .register_drain(&self.consent_drain);
        browser_consent::register(&self);
        login_fill_consent::register(&self);
        user_browser::register(
            &self.consent_drain,
            &self.user_browser_cards,
            self.management.agent_grants(),
            &self.consent,
        );
        consent_drain::own_cards::install_gate(&self);
        self
    }

    /// Build isolated planes over a scripted consent service and a private
    /// registry. No journal or grant store is opened under the operator's home.
    #[doc(hidden)]
    #[cfg(test)]
    pub fn with_cingulate_for_test(
        health: Arc<HealthState>,
        browser_config: Option<BrowserConfig>,
        opener: Arc<dyn cingulate_client::route::CingulateOpener>,
        store: Arc<dyn cingulate_client::desk::RegistryStore>,
    ) -> Self {
        Self::with_browser_config_journaling(health, browser_config, JournalPersistence::Isolated)
            .with_cingulate(opener, store)
    }

    /// Isolated test planes with short browser deadlines and no executable.
    #[cfg(any(test, module_fixtures, feature = "test-support"))]
    pub fn new(health: Arc<HealthState>) -> Self {
        Self::with_browser_config_journaling(
            health,
            Some(Self::short_test_browser_config()),
            JournalPersistence::Isolated,
        )
    }

    /// Build isolated test planes that resolve packaged abilities from `folder`.
    /// The harness must keep the folder and its entries stable during each load.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_test_ability_packages(
        health: Arc<HealthState>,
        folder: std::path::PathBuf,
    ) -> Self {
        let mut planes = Self::new(health);
        cerebellum_ability_service::for_tests::ability::package_folder(
            &mut Arc::get_mut(&mut planes.management)
                .expect("new planes own their management plane")
                .abilities,
            folder,
        );
        planes
    }

    #[cfg(any(test, module_fixtures, feature = "test-support"))]
    pub(super) fn short_test_browser_config() -> BrowserConfig {
        crate::browser_config::short_test_browser_config()
    }

    /// Build explicitly configured fixture planes with a durable journal.
    #[cfg(any(test, module_fixtures))]
    pub fn with_browser_config(
        health: Arc<HealthState>,
        browser_config: Option<BrowserConfig>,
    ) -> Self {
        Self::with_browser_config_journaling(health, browser_config, JournalPersistence::Durable)
    }

    /// Build with the journal written wherever the caller says.
    ///
    /// Tests take [`JournalPersistence::Isolated`]. A test that takes `Durable`
    /// writes into the operator's real audit data, which is what happened when
    /// this was a default rather than an argument.
    #[cfg_attr(
        all(target_os = "linux", not(feature = "desk-probe")),
        doc = "\nThe Linux desk target hook is unavailable without the probe feature.\n\n```compile_fail,E0433\nlet _ = cerebellum::desk_probe::DeskProbeCalls::require_linux_target;\n```"
    )]
    #[cfg_attr(
        all(target_os = "linux", not(feature = "desk-probe")),
        doc = "\nThe Linux desk trace is also unavailable without the probe feature.\n\n```compile_fail,E0433\nlet _ = cerebellum_linux::desk_trace::Trace::default();\n```"
    )]
    pub fn with_browser_config_journaling(
        health: Arc<HealthState>,
        browser_config: Option<BrowserConfig>,
        journal: JournalPersistence,
    ) -> Self {
        Self::with_browser_config_journaling_and_standing_grants(
            health,
            browser_config,
            journal,
            None,
        )
    }

    /// Like [`Self::with_browser_config_journaling`], but keeps standing
    /// browser grants in `standing` when it is given. Without it, `journal`
    /// chooses: the operator's file for a durable plane, or memory that never
    /// offers a standing answer for an isolated one. Tests pass a store to
    /// have standing answers offered, to reopen a store across a restart, or
    /// to control the store's clock.
    pub fn with_browser_config_journaling_and_standing_grants(
        health: Arc<HealthState>,
        browser_config: Option<BrowserConfig>,
        journal: JournalPersistence,
        standing: Option<Arc<browser_standing_grants::StandingBrowserGrants>>,
    ) -> Self {
        Self::with_browser_state(health, browser_config, journal, standing, None)
    }

    /// Build browser and permission services sharing the signed-in domain store;
    /// fixtures can reopen a private file without resolving the operator's data home.
    pub fn with_browser_state(
        health: Arc<HealthState>,
        browser_config: Option<BrowserConfig>,
        journal: JournalPersistence,
        standing: Option<Arc<browser_standing_grants::StandingBrowserGrants>>,
        signed_in: Option<Arc<browser_signed_in::SignedInDomains>>,
    ) -> Self {
        Self::with_browser_state_impl(
            health,
            journal,
            standing,
            signed_in,
            PlaneInputs::new(
                browser_config.map_or_else(BrowserSettings::default, |config| BrowserSettings {
                    timing: BrowserTiming::from_config(&config),
                    choice: BrowserChoice::Explicit(BrowserSurface::Available(config)),
                }),
                false,
            ),
        )
    }

    pub(crate) fn with_browser_state_impl(
        health: Arc<HealthState>,
        journal: JournalPersistence,
        standing: Option<Arc<browser_standing_grants::StandingBrowserGrants>>,
        signed_in: Option<Arc<browser_signed_in::SignedInDomains>>,
        browser: PlaneInputs,
    ) -> Self {
        Self::with_browser_state_and_calls(health, journal, standing, signed_in, browser, None)
    }

    pub(crate) fn with_browser_state_and_calls(
        health: Arc<HealthState>,
        journal: JournalPersistence,
        standing: Option<Arc<browser_standing_grants::StandingBrowserGrants>>,
        signed_in: Option<Arc<browser_signed_in::SignedInDomains>>,
        browser: PlaneInputs,
        calls: Option<journal::call_records::CallRecords>,
    ) -> Self {
        Self::with_browser_state_and_records(health, journal, standing, signed_in, browser, |_| {
            calls.unwrap_or_else(|| match journal {
                JournalPersistence::Durable => {
                    journal::call_records::CallRecords::without_startup_location()
                }
                JournalPersistence::Isolated => journal::call_records::CallRecords::in_memory(),
            })
        })
    }

    #[cfg(all(any(test, module_fixtures), app_commands_reviewed, mail_reviewed))]
    pub(crate) fn with_mail_records_at_for_test(
        store: Arc<crate::ability_grants::AbilityGrants>,
        records: std::path::PathBuf,
    ) -> Self {
        Self::with_browser_state_and_records(
            Arc::new(HealthState::default()),
            JournalPersistence::Isolated,
            None,
            None,
            PlaneInputs::new(BrowserSettings::default(), false),
            |management| {
                management.abilities.ability_grants = Some(store);
                journal::call_records::CallRecords::open(
                    Box::new(journal::call_records::FilesystemCallRecordStorage::new(
                        records,
                    )),
                    wall_clock_ms(),
                )
            },
        )
    }

    fn with_browser_state_and_records(
        health: Arc<HealthState>,
        journal: JournalPersistence,
        standing: Option<Arc<browser_standing_grants::StandingBrowserGrants>>,
        signed_in: Option<Arc<browser_signed_in::SignedInDomains>>,
        browser: PlaneInputs,
        open_records: impl FnOnce(&mut ManagementPlane) -> journal::call_records::CallRecords,
    ) -> Self {
        // Built before the launch service, which publishes what its startup
        // recovery kept into this plane's registry.
        // Both modes use the unified grant path. Isolation changes storage,
        // not the authorization implementation exercised by tests and probes.
        // A synthetic machine identity keeps isolated answers recordable
        // without reading the operator's identity or grant stores.
        let lease_clock = Arc::new(cerebellum_core::clock::SystemClock::new());
        // Every store knows the deleted Fonsos before the first call can come.
        let deleted_fonsos = Arc::new(match journal {
            JournalPersistence::Durable => deleted_fonso::Ended::production(),
            JournalPersistence::Isolated => deleted_fonso::Ended::default(),
        });
        let agent_grants = match journal {
            JournalPersistence::Durable => {
                agent_grants::AgentGrants::open_durable(computer_grants::this_machine_uuid())
                    .unwrap_or_else(agent_grants::AgentGrants::unavailable)
            }
            JournalPersistence::Isolated => {
                agent_grants::AgentGrants::in_memory(Some("isolated-plane".into()))
            }
        };
        let mut agent_grants = agent_grants
            .with_ended_agents(deleted_fonsos.agents())
            .with_lease_clock(lease_clock.clone());
        let email_rules = journal.is_durable().then(|| {
            crate::email_rules::Store::production().with_ended_agents(deleted_fonsos.agents())
        });
        if let Some(rules) = &email_rules {
            // Last, because the records are looked at right here, and only for the
            // person's own files. A test keeps none. What they say about Apple Mail
            // goes to the store that `management` gets below.
            let machine = agent_grants.machine_uuid().map(str::to_owned);
            let fleet = assemble_fleet(
                cerebellum_core::platform_dirs::data_home().as_deref(),
                machine,
                || Box::<crate::login_capture::Tmutil>::default(),
            );
            agent_grants = agent_grants.with_fleet(fleet, rules);
            agent_grants.revoke_drain = crate::grant_revokes::FirstDrain::production();
            agent_grants.note_durable_store_health();
        }
        let agent_grants = Arc::new(agent_grants);
        let user_grants = Arc::new(browser_standing_grants::StandingBrowserGrants::in_memory());
        let standing = standing.unwrap_or_else(|| {
            Arc::new(browser_standing_grants::StandingBrowserGrants::in_memory())
        });
        let signed_in = signed_in.unwrap_or_else(|| {
            let signed_in = match journal {
                JournalPersistence::Durable => browser_signed_in::SignedInDomains::production(
                    #[cfg(target_os = "macos")]
                    |directory| crate::profile::managed::backup::protect_at(directory).is_ok(),
                ),
                JournalPersistence::Isolated => browser_signed_in::SignedInDomains::default(),
            };
            Arc::new(signed_in.with_ended_agents(deleted_fonsos.agents()))
        });
        let mut management = ManagementPlane::with_computer_grants(
            Arc::new(crate::computer_capability::apps::PlatformResolver::new()),
            Arc::new(computer_grants::ComputerGrants::in_memory()),
        );
        management.profiles = management
            .profiles
            .with_isolated_storage(journal == JournalPersistence::Isolated);
        management.websites = management
            .websites
            .with_standing_browser_grants(standing)
            .with_signed_in_domains(Arc::clone(&signed_in));
        if let Some(rules) = email_rules {
            management.abilities.email_rules = Arc::new(rules);
            management.abilities.ability_grants =
                crate::ability_grants::AbilityGrants::production()
                    .ok()
                    .map(|grants| Arc::new(grants.with_ended_agents(deleted_fonsos.agents())));
        }
        let calls = Arc::new(open_records(&mut management));
        if let Some(grants) = &management.abilities.ability_grants {
            let _ = grants.mail_call_records_opened(calls.opened_without_error());
        }
        let management = Arc::new(management.with_agent_grants(agent_grants));
        let browser_timing = browser.timing;
        let construction = browser.build(SessionInputs {
            journal,
            signed_in: Some(&signed_in),
            recovery: &management.profiles.launch_recovery_registry(),
        });
        let capture = construction.capture();
        let launch_service = construction.attach_launcher(&capture);
        let browser_config = construction.config;
        let sessions = browser_session::BrowserSessions::default()
            .with_signed_in_domains(Arc::clone(&signed_in))
            .with_health(Arc::clone(&health));
        let browser_grants = management.websites.browser_grants();
        let activity = match journal {
            JournalPersistence::Durable => cerebellum_core::platform_dirs::data_home()
                .map_or_else(ActivityLog::off, |home| {
                    ActivityLog::open(&cerebellum_core::format_floor::module_directory(&home))
                }),
            JournalPersistence::Isolated => ActivityLog::in_memory(),
        };
        // An own-browser action still requires a session, even when no
        // executable is configured.
        let browser = if browser_config.is_some() || journal == JournalPersistence::Durable {
            Arc::new(
                BrowserPlane::with_session_gate(
                    sessions.clone(),
                    Arc::clone(&lease_clock),
                    browser_config
                        .as_ref()
                        .map_or(30_000, |config| config.navigation_settle_deadline_ms),
                )
                .with_result_schema_enforcement(
                    computer_capability::ResultSchemaEnforcement::Withhold,
                )
                .with_result_schemas(&crate::browser_startup::MODULE_RESULT_SCHEMAS)
                .with_shared_grants(browser_grants)
                .with_activity(activity.clone()),
            )
        } else {
            // Management fixtures need no session gate for an unused action surface.
            Arc::new(
                BrowserPlane::new()
                    .with_result_schema_enforcement(
                        computer_capability::ResultSchemaEnforcement::Withhold,
                    )
                    .with_result_schemas(&crate::browser_startup::MODULE_RESULT_SCHEMAS)
                    .with_shared_grants(browser_grants)
                    .with_activity(activity.clone()),
            )
        };
        let routes = Arc::new(RouteBindings {
            display: Arc::new(tool_display::Records::with_events(Arc::clone(
                &calls.events,
            ))),
            ..Default::default()
        });
        let _ = calls.display.set(Arc::downgrade(&routes.display));
        let egress_deadlines = Arc::new(ConnectionDeadlines::default());
        egress_deadlines.install_display(Arc::clone(&routes.display));
        #[cfg(target_os = "linux")]
        let computer_context = default_computer_context();
        #[cfg(target_os = "macos")]
        let (fronting, app_use_fronting, pointer_fronting, preview_capture) = {
            let inputs = compiled_release_inputs();
            (
                fronting_bracket_admitted(&inputs),
                app_use_fronting_admitted(&inputs),
                takeover_pointer_fronting_admitted(&inputs),
                preview_capture_admitted(&inputs),
            )
        };
        #[cfg(windows)]
        let computer_context = default_computer_context();
        #[cfg(target_os = "windows")]
        let (fronting, app_use_fronting, pointer_fronting, preview_capture) = {
            computer::platform::windows::picture::fronting_flags(
                &computer_context.inputs,
                computer_context.startup.windows_elevation,
            )
        };
        #[cfg(target_os = "linux")]
        let computer_admitted = Arc::new(
            computer_release_evidence(&computer_context)
                .advertised_capabilities
                .into_iter()
                .collect(),
        );
        let planes = Self {
            health,
            activity: activity.clone(),
            catalog: None,
            deleted_fonsos,
            permission_setup: Arc::new(permission_setup::Signals::for_planes(journal.is_durable())),
            agent_data: Arc::new(match journal {
                JournalPersistence::Durable => crate::agent_data::Participant::production(),
                JournalPersistence::Isolated => crate::agent_data::Participant::in_memory(),
            }),
            private_content: Arc::new(match journal {
                JournalPersistence::Durable => private_content::PrivateContent::production(),
                JournalPersistence::Isolated => private_content::PrivateContent::in_memory(),
            }),
            image_handles: Arc::new(image_handles::ImageHandles::default()),
            signed_in,
            routes,
            browser,
            browser_choice: construction.choice,
            browser_timing,
            browser_config,
            runtime_browser: construction.runtime_browser,
            sessions,
            user_browser: user_browser_bridge::UserBrowserBridge::with_user_grants(user_grants),
            lease_clock,
            launch_service,
            management,
            consent: Arc::new(cingulate_client::desk::ConsentDesk::new(Arc::new(
                consent_drain::UnconfiguredCingulate,
            ))),
            consent_drain: Arc::new(match journal {
                JournalPersistence::Durable => consent_drain::ConsentDrain::production(),
                JournalPersistence::Isolated => consent_drain::ConsentDrain::default(),
            }),
            user_browser_cards: Arc::default(),
            approvals: Arc::default(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            computer: {
                #[cfg(target_os = "macos")]
                let make_driver = computer_capability::mac_driver::mac_driver_factory(
                    computer_capability::mac_driver::MacDriverReviews::of_this_build(),
                );
                // One idle estimator for the plane's lifetime: it exists to
                // remember the previous sequence's posts, which a per-dispatch
                // driver cannot do.
                #[cfg(target_os = "windows")]
                let make_driver = {
                    let user_idle = Arc::new(std::sync::Mutex::new(
                        cerebellum_computer::dispatch::UserIdleEstimator::new(),
                    ));
                    move || {
                        computer_capability::NativeComputerPlatformDriver::default()
                            .without_expected_post_condition()
                            .with_shared_user_idle(Arc::clone(&user_idle))
                    }
                };
                Ok(Arc::new(
                    computer_capability::ComputerPlane::with_synthetic_driver(
                        // Built fresh per dispatch: each platform driver caches
                        // accessibility trees, and a stale cache may name a process
                        // generation that is gone. Synthetic requests declare no
                        // post-condition, so their effects remain indeterminate.
                        make_driver,
                    )
                    .with_activity(activity.clone())
                    .with_launch_history(match journal {
                        JournalPersistence::Durable => {
                            open_app_history::LaunchHistory::production()
                        }
                        JournalPersistence::Isolated => {
                            open_app_history::LaunchHistory::in_memory()
                        }
                    })
                    // The fronting bracket is served only by a build carrying
                    // its review; without it a background target is refused.
                    .with_fronting_bracket_admitted(fronting)
                    .with_takeover_pointer_fronting_admitted(pointer_fronting)
                    // Fronting outside that bracket needs the app-use review
                    // as well; without it every such front is unavailable.
                    .with_app_use_fronting_admitted(app_use_fronting)
                    // The plane's one preview worker captures with the
                    // platform's capture, and only when the capture review
                    // and the app-use review both bind; otherwise every
                    // preview shows the application's icon.
                    .with_native_preview_capture(preview_capture),
                ))
            },
            #[cfg(target_os = "linux")]
            computer: computer_capability::linux::plane(
                &computer_context.inputs,
                Arc::clone(&computer_admitted),
                activity,
            ),
            #[cfg(target_os = "linux")]
            computer_admitted,
            #[cfg(target_os = "macos")]
            computer_admitted: Arc::new(
                computer_release_evidence(&default_computer_context())
                    .advertised_capabilities
                    .into_iter()
                    .collect(),
            ),
            #[cfg(windows)]
            computer_admitted: Arc::default(),
            #[cfg(any(test, module_fixtures, mail_source_reviewed))]
            mail_address: None,
            #[cfg(any(test, module_fixtures, mail_source_reviewed))]
            assigned_mail: None,
            #[cfg(any(test, all(module_fixtures, windows, windows_agent_browser_reviewed)))]
            browser_detection_for_test: None,
            #[cfg(any(test, module_fixtures))]
            synthetic_browser_dispatch: false,
            #[cfg(any(test, module_fixtures))]
            route_test_handler: None,
            #[cfg(any(test, module_fixtures))]
            cursor_for_test: None,
            #[cfg(all(any(test, module_fixtures), target_os = "macos"))]
            computer_for_test: None,
            #[cfg(module_fixtures)]
            desktop_fixture: false,
            #[cfg(module_fixtures)]
            browser_fixture: false,
            draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            drain_signal: Arc::new(tokio::sync::watch::channel(false).0),
            drain_notice: Arc::new(std::sync::OnceLock::new()),
            cancellations: RequestCancellations::default(),
            operator_confirm: Arc::default(),
            run_calls: codemode::RunCalls::default(),
            browser_resumes: Arc::default(),
            browser_queue: Arc::new(call_queue::ConversationQueue::default()),
            capture,
            calls,
            call_record_workers: Arc::new(CallRecordWorkers::default()),
            egress_deadlines,
            scopes: Arc::new(scope_watch::ScopeRevocation::default()),
            #[cfg(any(test, module_fixtures))]
            consent_test: None,
            #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
            permission_notices: Arc::default(),
            // Fixtures can compile against the production library. Do not let
            // a request on their isolated planes reach a native question.
            #[cfg(any(target_os = "macos", test))]
            permission_requests: journal.is_durable().then(Arc::default),
            #[cfg(any(test, module_fixtures, mail_source_reviewed))]
            mail_source: Arc::default(),
        };
        // Queries count the labels activated moves made effective, which the
        // move checkpoint holds: read them before the first query. If the
        // checkpoint can't be read, every query answers marked until it can.
        planes
            .agent_data
            .publish_view_at_start(&planes.private_content);
        #[cfg(windows)]
        let planes = planes.with_windows_desktop(&computer_context);
        planes
    }

    #[cfg(windows)]
    pub(crate) fn with_windows_desktop(
        mut self,
        context: &crate::ComputerCapabilityAdvertisementContext,
    ) -> Self {
        self.computer_admitted = Arc::new(
            computer_release_evidence(context)
                .advertised_capabilities
                .into_iter()
                .collect(),
        );
        if self
            .computer_admitted
            .iter()
            .any(|name| crate::windows_desktop::is_row(name))
        {
            if let Ok(plane) = &mut self.computer {
                Arc::get_mut(plane)
                    .expect("new computer plane is not shared")
                    .configure_windows_desktop(
                        context.permissions.clone(),
                        self.computer_admitted
                            .contains(crate::windows_desktop::LAUNCH_ROW),
                        self.computer_admitted
                            .iter()
                            .any(|name| crate::windows_desktop::needs_person_watch(name))
                            && computer::platform::windows::picture::fronting_flags(
                                &context.inputs,
                                context.startup.windows_elevation,
                            )
                            .0,
                    );
            }
        }
        self
    }
}

impl Clone for Planes {
    fn clone(&self) -> Self {
        Self {
            #[cfg(any(test, module_fixtures))]
            route_test_handler: self.route_test_handler.clone(),
            #[cfg(any(test, module_fixtures))]
            cursor_for_test: self.cursor_for_test.clone(),
            #[cfg(all(any(test, module_fixtures), target_os = "macos"))]
            computer_for_test: self.computer_for_test.clone(),
            #[cfg(module_fixtures)]
            desktop_fixture: self.desktop_fixture,
            #[cfg(module_fixtures)]
            browser_fixture: self.browser_fixture,
            health: Arc::clone(&self.health),
            activity: self.activity.clone(),
            private_content: Arc::clone(&self.private_content),
            agent_data: Arc::clone(&self.agent_data),
            catalog: self.catalog.clone(),
            deleted_fonsos: Arc::clone(&self.deleted_fonsos),
            permission_setup: Arc::clone(&self.permission_setup),
            #[cfg(any(target_os = "macos", test))]
            permission_requests: self.permission_requests.clone(),
            #[cfg(any(test, module_fixtures, mail_source_reviewed))]
            mail_address: self.mail_address.clone(),
            #[cfg(any(test, module_fixtures, mail_source_reviewed))]
            assigned_mail: self.assigned_mail.clone(),
            #[cfg(any(test, module_fixtures, mail_source_reviewed))]
            mail_source: Arc::clone(&self.mail_source),
            #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
            permission_notices: Arc::clone(&self.permission_notices),
            image_handles: Arc::clone(&self.image_handles),
            signed_in: Arc::clone(&self.signed_in),
            cancellations: self.cancellations.clone(),
            operator_confirm: self.operator_confirm.clone(),
            run_calls: self.run_calls.clone(),
            browser_queue: self.browser_queue.clone(),
            draining: self.draining.clone(),
            browser_resumes: Arc::clone(&self.browser_resumes),
            drain_signal: Arc::clone(&self.drain_signal),
            drain_notice: self.drain_notice.clone(),
            routes: Arc::clone(&self.routes),
            browser: Arc::clone(&self.browser),
            browser_choice: self.browser_choice.clone(),
            browser_timing: self.browser_timing,
            #[cfg(any(test, all(module_fixtures, windows, windows_agent_browser_reviewed)))]
            browser_detection_for_test: self.browser_detection_for_test.clone(),
            browser_config: self.browser_config.clone(),
            #[cfg(any(test, module_fixtures))]
            synthetic_browser_dispatch: self.synthetic_browser_dispatch,
            runtime_browser: self.runtime_browser.clone(),
            sessions: self.sessions.clone(),
            user_browser: self.user_browser.clone(),
            lease_clock: Arc::clone(&self.lease_clock),
            launch_service: self.launch_service.clone(),
            management: Arc::clone(&self.management),
            consent: Arc::clone(&self.consent),
            consent_drain: Arc::clone(&self.consent_drain),
            user_browser_cards: Arc::clone(&self.user_browser_cards),
            approvals: Arc::clone(&self.approvals),
            #[cfg(any(test, module_fixtures))]
            consent_test: self.consent_test.clone(),
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            computer: self.computer.clone(),
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            computer_admitted: Arc::clone(&self.computer_admitted),
            capture: Arc::clone(&self.capture),
            calls: Arc::clone(&self.calls),
            call_record_workers: Arc::clone(&self.call_record_workers),
            egress_deadlines: Arc::clone(&self.egress_deadlines),
            scopes: Arc::clone(&self.scopes),
        }
    }
}

/// Adds the image handle a screenshot reply's bytes are resolvable by, for a
/// capture made on the route described by `facts`.
///
/// A route without a scope stamp gets no handle, and the field is omitted: the
/// resolver authorizes by scope, so nothing could ever fetch those bytes. A
/// reply whose image is missing or unreadable is left as it is.
impl Planes {
    /// The screenshot handle store, exposed so the wire fixtures can inspect it
    /// and resolve against it. Fixtures mint through
    /// `mint_image_handle_for_test`; production mints through
    /// `image_handles::mint_reply`.
    pub fn image_handle_store(&self) -> &image_handles::ImageHandles {
        &self.image_handles
    }
}

#[cfg(all(any(test, module_fixtures), windows, windows_agent_browser_reviewed))]
impl Planes {
    pub(crate) fn with_windows_browser_test_root(
        health: Arc<HealthState>,
        config: BrowserConfig,
        home: &std::path::Path,
        roots: windows_launch::discovery::DiscoveryRoots,
        environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
        hosted: bool,
    ) -> Result<
        (Self, Arc<browser_launch_service::ProductionLaunchService>),
        browser_launch::BrowserLaunchRecoveryFailure,
    > {
        let service = Arc::new(cerebellum_browser::for_tests::windows::open_test_root(
            config.clone(),
            home,
            roots,
            environment,
        )?);
        let timing = BrowserTiming::from_config(&config);
        let mut input = PlaneInputs::new(
            browser_choice::BrowserSettings {
                timing,
                choice: BrowserChoice::Explicit(BrowserSurface::Available(config)),
            },
            false,
        );
        cerebellum_browser::for_tests::set_hooks(
            &mut input,
            cerebellum_browser::for_tests::ConstructionHooks {
                open_launch: Some(Box::new({
                    let service = Arc::clone(&service);
                    move |_, _, registry| {
                        cerebellum_browser::for_tests::windows::publish_recovery(
                            &service, registry,
                        );
                        service
                    }
                })),
                ..Default::default()
            },
        );
        use crate::for_tests::browsers::{construct_browser_planes, hosted_browser_planes};
        let planes = if hosted {
            hosted_browser_planes(health, input)
        } else {
            construct_browser_planes(health, input)
        };
        Ok((planes, service))
    }
}
