use super::super::*;

pub(in crate::browser) fn identity() -> RouteIdentity {
    let mut identity = RouteIdentity::from_accepted_bind(
        &subc_protocol::BindIdentity::new("test", "conversation"),
        &Some(subc_protocol::Principal::Direct),
        Some(&json!({"agentProjectId": "test-project", "sessionKind": "primary"})),
    );
    identity.witness = cerebellum_core::dispatch_witness::DispatchWitness::armed();
    identity
}

pub async fn browser_error_replies() -> Vec<(String, Value)> {
    let plane = BrowserPlane::new();
    let identity = identity();
    let errors = every_browser_error();
    let sampled: std::collections::BTreeSet<_> = errors.iter().map(browser_error_variant).collect();
    assert_eq!(
        sampled.len(),
        BROWSER_ERROR_VARIANTS,
        "sample every BrowserError variant: {sampled:?}"
    );
    let mut replies = Vec::new();
    for error in errors {
        let name = format!("{error:?}");
        replies.push((name, plane.result(&identity, Err(error)).await));
    }
    replies
}

/// One name per `BrowserError` variant. The match has no catch-all, so a
/// new variant does not compile until it is named here, and the guard
/// below then refuses to pass until `every_browser_error` samples it.
pub(in crate::browser) fn browser_error_variant(error: &BrowserError) -> &'static str {
    match error {
        BrowserError::InvalidRequest { .. } => "InvalidRequest",
        BrowserError::TypeField { .. } => "TypeField",
        BrowserError::NoSession => "NoSession",
        BrowserError::WindowClosed => "WindowClosed",
        BrowserError::BrowserLaunchPending => "BrowserLaunchPending",
        BrowserError::HumanInControl { .. } => "HumanInControl",
        BrowserError::StaleSnapshot { .. } => "StaleSnapshot",
        BrowserError::PageChangedSinceSnapshot { .. } => "PageChangedSinceSnapshot",
        BrowserError::RefNotFound { .. } => "RefNotFound",
        BrowserError::RefAmbiguous { .. } => "RefAmbiguous",
        BrowserError::ElementIntercepted => "ElementIntercepted",
        BrowserError::Intercepted(_) => "Intercepted",
        BrowserError::ClassificationUnavailable(_) => "ClassificationUnavailable",
        BrowserError::OutsideViewportAfterScroll { .. } => "OutsideViewportAfterScroll",
        BrowserError::PointOutsideViewport { .. } => "PointOutsideViewport",
        BrowserError::InvalidCoordinates { .. } => "InvalidCoordinates",
        BrowserError::ImageTooLarge { .. } => "ImageTooLarge",
        BrowserError::AuthorizationDenied { .. } => "AuthorizationDenied",
        BrowserError::AuthorizationOriginScope { .. } => "AuthorizationOriginScope",
        BrowserError::AuthorizationNoGrantForAction { .. } => "AuthorizationNoGrantForAction",
        BrowserError::EmbeddedLocalPage { .. } => "EmbeddedLocalPage",
        BrowserError::AuthorizationSeverityInsufficient { .. } => {
            "AuthorizationSeverityInsufficient"
        }
        BrowserError::HazardNotDisclosed { .. } => "HazardNotDisclosed",
        BrowserError::SeverityBelowFloor { .. } => "SeverityBelowFloor",
        BrowserError::NavigationPolicyRejected { .. } => "NavigationPolicyRejected",
        BrowserError::NavigationFailed { .. } => "NavigationFailed",
        BrowserError::PageNavigatedDuringRead { .. } => "PageNavigatedDuringRead",
        BrowserError::NotSettled { .. } => "NotSettled",
        BrowserError::PageKeptChanging => "PageKeptChanging",
        BrowserError::NavigateNotReady { .. } => "NavigateNotReady",
        BrowserError::TypeNotReady(..) => "TypeNotReady",
        BrowserError::CommandTimeout { .. } => "CommandTimeout",
        BrowserError::CdpStepFailure { .. } => "CdpStepFailure",
        BrowserError::ZoomStepFailure { .. } => "ZoomStepFailure",
        BrowserError::BrowserCrashed => "BrowserCrashed",
        BrowserError::Internal { .. } => "Internal",
        BrowserError::SessionStateUnavailable => "SessionStateUnavailable",
        BrowserError::FillRefused(_) => "FillRefused",
        BrowserError::TargetMoved => "TargetMoved",
        BrowserError::TargetChanged { .. } => "TargetChanged",
        BrowserError::ClickUnconfirmed => "ClickUnconfirmed",
        BrowserError::ClosedDuringNavigation => "ClosedDuringNavigation",
    }
}

