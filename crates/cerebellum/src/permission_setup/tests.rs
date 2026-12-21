use cerebellum_ability::Token;
use cerebellum_computer::audit::ComputerCapability;
use serde_json::json;
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Principal, RouteTarget,
};

use super::*;
use crate::computer_capability::setup_observation as computer;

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
    let context = crate::ComputerCapabilityAdvertisementContext {
        inputs: crate::compiled_release_inputs(),
        permissions: Default::default(),
        startup: Default::default(),
    };
    let manifest = crate::build_manifest_with_computer_plane("cerebellum", &context);
    let caps = manifest.capabilities.unwrap().provides;
    let actual: Vec<_> = caps
        .into_iter()
        .filter(|cap| cap == "permission-setup/v1" || cap.starts_with("permission-feature-"))
        .collect();
    assert_eq!(
        actual,
        provides(
            cfg!(target_os = "macos"),
            crate::computer_release_evidence(&context).advertised_row_count > 0,
            cfg!(macos_ability_readers_reviewed),
        )
    );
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
