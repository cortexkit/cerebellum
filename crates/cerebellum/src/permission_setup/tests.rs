use cerebellum_ability::Token;
use cerebellum_computer::audit::ComputerCapability;
use serde_json::json;
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Principal, RouteTarget,
};
use tokio::sync::{mpsc, oneshot};

use super::*;
use crate::computer_capability::setup_observation as computer;

pub(crate) enum SetupCall {
    Show(
        Feature,
        Vec<Permission>,
        oneshot::Sender<Result<(RequestId, u64), Error>>,
    ),
    Withdraw(RequestId),
}

struct SetupBackend(mpsc::UnboundedSender<SetupCall>);

impl Backend for SetupBackend {
    fn setup_show(
        &self,
        feature: Feature,
        permissions: Vec<Permission>,
    ) -> Reply<'_, (RequestId, u64)> {
        Box::pin(async move {
            let (send, receive) = oneshot::channel();
            self.0
                .send(SetupCall::Show(feature, permissions, send))
                .map_err(|_| Error::NotSent)?;
            receive.await.map_err(|_| Error::OutcomeUnknown)?
        })
    }

    fn setup_withdraw(&self, id: RequestId) -> Reply<'_, ()> {
        Box::pin(async move {
            self.0
                .send(SetupCall::Withdraw(id))
                .map_err(|_| Error::NotSent)
        })
    }
}

pub(crate) fn scripted_signals() -> (Arc<Signals>, mpsc::UnboundedReceiver<SetupCall>) {
    let (send, calls) = mpsc::unbounded_channel();
    (
        Arc::new(Signals::new(Some(Arc::new(SetupBackend(send))))),
        calls,
    )
}

#[test]
fn vocabulary_is_exactly_the_ordered_macos_table() {
    let rows: Vec<_> = Feature::ALL
        .into_iter()
        .flat_map(|f| f.permissions().iter().map(move |p| (f.name(), p.name())))
        .collect();
    assert_eq!(
        rows,
        [
            ("computer-use", "accessibility"),
            ("computer-use", "screen-recording"),
            ("computer-use", "input-monitoring"),
            ("calendar", "calendars"),
            ("reminders", "reminders"),
            ("contacts", "contacts"),
            ("mail", "full-disk-access"),
            ("messages", "full-disk-access"),
        ]
    );
}

#[test]
fn manifest_provides_follow_platform_computer_admission_and_reader_review() {
    assert!(provides(false, true, true).is_empty());
    assert!(provides(true, false, false).is_empty());
    assert_eq!(
        provides(true, true, false),
        ["permission-setup/v1", "permission-feature-computer-use/v1",]
    );
    assert_eq!(
        provides(true, false, true),
        [
            "permission-setup/v1",
            "permission-feature-calendar/v1",
            "permission-feature-reminders/v1",
            "permission-feature-contacts/v1",
            "permission-feature-mail/v1",
            "permission-feature-messages/v1",
        ]
    );
    assert_eq!(
        provides(true, true, true),
        [
            "permission-setup/v1",
            "permission-feature-computer-use/v1",
            "permission-feature-calendar/v1",
            "permission-feature-reminders/v1",
            "permission-feature-contacts/v1",
            "permission-feature-mail/v1",
            "permission-feature-messages/v1",
        ]
    );
}

#[test]
fn manifest_omits_setup_until_the_production_backend_is_available() {
    let context = crate::ComputerCapabilityAdvertisementContext {
        inputs: crate::compiled_release_inputs(),
        permissions: Default::default(),
        startup: Default::default(),
    };
    let mut manifest = crate::build_manifest_with_computer_plane("cerebellum", &context);
    // Test the disabled switch even when the build admits Computer Use.
    crate::manifest::declare_permission_setup(&mut manifest, true);
    let caps = manifest.capabilities.unwrap().provides;
    assert!(!caps
        .iter()
        .any(|cap| { cap == "permission-setup/v1" || cap.starts_with("permission-feature-") }));
}

fn unscoped() -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("permission-setup", "session"),
        crate::session_caller_principal_for_test(),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
}

fn scoped(kind: ScopeKind, attrs: ScopeAttributes) -> AcceptedBindFacts {
    unscoped().with_scope(Some(
        ScopeStamp::new(
            Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "permission-setup-head",
            1,
            kind,
        )
        .with_owner_authorized(true)
        .with_attributes(attrs.with_agent_id(Some("test-project".into()))),
    ))
}