pub(in crate::browser) const BROWSER_ERROR_VARIANTS: usize = 38;

/// A sample of every `BrowserError` variant, with one more sample for
/// each case `remedy` words differently (a reason code, a sent flag, a
/// classification cause or a severity a grant cannot reach).
pub(in crate::browser) fn every_browser_error() -> Vec<BrowserError> {
    use cerebellum_permissions::classification::ClassificationUnavailable as Cause;
    let refusal = crate::browser_session::ViewportRefusal {
        position: crate::browser_session::BrowserClickPosition {
            x_css: 10.0,
            y_css: 20.0,
        },
        viewport: crate::coordinate::InputRect {
            x_input_css: 0.0,
            y_input_css: 0.0,
            width_input_css: 5.0,
            height_input_css: 5.0,
        },
    };
    let origin = || "https://example.test".to_string();
    let mut errors = vec![
        BrowserError::TargetChanged {
            remedy: "Nothing was pressed: this control says \"Following\" now, not \"Follow\". Read the page and choose again.".into(),
            focused: false,
        },
        BrowserError::InvalidRequest {
            field: "url".into(),
            reason_code: "wrong_type",
        },
        BrowserError::InvalidRequest {
            field: "path".into(),
            reason_code: "path_abandons_custody",
        },
        BrowserError::InvalidRequest {
            field: "text".into(),
            reason_code: "credential_input_unsupported",
        },
        BrowserError::NoSession,
        BrowserError::WindowClosed,
        BrowserError::BrowserLaunchPending,
        BrowserError::HumanInControl {
            origin: origin(),
            expires_in_ms: 1_000,
        },
        BrowserError::StaleSnapshot {
            reason_code: "document_epoch_changed",
        },
        BrowserError::StaleSnapshot {
            reason_code: "ref_from_older_snapshot",
        },
        BrowserError::PageChangedSinceSnapshot {
            snapshot_origin: origin(),
            live_origin: "https://elsewhere.test".into(),
        },
        BrowserError::RefNotFound {
            reference: "e1".into(),
        },
        BrowserError::RefAmbiguous { candidate_count: 2 },
        BrowserError::ElementIntercepted,
        BrowserError::Intercepted(json!({"hit_role":"button","hit_name":null})),
        BrowserError::OutsideViewportAfterScroll { refusal },
        BrowserError::PointOutsideViewport { refusal },
        BrowserError::ImageTooLarge {
            bytes: 20,
            bound_bytes: 10,
        },
        BrowserError::AuthorizationDenied { reason: "no_grant" },
        BrowserError::AuthorizationOriginScope {
            attempted_origin: origin(),
            granted_origins: vec!["https://other.test".into()],
            required: Severity::new(1, false, false),
            required_hazards: Default::default(),
        },
        BrowserError::AuthorizationNoGrantForAction {
            attempted_origin: origin(),
            required: Severity::new(4, true, false),
        },
        BrowserError::EmbeddedLocalPage {
            attempted_origin: origin(),
            required: Severity::new(1, false, false),
        },
        BrowserError::AuthorizationSeverityInsufficient {
            attempted_origin: origin(),
            required: Severity::new(4, false, true),
            granted_ceilings: vec![Severity::new(2, false, false)],
        },
        BrowserError::AuthorizationSeverityInsufficient {
            attempted_origin: origin(),
            required: Severity::new(5, false, false),
            granted_ceilings: vec![Severity::new(4, false, false)],
        },
        BrowserError::HazardNotDisclosed {
            missing: HazardClass::CredentialFormSubmit,
            classification_unavailable: Some(Cause::NotCaptured),
            attempted_origin: origin(),
            required: Severity::new(4, true, false),
            required_hazards: [HazardClass::CredentialFormSubmit].into(),
        },
        BrowserError::SeverityBelowFloor {
            required: Severity::new(2, false, false),
            classification_unavailable: None,
        },
        BrowserError::SeverityBelowFloor {
            required: Severity::new(3, true, true),
            classification_unavailable: Some(Cause::DomReadFailed),
        },
        BrowserError::NavigationPolicyRejected {
            reason_code: "scheme_not_allowed",
        },
        BrowserError::NavigationFailed {
            error_text: "net::ERR_NAME_NOT_RESOLVED".into(),
        },
        BrowserError::PageNavigatedDuringRead {
            authorized_origin: origin(),
            live_origin: "https://elsewhere.test".into(),
        },
        BrowserError::NotSettled {
            url_final: Some("https://example.test/".into()),
            lifecycle: vec!["load".into()],
            inflight_count: 1,
            deadline_ms: 1_000,
        },
        BrowserError::PageKeptChanging,
        BrowserError::NavigateNotReady {
            reason_code: "page_enable",
            navigation_sent: false,
        },
        BrowserError::NavigateNotReady {
            reason_code: "navigate_response",
            navigation_sent: true,
        },
        BrowserError::TypeNotReady("focus_unconfirmed", None),
        BrowserError::CommandTimeout {
            step: "DOM.getOuterHTML".into(),
            command_sent: true,
        },
        BrowserError::CdpStepFailure {
            step: "DOM.querySelector".into(),
        },
        BrowserError::BrowserCrashed,
        BrowserError::Internal {
            reason_code: FailureCode::InternalFailure,
        },
        BrowserError::SessionStateUnavailable,
    ];
    for (reason_code, input_type) in [
        ("credential_field", "number"),
        ("payment_field", "number"),
        ("unsupported_field_type", "date"),
        ("unsupported_field_type", "checkbox"),
        ("unsupported_field_type", "file"),
    ] {
        errors.push(BrowserError::TypeField {
            reason_code,
            input_type: input_type.into(),
        });
    }
    for refusal in [
        fill::FillRefusal::Origin {
            field: "password_ref",
            reason_code: "origin_not_https",
        },
        fill::FillRefusal::LoginUnavailable { reason: None },
        fill::FillRefusal::LoginUnavailable {
            reason: Some(fill::SecretUseRefusalReason::OtherDestination),
        },
        fill::FillRefusal::VaultUnavailable,
        fill::FillRefusal::Aborted {
            reason_code: "document_changed",
            insertion_attempted: true,
        },
        fill::FillRefusal::Aborted {
            reason_code: "owner_frame_changed",
            insertion_attempted: false,
        },
        fill::FillRefusal::FilledPasswordOnPage,
        fill::FillRefusal::WindowExpired,
        fill::FillRefusal::PageCameBack,
        fill::FillRefusal::ApprovalNotGiven {
            decision: "declined",
            asked: true,
        },
        fill::FillRefusal::ApprovalNotGiven {
            decision: "no_agent_session",
            asked: false,
        },
    ] {
        errors.push(BrowserError::FillRefused(refusal));
    }
    for cause in [
        Cause::NotCaptured,
        Cause::TargetNotInDocument { backend_node_id: 7 },
        Cause::DomReadFailed,
    ] {
        errors.push(BrowserError::ClassificationUnavailable(cause));
    }
    for reason in [
        InvalidCoordinatesReason::PointOutOfBounds,
        InvalidCoordinatesReason::NonFiniteMetadata,
        InvalidCoordinatesReason::NonPositiveDimensions,
        InvalidCoordinatesReason::ConversionFailure,
        InvalidCoordinatesReason::ImageSizeMismatch,
    ] {
        errors.push(BrowserError::InvalidCoordinates { reason });
    }
    errors
}
