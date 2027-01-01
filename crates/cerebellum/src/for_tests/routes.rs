use crate::*;

#[path = "../lib_tests/frame_management_fixture.rs"]
pub(crate) mod frame_management_fixture;

/// Bind the test route as a session caller whose consumer declares that it
/// reads tool-result/v1 results (and can relay a consent question).
pub fn bind_content_reader(planes: &Planes) {
    planes.routes.insert(
        7,
        1,
        AcceptedBindFacts::from_bind(
            &subc_protocol::BindIdentity::new("test", "test-session".to_string()),
            session_caller_principal_for_test(),
            Some(&json!({
                "agentProjectId": "test-project",
                "sessionKind": "primary",
                      "effectiveCapabilityScope": ["*"],
                      "browserControlOperations": [crate::browser_session::BROWSER_STATUS],
            })),
            Some(&[
                "elicitation".to_string(),
                cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.to_string(),
            ]),
            &subc_protocol::RouteTarget::ToolProvider {
                module_id: "cerebellum".to_string(),
            },
        ),
    );
}

#[cfg(target_os = "macos")]
pub(crate) mod consent {
    use super::*;
    use cerebellum_computer::platform::{ProcessGrant, TargetResolution};
    use cerebellum_desktop::for_tests::root::ComputerPlaneFixture;
    pub(crate) const CHANNEL: u16 = 7;
    pub(crate) const EPOCH: u32 = 1;

    pub(crate) struct Running;

    impl crate::computer_capability::apps::TargetResolver for Running {
        fn resolve(&self, bundle_identity: &str) -> TargetResolution {
            TargetResolution::Resolved(ProcessGrant {
                pid: 4242,
                bundle_identity: bundle_identity.to_string(),
                process_generation_evidence: "1700000000000000".to_string(),
            })
        }

        fn app_code(&self, _grant: &ProcessGrant) -> Arc<dyn computer_grants::AppCode> {
            Arc::new(computer_grants::SignedByFixtureTeam)
        }
    }

    /// Planes with one tool route that declares it can relay a question, and
    /// with `computer.wait` admitted.
    #[cfg(test)]
    pub(crate) fn planes() -> Planes {
        crate::computer_grants_wire_tests::install_cards(planes_without_cards(), CHANNEL, EPOCH)
    }

    pub(crate) fn planes_without_cards() -> Planes {
        let mut planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::default()),
            None,
            JournalPersistence::Isolated,
        );
        planes.management = Arc::new(crate::management::ManagementPlane::new(Arc::new(Running)));
        // The production plane reads the real screen lock, and a locked
        // developer machine would refuse the wait before it asks anyone.
        // These tests are about the parked question, so the screen is unlocked.
        planes.computer = Ok(Arc::new(
            computer_capability::ComputerPlane::with_synthetic_driver(|| {
                computer_capability::NativeComputerPlatformDriver::default()
                    .without_expected_post_condition()
            })
            .with_permission_liveness(cerebellum_desktop::for_tests::permissions::live_for_test())
            .with_session_lock_for_test(Some(false)),
        ));
        planes.computer_admitted = test_admitted_computer_capabilities();
        planes.routes.insert(
            CHANNEL,
            EPOCH,
            AcceptedBindFacts::from_bind(
                &subc_protocol::BindIdentity::new("test", "test-session".to_string()),
                session_caller_principal_for_test(),
                Some(&json!({
                    "agentProjectId": "test-project",
                    "sessionKind": "primary",
                    "effectiveCapabilityScope": ["*"],
                })),
                Some(&["elicitation".to_string()]),
                &subc_protocol::RouteTarget::ToolProvider {
                    module_id: "cerebellum".to_string(),
                },
            ),
        );
        planes
    }
}

#[cfg(target_os = "macos")]
pub fn consent_planes() -> Planes {
    crate::computer_grants_wire_tests::install_cards(
        super::guard_desktop(consent::planes_without_cards()),
        consent::CHANNEL,
        consent::EPOCH,
    )
}
/// Planes whose only route is bound to the management surface.
pub fn management_bound_planes(channel: u16, epoch: u32) -> Planes {
    super::guard_desktop(management_bound_planes_with_admission_facts(
        channel, epoch, None,
    ))
}

pub(crate) fn management_bound_planes_with_admission_facts(
    channel: u16,
    epoch: u32,
    admission_facts: Option<&Value>,
) -> Planes {
    let planes = Planes {
        private_content: Arc::new(private_content::PrivateContent::in_memory()),
        agent_data: Arc::new(agent_data::Participant::in_memory()),
        catalog: None,
        #[cfg(any(test, module_fixtures, mail_source_reviewed))]
        mail_address: None,
        #[cfg(any(test, module_fixtures, mail_source_reviewed))]
        assigned_mail: None,
        #[cfg(any(test, module_fixtures, mail_source_reviewed))]
        mail_source: Arc::default(),
        image_handles: Arc::new(image_handles::ImageHandles::default()),
        signed_in: Arc::new(browser_signed_in::SignedInDomains::default()),
        cancellations: RequestCancellations::default(),
        operator_confirm: Arc::default(),
        run_calls: codemode::RunCalls::default(),
        browser_resumes: Arc::default(),
        browser_queue: Arc::new(call_queue::ConversationQueue::default()),
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        computer_admitted: test_admitted_computer_capabilities(),
        #[cfg(target_os = "linux")]
        computer_admitted: Arc::default(),
        health: Arc::new(HealthState::default()),
        routes: Arc::new(RouteBindings::new()),
        browser: Arc::new(BrowserPlane::new()),
        synthetic_browser_dispatch: true,
        sessions: browser_session::BrowserSessions::default(),
        user_browser: user_browser_bridge::UserBrowserBridge::new(),
        lease_clock: Arc::new(cerebellum_core::clock::SystemClock::new()),
        management: frame_management_fixture::test_management_plane(),
        consent: Arc::new(cingulate_client::desk::ConsentDesk::new(Arc::new(
            consent_drain::UnconfiguredCingulate,
        ))),
        consent_drain: Arc::new(consent_drain::ConsentDrain::default()),
        user_browser_cards: Arc::default(),
        approvals: Arc::default(),
        consent_test: None,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        computer: Err(computer_capability::ComputerPlaneUnavailable::NoLinuxReviews),
        #[cfg(target_os = "linux")]
        computer: Err(computer_capability::ComputerPlaneUnavailable::NoLinuxReviews),
        route_test_handler: None,
        cursor_for_test: None,
        #[cfg(target_os = "macos")]
        computer_for_test: None,
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        drain_signal: Arc::new(tokio::sync::watch::channel(false).0),
        drain_notice: Arc::new(std::sync::OnceLock::new()),
        capture: cerebellum_browser::for_tests::capture_fixture::fixture().module,
        calls: Arc::new(journal::call_records::CallRecords::in_memory()),
        call_record_workers: Arc::new(CallRecordWorkers::default()),
        egress_deadlines: Arc::new(ConnectionDeadlines::default()),
        scopes: Arc::new(scope_watch::ScopeRevocation::default()),
        ..Planes::with_browser_config_journaling(Arc::default(), None, JournalPersistence::Isolated)
    };
    planes.routes.insert(
        channel,
        epoch,
        AcceptedBindFacts::from_bind(
            &subc_protocol::BindIdentity::new("test", "test-session".to_string()),
            session_caller_principal_for_test(),
            admission_facts,
            None,
            &subc_protocol::RouteTarget::ManagementSurface {
                module_id: "cerebellum".to_string(),
            },
        ),
    );
    planes
}