fn head() -> AcceptedBindFacts {
    scoped(ScopeKind::Head, ScopeAttributes::new().with_delegates(true))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn permission_setup_computer_entry_signals_for_head_not_flow_without_changing_reply() {
    use cerebellum_computer::platform::{
        PermissionLiveness, PermissionLivenessReport, PermissionProbeResult, PermissionService,
    };
    use subc_protocol::{Frame, FrameType};

    async fn reply(facts: AcceptedBindFacts, signals: Arc<Signals>) -> Frame {
        use crate::{computer_capability, HealthState, JournalPersistence, Planes};
        let mut planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::default()),
            None,
            JournalPersistence::Isolated,
        );
        let report = PermissionLivenessReport::from_results([PermissionProbeResult {
            service: PermissionService::Accessibility,
            liveness: PermissionLiveness::Unavailable,
            responsible_process: "fixture".into(),
            off_main: true,
        }]);
        let audit = computer_capability::computer_audit(JournalPersistence::Isolated).unwrap();
        // The synthetic plane uses its supplied permission report; it has no
        // Linux desktop session and must refuse before constructing a driver.
        planes.computer = Ok(Arc::new(
            computer_capability::ComputerPlane::with_synthetic_driver(audit, || {
                panic!("a permission refusal must not construct a platform driver")
            })
            .with_permission_liveness(report),
        ));
        planes.computer_admitted = Arc::new(["computer.read_state".to_owned()].into());
        planes.permission_setup = signals;
        planes.routes.insert(7, 1, facts);

        let request = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            7,
            1,
            42,
            serde_json::to_vec(&json!({
                "name": "computer_use",
                "arguments": {"action": "read_state", "target": "com.example.Editor"},
            }))
            .unwrap(),
        )
        .unwrap();
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(request, &writer, &planes)
            .await
            .unwrap();
        tokio::time::timeout(crate::test_support::HANG_GUARD, outgoing.recv())
            .await
            .unwrap()
            .unwrap()
    }

    let baseline = reply(head(), Arc::new(Signals::new(None))).await;
    assert_eq!(baseline.header.ty, FrameType::Response);
    let refusal: Value = serde_json::from_slice(&baseline.body).unwrap();
    assert_eq!(refusal["outcome"], "permission_missing", "{refusal}");
    assert_eq!(
        refusal["detail"]["permission"], "accessibility",
        "{refusal}"
    );

    let (signals, mut calls) = scripted_signals();
    let with_backend = reply(head(), signals).await;
    assert_eq!(with_backend.header, baseline.header);
    assert_eq!(with_backend.body, baseline.body);
    let Some(SetupCall::Show(feature, permissions, resolve)) =
        tokio::time::timeout(crate::test_support::HANG_GUARD, calls.recv())
            .await
            .expect("attended computer refusal should signal")
    else {
        panic!("expected a setup_show call");
    };
    assert_eq!(feature, Feature::ComputerUse);
    assert_eq!(permissions, [Permission::Accessibility]);
    resolve.send(Err(Error::Unsupported)).unwrap();

    let mut flow = AcceptedBindFacts::from_bind(
        &BindIdentity::new("permission-setup", "session"),
        Some(Principal::Reserved {
            module_id: "basal".into(),
        }),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        head().scope.unwrap().with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("test-project".into()))
                .with_delegates(true)
                .with_flow_id(Some("fixture-flow".into())),
        ),
    ));
    flow.call_mode = CallMode::Flow;
    assert_eq!(flow.flow_id.as_deref(), Some("fixture-flow"));
    let (signals, mut calls) = scripted_signals();
    let flow_reply = reply(flow, signals.clone()).await;
    assert_eq!(flow_reply.header, baseline.header);
    assert_eq!(flow_reply.body, baseline.body);
    // observe schedules synchronously. An unexpected call is either still
    // running or has sent an event to the fake backend's receiver.
    assert!(
        !signals.slots[Feature::ComputerUse as usize]
            .lock()
            .unwrap()
            .running
    );
    assert!(matches!(
        calls.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[test]
fn only_local_admitted_heads_count_as_attended() {
    assert!(attended(&head()));
    assert!(!attended(&unscoped()));
    assert!(!attended(&scoped(
        ScopeKind::Worker,
        ScopeAttributes::new()
    )));
    assert!(!attended(&scoped(
        ScopeKind::Ephemeral,
        ScopeAttributes::new().with_run_id(Some("run".into()))
    )));
    let mut flow = head();
    flow.flow_id = Some("flow".into());
    assert!(!attended(&flow));
    let mut paired = head();
    paired.paired_device = Some(cerebellum_core::identity::PairedDevice::ProductionPhone);
    assert!(!attended(&paired));
    let mut unattested = head();
    unattested.agent_project_id_attested = false;
    assert!(!attended(&unattested));
}

#[test]
fn computer_missing_codes_name_only_the_permission_that_refused_the_operation() {
    for (capability, code, permission) in [
        (
            ComputerCapability::PressElement,
            "accessibility",
            Permission::Accessibility,
        ),
        (
            ComputerCapability::ReadState,
            "screen_recording",
            Permission::ScreenRecording,
        ),
        (
            ComputerCapability::TakeoverMove,
            "input_monitoring",
            Permission::InputMonitoring,
        ),
    ] {
        let refusal = |state| json!({"outcome":"permission_missing", "detail":{"permission": code, "state": state}});
        assert_eq!(
            computer(capability, &refusal("unavailable")),
            Some(Observation::Missing(permission))
        );
        for state in ["unresolved", "probe_failed", "granted_pending_relaunch"] {
            assert_eq!(computer(capability, &refusal(state)), None);
        }
    }
    let image_refusal =
        json!({"outcome":"completed", "image_unavailable":{"reason":"screen_recording_not_live"}});
    assert_eq!(
        computer(ComputerCapability::ReadState, &image_refusal),
        Some(Observation::Missing(Permission::ScreenRecording))
    );
    assert_eq!(
        computer(
            ComputerCapability::PressElement,
            &json!({"outcome":"accessibility_permission_unavailable"})
        ),
        Some(Observation::Missing(Permission::Accessibility))
    );
    assert_eq!(
        computer(
            ComputerCapability::ReadState,
            &json!({"outcome":"completed", "reason":"accessibility_not_permitted"})
        ),
        Some(Observation::Missing(Permission::Accessibility))
    );
    assert_eq!(
        computer(
            ComputerCapability::ReadState,
            &json!({"outcome":"completed", "reason":"application_unreadable"})
        ),
        None
    );
    let semantic_only = json!({"outcome":"completed"});
    let with_image = json!({"outcome":"completed", "image":{"image_id":"fixture-image"}});
    for (reply, recording) in [(semantic_only, false), (with_image, true)] {
        let Some(Observation::Succeeded(permissions)) =
            computer(ComputerCapability::ReadState, &reply)
        else {
            panic!("expected a completed read: {reply}");
        };
        assert_eq!(
            permissions.contains(&Permission::ScreenRecording),
            recording
        );
    }
}

#[test]
fn reader_permission_refusals_do_not_confuse_fda_with_a_missing_store() {
    for (token, permission) in [
        (Token::Calendar, Permission::Calendars),
        (Token::Reminders, Permission::Reminders),
        (Token::Contacts, Permission::Contacts),
        (Token::Mail, Permission::FullDiskAccess),
        (Token::Messages, Permission::FullDiskAccess),
    ] {
        let feature = Feature::reader(token);
        assert_eq!(
            reader_observation(feature, &json!({"outcome":"permission_missing"})),
            Some(Observation::Missing(permission))
        );
        for outcome in [
            "source_missing",
            "ability_source_timeout",
            "ability_grant_required",
            "consent_denied",
            "cancelled",
        ] {
            assert_eq!(
                reader_observation(feature, &json!({"outcome":outcome})),
                None,
                "{outcome}"
            );
        }
    }
}

#[test]
fn lock_grant_timeout_and_cancel_refusals_do_not_signal() {
    for outcome in [
        "screen_locked",
        "grant_required",
        "consent_denied",
        "action_deadline_exceeded",
        "cancelled",
    ] {
        assert_eq!(
            computer(ComputerCapability::ReadState, &json!({"outcome":outcome})),
            None,
            "{outcome}"
        );
    }
}
