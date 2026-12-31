use super::*;

impl BrowserError {
    pub(super) fn outcome(&self) -> &'static str {
        match self {
            Self::InvalidRequest { .. }
            | Self::TypeField { .. }
            | Self::SeverityBelowFloor { .. } => "invalid_request",
            Self::NoSession | Self::WindowClosed => "no_session",
            Self::BrowserLaunchPending => "browser_launch_pending",
            Self::HumanInControl { .. } => "human_in_control",
            Self::StaleSnapshot { .. } | Self::PageChangedSinceSnapshot { .. } => "stale_snapshot",
            Self::RefNotFound { .. } => "ref_not_found",
            Self::RefAmbiguous { .. } => "ref_ambiguous",
            Self::ClassificationUnavailable(_) => "classification_unavailable",
            Self::ElementIntercepted | Self::Intercepted(_) => "element_intercepted",
            Self::TargetMoved => "target_moved",
            Self::TargetChanged { focused: false, .. } => "target_changed",
            Self::TargetChanged { focused: true, .. } => "dispatch_outcome_unknown",
            Self::ClickUnconfirmed | Self::ClosedDuringNavigation => "dispatch_outcome_unknown",
            Self::OutsideViewportAfterScroll { .. } => "outside_viewport_after_scroll",
            Self::PointOutsideViewport { .. } => "point_outside_viewport",
            Self::InvalidCoordinates { .. } => "invalid_coordinates",
            Self::ImageTooLarge { .. } => "image_too_large",
            Self::AuthorizationDenied { .. }
            | Self::AuthorizationOriginScope { .. }
            | Self::AuthorizationNoGrantForAction { .. }
            | Self::EmbeddedLocalPage { .. }
            | Self::AuthorizationSeverityInsufficient { .. } => "authorization_denied",
            Self::HazardNotDisclosed { .. } => "hazard_not_disclosed",
            Self::NavigationPolicyRejected { .. } => "navigation_policy_rejected",
            Self::NavigationFailed { .. } => "navigation_failed",
            Self::PageNavigatedDuringRead { .. } => "page_navigated_during_read",
            Self::NotSettled { .. } | Self::PageKeptChanging => "not_settled",
            Self::NavigateNotReady { .. } => "navigate_not_ready",
            Self::TypeNotReady(..) => "type_not_ready",
            Self::CommandTimeout { .. } => "command_timeout",
            Self::BrowserCrashed => "browser_crashed",
            Self::ZoomStepFailure { .. } => "zoom_not_ready",
            Self::Internal { .. } | Self::CdpStepFailure { .. } => "internal_error",
            Self::SessionStateUnavailable => "internal_failure",
            Self::FillRefused(refusal) => refusal.outcome(),
        }
    }
    /// Tell a caller which action can change this refusal, or explicitly when none exists.
    pub(super) fn remedy(&self) -> String {
        match self {
            Self::TargetMoved => refusal_text::TARGET_MOVED,
            Self::TargetChanged { remedy, .. } => return remedy.clone(),
            Self::ClickUnconfirmed => super::shared_reply::UNKNOWN_DISPATCH_REMEDY,
            Self::ClosedDuringNavigation => refusal_text::CLOSED_DURING_NAVIGATION,
            Self::TypeField { reason_code, input_type } => return cerebellum_permissions::classification::type_field_remedy(reason_code, input_type, false),
            Self::InvalidRequest { reason_code, .. } if *reason_code == "path_abandons_custody" => {
                "omit path; authenticated-session pixels stay inside this module's retention machinery"
            }
            Self::InvalidRequest { reason_code: "credential_input_unsupported", .. } => {
                "use browser_use present to hand sign-in or payment input to the person; resume afterward"
            }
            Self::InvalidRequest { field, reason_code: "unsupported_mode" } => return format!("{field} is not accepted in dom_full or ax mode. Use actionable mode or omit {field}."),
            Self::NavigateNotReady { navigation_sent: false, .. } => "The browser didn't get ready in time, so the navigation wasn't sent. Call navigate once more. If that fails too, call close and then launch.",
            Self::NavigateNotReady { navigation_sent: true, .. } => "The navigation was sent, but Chrome didn't confirm it in time, so the page may still load. Take a snapshot to see what the tab shows before you navigate again.",
            Self::TypeNotReady(reason_code, command_sent) => return typing::type_not_ready_remedy(reason_code, *command_sent),
            Self::CommandTimeout { .. } => "Chrome didn't finish a step of this call in time. If the call clicked or typed, that may have worked, so don't repeat it yet. Take a snapshot to see what the page shows. If snapshots fail too, navigate to the page again, or call close and then launch.",
            Self::CdpStepFailure { .. } | Self::ZoomStepFailure { .. } => "Chrome didn't carry out a step of this call. If the call clicked or typed, that may have worked, so don't repeat it yet. Take a snapshot to see what the page shows. If snapshots fail too, navigate to the page again, or call close and then launch. If that doesn't help, tell the person.",
            Self::InvalidRequest { reason_code, .. } => {
                refusal_text::for_code(reason_code)
                    .unwrap_or("Correct the argument named below, then call again.")
            }
            Self::SeverityBelowFloor { .. } => {
                "The severity you gave is too low for this action. Call again with detail.required as the severity. The person's permission must cover it."
            }
            Self::NoSession => "No Fonso browser is open. Call navigate with the page's address: it starts the browser.",
            Self::WindowClosed => refusal_text::WINDOW_CLOSED,
            Self::BrowserLaunchPending => {
                "The Fonso browser is still starting. Call status until it says ready, then call again."
            }
            Self::HumanInControl { .. } => "The person is using this page after you called present. Wait until they are done, then call resume before you act on it.",
            Self::StaleSnapshot {
                reason_code: "ref_from_older_snapshot",
            } => {
                "This ref comes from an older snapshot and can't be used for zoom any more. Take a snapshot without zoom and use its refs."
            }
            Self::StaleSnapshot { reason_code: "classification_changed" } => {
                cerebellum_permissions::classification::CLASSIFICATION_CHANGED_REMEDY
            }
            Self::StaleSnapshot { reason_code: "viewport_transform_changed" } => {
                refusal_text::for_code("viewport_transform_changed").expect("a text for this reason")
            }
            Self::StaleSnapshot { .. } => {
                "This snapshot, or the ref from it, can't be used any more. Take a new one and use only its snapshot_id and refs."
            }
            Self::PageChangedSinceSnapshot { .. } => {
                "take a fresh snapshot (or screenshot for click_point) of the page as it is now and act on its snapshot_id; if detail.live_origin is not granted, that read needs open_grant for it first"
            }
            Self::RefNotFound { .. } => {
                "This ref isn't in the snapshot you named. Use a ref that snapshot lists, or take a new one."
            }
            Self::RefAmbiguous { .. } => {
                "This ref matches more than one element now. Take a new snapshot and use a ref from it."
            }
            Self::ClassificationUnavailable(cerebellum_permissions::classification::ClassificationUnavailable::TargetNotInDocument { .. }) => "The page changed, and this element isn't on it any more. Take a new snapshot and use a ref from it. The old ref won't work again.",
            Self::ClassificationUnavailable(cerebellum_permissions::classification::ClassificationUnavailable::NotCaptured) => "It isn't known yet what this element does. Take a new snapshot, then click a ref from it.",
            Self::ClassificationUnavailable(_) => "It couldn't be checked what this element does, so it wasn't used. Take a new snapshot once the page has loaded, and use a ref from it. If it's refused again, tell the person.",
            Self::Intercepted(detail) => return click::intercepted_remedy(Some(detail)),
            Self::ElementIntercepted => return click::intercepted_remedy(None),
            Self::OutsideViewportAfterScroll { .. } => {
                "The element couldn't be scrolled into view. Take a new snapshot, open or close what hides it, and use a ref from the page as it is then."
            }
            Self::PointOutsideViewport { .. } => {
                "The point is outside the visible part of the page. Take a new screenshot and choose a point inside it."
            }
            Self::InvalidCoordinates { reason } => reason.remedy(),
            Self::ImageTooLarge { .. } => {
                "the screenshot still exceeds max_bytes at the smallest scale (1/16 of the initial linear size); increase max_bytes or request a text snapshot"
            }
            // The bare form is only produced when the grant selected for this
            // action changed before it was committed. Nothing about what a new
            // grant must cover is known here, and a retry re-runs selection,
            // whose refusal (if any) names the exact grant to open.
            Self::AuthorizationDenied { .. } => {
                "The person's permission changed while this call was starting, so nothing was done. Call again once. If it's refused again, that reply says what to ask for."
            }
            Self::EmbeddedLocalPage { .. } => {
                refusal_text::for_code("embedded_local_page").expect("a text for this reason")
            }
            Self::AuthorizationNoGrantForAction {
                attempted_origin,
                required,
            }
            | Self::AuthorizationSeverityInsufficient {
                attempted_origin,
                required,
                ..
            }
            | Self::AuthorizationOriginScope {
                attempted_origin,
                required,
                ..
            }
            | Self::HazardNotDisclosed {
                attempted_origin,
                required,
                ..
            } => grant_remedy(attempted_origin, *required),
            Self::NavigationPolicyRejected { .. } => {
                "Only http and https pages can be opened here. Call navigate with a full address such as https://example.com."
            }
            Self::NavigationFailed { .. } => {
                "Chrome couldn't open the page: see detail.error_text. Check the address. If it's right, the site may be down: tell the person."
            }
            Self::PageNavigatedDuringRead { .. } => {
                "read the page again with snapshot or screenshot; if it stays on detail.live_origin, that read needs open_grant for detail.live_origin first"
            }
            Self::NotSettled { .. } => {
                "take a snapshot to re-observe the page before depending on its current state"
            }
            Self::PageKeptChanging => "The page kept changing while its picture was taken, so there is no picture. Wait a moment and take the screenshot again, or take a snapshot to read the page.",
            Self::BrowserCrashed => {
                "The browser crashed. Call launch to start a new one, then navigate to the page again. If it crashes again on the same page, tell the person."
            }
            Self::Internal { .. } => {
                "This tool hit an internal error, so it isn't certain what was done. Take a snapshot before you act again. If the same call fails again, stop and tell the person, with the code below."
            }
            Self::SessionStateUnavailable => {
                "The state of the browser can't be read until Browser and Computer Use restarts. Repeating the call won't help. Tell the person to restart it with `ck module restart cerebellum`."
            }
            Self::FillRefused(refusal) => refusal.remedy(),
        }.into()
    }

    pub(super) fn detail(&self) -> Option<Value> {
        Some(match self {
            Self::TargetMoved => json!({"dispatched":false}),
            Self::TargetChanged { focused: false, .. } => json!({"dispatched":false}),
            Self::TargetChanged { focused: true, .. } => {
                json!({"dispatched":true,"step":"dispatch"})
            }
            Self::ClickUnconfirmed => json!({"dispatched":true,"step":"dispatch"}),
            Self::ClosedDuringNavigation => json!({"dispatched":true,"step":"navigate"}),
            Self::InvalidRequest { field, reason_code }
                if *reason_code == "path_abandons_custody" =>
            {
                json!({
                    "field": field,
                    "reason_code": reason_code,
                    "reason": "writing authenticated-session pixels to a caller-chosen path abandons custody: outside the retention machinery, with no eviction and no audit of where they went",
                })
            }
            Self::InvalidRequest { field, reason_code } => {
                json!({"field":field,"reason_code":reason_code})
            }
            Self::TypeField { reason_code, .. } => {
                json!({"field":"ref","reason_code":reason_code})
            }
            Self::NavigateNotReady {
                reason_code,
                navigation_sent,
            } => json!({"reason_code":reason_code,"navigation_sent":navigation_sent}),
            Self::TypeNotReady(reason_code, command_sent) => {
                typing::type_not_ready_detail(reason_code, *command_sent)
            }
            Self::CommandTimeout { step, command_sent } => {
                json!({"reason_code":"command_deadline_expired","step":step,"command_sent":command_sent})
            }
            Self::CdpStepFailure { step } | Self::ZoomStepFailure { step } => {
                json!({"reason_code":"cdp_failure","step":step})
            }
            Self::StaleSnapshot { reason_code } => json!({"reason_code":reason_code}),
            Self::PageChangedSinceSnapshot {
                snapshot_origin,
                live_origin,
            } => json!({
                "reason_code":"page_changed_since_snapshot",
                "snapshot_origin":snapshot_origin,
                "live_origin":live_origin,
            }),
            Self::RefNotFound { reference } => json!({"ref":reference}),
            Self::RefAmbiguous { candidate_count } => json!({"candidates":candidate_count}),
            Self::InvalidCoordinates { reason } => {
                json!({"reason_code":reason.reason_code()})
            }
            Self::ImageTooLarge { bytes, bound_bytes } => {
                json!({"bytes":bytes,"bound_bytes":bound_bytes})
            }
            Self::AuthorizationDenied { reason } => json!({"reason":reason}),
            Self::AuthorizationOriginScope {
                attempted_origin,
                granted_origins,
                required,
                required_hazards,
            } => {
                let mut detail = grant_requirement_detail(
                    "origin_scope",
                    attempted_origin,
                    *required,
                    required_hazards,
                );
                detail["granted_origins"] = json!(granted_origins);
                detail
            }
            Self::AuthorizationNoGrantForAction {
                attempted_origin,
                required,
            } => grant_requirement_detail(
                "no_grant",
                attempted_origin,
                *required,
                &Default::default(),
            ),
            Self::EmbeddedLocalPage {
                attempted_origin,
                required,
            } => grant_requirement_detail(
                "embedded_local_page",
                attempted_origin,
                *required,
                &Default::default(),
            ),
            Self::AuthorizationSeverityInsufficient {
                attempted_origin,
                required,
                granted_ceilings,
            } => {
                let mut detail = grant_requirement_detail(
                    "grant_severity_insufficient",
                    attempted_origin,
                    *required,
                    &Default::default(),
                );
                detail["granted_ceilings"] = Value::Array(
                    granted_ceilings
                        .iter()
                        .copied()
                        .map(severity_value)
                        .collect(),
                );
                detail
            }
            Self::HazardNotDisclosed {
                missing,
                classification_unavailable,
                attempted_origin,
                required,
                required_hazards,
            } => {
                let mut detail = grant_requirement_detail(
                    "hazard_not_disclosed",
                    attempted_origin,
                    *required,
                    required_hazards,
                );
                detail["missing_hazard"] = json!(missing.as_str());
                with_classification_unavailable(detail, classification_unavailable.as_ref())
            }
            Self::SeverityBelowFloor {
                required,
                classification_unavailable,
            } => with_classification_unavailable(
                json!({
                    "field":"severity",
                    "reason_code":"severity_below_floor",
                    "required":{
                        "tier":required.tier,
                        "credential":required.credential,
                        "financial":required.financial,
                    },
                }),
                classification_unavailable.as_ref(),
            ),
            Self::NotSettled {
                url_final,
                lifecycle,
                inflight_count,
                deadline_ms,
            } => {
                json!({"url_final":url_final,"lifecycle":lifecycle,"inflight_count":inflight_count,"deadline_ms":deadline_ms})
            }
            Self::NavigationPolicyRejected { reason_code } => json!({"reason_code":reason_code}),
            Self::NavigationFailed { error_text } => json!({"error_text":error_text}),
            Self::PageNavigatedDuringRead {
                authorized_origin,
                live_origin,
            } => json!({
                "reason_code":"page_navigated_during_read",
                "authorized_origin":authorized_origin,
                "live_origin":live_origin,
            }),
            Self::Internal { reason_code } => json!({"reason_code":reason_code.as_str()}),
            Self::NoSession => {
                json!({"reason_code":"no_session","reason":"no browser session is open"})
            }
            Self::WindowClosed => json!({"reason_code":"window_closed"}),
            Self::BrowserLaunchPending => json!({"reason_code":"browser_launch_pending"}),
            Self::HumanInControl { .. }
            | Self::SessionStateUnavailable
            | Self::PageKeptChanging => return None,
            Self::ClassificationUnavailable(reason) => {
                json!({"classification_unavailable":reason.reason_code(), "classification_unavailable_facts":reason.facts()})
            }
            Self::Intercepted(detail) => click::intercepted_detail(detail),
            Self::ElementIntercepted => {
                json!({"hit_role":null,"hit_name":null,"hit_inside_target":null,"reason_code":"click_position_unavailable"})
            }
            Self::OutsideViewportAfterScroll { refusal } => {
                viewport_refusal_detail("outside_viewport_after_scroll", *refusal)
            }
            Self::PointOutsideViewport { refusal } => {
                viewport_refusal_detail("point_outside_viewport", *refusal)
            }
            Self::BrowserCrashed => json!({"reason_code":"browser_crashed"}),
            Self::FillRefused(refusal) => refusal.detail(),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BrowserError {
    InvalidRequest {
        field: String,
        reason_code: &'static str,
    },
    TypeField {
        reason_code: &'static str,
        input_type: String,
    },
    NoSession,
    WindowClosed,
    BrowserLaunchPending,
    HumanInControl {
        origin: String,
        expires_in_ms: u64,
    },
    StaleSnapshot {
        reason_code: &'static str,
    },
    /// The page no longer shows the document the addressed snapshot or
    /// screenshot was taken from, so its refs or pixels name nothing there.
    PageChangedSinceSnapshot {
        snapshot_origin: String,
        live_origin: String,
    },
    RefNotFound {
        reference: String,
    },
    RefAmbiguous {
        candidate_count: usize,
    },
    ElementIntercepted,
    TargetMoved,
    TargetChanged {
        remedy: String,
        focused: bool,
    },
    ClickUnconfirmed,
    ClosedDuringNavigation,
    Intercepted(Value),
    ClassificationUnavailable(ClassificationUnavailable),
    OutsideViewportAfterScroll {
        refusal: crate::browser_session::ViewportRefusal,
    },
    PointOutsideViewport {
        refusal: crate::browser_session::ViewportRefusal,
    },
    InvalidCoordinates {
        reason: InvalidCoordinatesReason,
    },
    ImageTooLarge {
        bytes: usize,
        bound_bytes: usize,
    },
    AuthorizationDenied {
        reason: &'static str,
    },
    /// Grants reach the severity but none names the attempted origin.
    /// `required` and `required_hazards` are what a grant for that origin
    /// must cover, so the reply can name the grant that admits the retry.
    AuthorizationOriginScope {
        attempted_origin: String,
        granted_origins: Vec<String>,
        required: cerebellum_permissions::authorization::Severity,
        required_hazards: std::collections::BTreeSet<HazardClass>,
    },
    /// The conversation holds no grant. Reported as `no_grant`, with the
    /// origin and severity a grant must cover to admit this action.
    AuthorizationNoGrantForAction {
        attempted_origin: String,
        required: cerebellum_permissions::authorization::Severity,
    },
    /// A picture would show an embedded page of the local network, and what allows
    /// reading the page itself doesn't cover that.
    EmbeddedLocalPage {
        attempted_origin: String,
        required: cerebellum_permissions::authorization::Severity,
    },
    /// The page's visible area changed during a picture, or embedded frames appeared
    /// during the last one and nobody knows what they showed, so no picture is used.
    PageKeptChanging,
    /// The conversation holds grants, but no ceiling reaches the severity this
    /// action needs.
    AuthorizationSeverityInsufficient {
        attempted_origin: String,
        required: cerebellum_permissions::authorization::Severity,
        granted_ceilings: Vec<cerebellum_permissions::authorization::Severity>,
    },
    HazardNotDisclosed {
        missing: HazardClass,
        /// Why the target had no classification, when that is what made the
        /// hazard unverified. `None` for a classified target.
        classification_unavailable: Option<ClassificationUnavailable>,
        /// The origin, severity and every hazard a grant must cover to admit
        /// this action; `missing` alone can leave another one uncovered.
        attempted_origin: String,
        required: cerebellum_permissions::authorization::Severity,
        required_hazards: std::collections::BTreeSet<HazardClass>,
    },
    /// The requested severity is under the action's floor. `required` is the
    /// value the authorization check computed for this target.
    SeverityBelowFloor {
        required: cerebellum_permissions::authorization::Severity,
        classification_unavailable: Option<ClassificationUnavailable>,
    },
    NavigationPolicyRejected {
        reason_code: &'static str,
    },
    NavigationFailed {
        error_text: String,
    },
    /// A page read was authorized for `authorized_origin`, and by the time the
    /// capture returned the page showed a document from `live_origin`. The
    /// captured content is withheld because no grant was consulted for it.
    PageNavigatedDuringRead {
        authorized_origin: String,
        live_origin: String,
    },
    NotSettled {
        url_final: Option<String>,
        lifecycle: Vec<String>,
        inflight_count: u64,
        deadline_ms: u64,
    },
    NavigateNotReady {
        reason_code: &'static str,
        navigation_sent: bool,
    },
    TypeNotReady(&'static str, Option<bool>),
    CommandTimeout {
        step: String,
        command_sent: bool,
    },
    CdpStepFailure {
        step: String,
    },
    ZoomStepFailure {
        step: String,
    },
    BrowserCrashed,
    Internal {
        reason_code: FailureCode,
    },
    /// The browser session table's lock is poisoned, so whether a session
    /// exists is unknown and no browser action can be admitted.
    SessionStateUnavailable,
    /// A refusal of `browser.fill_login`, or of a read of a tab holding a
    /// filled login.
    FillRefused(fill::FillRefusal),
}
