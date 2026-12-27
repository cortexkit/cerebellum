use super::*;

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
    ClickUnconfirmed,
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
        required: crate::authorization::Severity,
        required_hazards: std::collections::BTreeSet<HazardClass>,
    },
    /// The conversation holds no grant. Reported as `no_grant`, with the
    /// origin and severity a grant must cover to admit this action.
    AuthorizationNoGrantForAction {
        attempted_origin: String,
        required: crate::authorization::Severity,
    },
    /// A picture would show an embedded page of the local network, and what allows
    /// reading the page itself doesn't cover that.
    EmbeddedLocalPage {
        attempted_origin: String,
        required: crate::authorization::Severity,
    },
    /// The page's visible area changed during a picture, or embedded frames appeared
    /// during the last one and nobody knows what they showed, so no picture is used.
    PageKeptChanging,
    /// The conversation holds grants, but no ceiling reaches the severity this
    /// action needs.
    AuthorizationSeverityInsufficient {
        attempted_origin: String,
        required: crate::authorization::Severity,
        granted_ceilings: Vec<crate::authorization::Severity>,
    },
    HazardNotDisclosed {
        missing: HazardClass,
        /// Why the target had no classification, when that is what made the
        /// hazard unverified. `None` for a classified target.
        classification_unavailable: Option<ClassificationUnavailable>,
        /// The origin, severity and every hazard a grant must cover to admit
        /// this action; `missing` alone can leave another one uncovered.
        attempted_origin: String,
        required: crate::authorization::Severity,
        required_hazards: std::collections::BTreeSet<HazardClass>,
    },
    /// The requested severity is under the action's floor. `required` is the
    /// value the authorization check computed for this target.
    SeverityBelowFloor {
        required: crate::authorization::Severity,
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
