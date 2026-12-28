//! Identity facts accepted on a route bind and the profile-boundary policy.
//!
//! Cerebellum consumes identity from the daemon-accepted bind facts. It does not
//! inspect tool request bodies for identity and it does not mint identity:
//! - **conversation-key** is derived from the stamp for runner and flow routes,
//!   and uses `BindIdentity::session` on legacy routes.
//! - **agentProjectId** and **sessionKind** are stamped admission facts.
//! - **principal** is the daemon-stamped bind fact.
//! - **effective capability scope** is the admitted capability scope.
//!
//! Profile resolution is policy only. This module intentionally does not open a
//! browser, a profile registry, or profile storage.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use subc_protocol::{BindIdentity, Principal, RouteTarget};

/// The supervisor-stamped session kind, read verbatim from the bind facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Primary,
    Subagent,
    Ephemeral,
}

impl SessionKind {
    /// Parse a session-kind string stamped on the bind. Returns `None` for an
    /// unknown value; callers can choose a fail-closed or compatibility policy.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(kind: &str) -> Option<Self> {
        match kind {
            "primary" => Some(Self::Primary),
            "subagent" => Some(Self::Subagent),
            "ephemeral" => Some(Self::Ephemeral),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Subagent => "subagent",
            Self::Ephemeral => "ephemeral",
        }
    }
}

/// The profile disposition for a session kind, per the boundary policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileDisposition {
    Durable,
    Disposable,
    None,
}

impl ProfileDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Durable => "durable",
            Self::Disposable => "disposable",
            Self::None => "none",
        }
    }

    pub fn for_session_kind(kind: SessionKind) -> Self {
        match kind {
            SessionKind::Primary => Self::Durable,
            SessionKind::Subagent => Self::Disposable,
            SessionKind::Ephemeral => Self::None,
        }
    }
}

/// The logical key used by the future profile-storage slice.
///
/// The key is deliberately a value type rather than a handle to storage. The
/// identity slice only computes this key; it never resolves or opens a profile.
pub type LogicalProfileKey = (String, String);

/// The result of the profile-boundary policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileResolution {
    pub profile_disposition: ProfileDisposition,
    pub profile_name: Option<String>,
    pub logical_profile_key: Option<LogicalProfileKey>,
}

impl ProfileResolution {
    fn for_identity(
        identity: &RouteIdentity,
        logical_profile_key: Option<LogicalProfileKey>,
    ) -> Self {
        match identity.profile_disposition {
            ProfileDisposition::Durable => Self {
                profile_disposition: ProfileDisposition::Durable,
                profile_name: Some("default".to_string()),
                logical_profile_key,
            },
            ProfileDisposition::Disposable => Self {
                profile_disposition: ProfileDisposition::Disposable,
                profile_name: Some("default".to_string()),
                logical_profile_key,
            },
            ProfileDisposition::None => Self {
                profile_disposition: ProfileDisposition::None,
                profile_name: None,
                logical_profile_key: None,
            },
        }
    }
}

/// The three identity facts read from a route bind, plus the resolved
/// disposition used by capability policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteIdentity {
    /// The conversation key, read from the accepted route identity.
    pub conversation_key: String,
    /// The durable profile owner, read verbatim from accepted bind facts.
    /// Empty when no agent project was admitted.
    pub agent_project_id: String,
    /// The supervisor-stamped session kind.
    pub session_kind: SessionKind,
    /// The resolved profile disposition for this session kind.
    pub profile_disposition: ProfileDisposition,
    /// The request being served under this identity, marked when a plane
    /// commits a dispatch for it. A route's stored identity carries a detached
    /// one; the tool handler gives each request's copy its own.
    pub witness: crate::dispatch_witness::DispatchWitness,
    /// The caller behind the request being served, when another module
    /// relayed it, so the audit records written for it can name that caller.
    /// A route's stored identity carries none; the tool handler sets it on
    /// each request's copy. Attribution only: no admission, grant or call-key
    /// decision reads it.
    pub origin: crate::journal::CallOriginRecord,
}

impl RouteIdentity {
    /// Build identity from a bind without admission extensions.
    ///
    /// This compatibility constructor supports older wire fixtures that do not
    /// include daemon-accepted admission facts. New route handling should use
    /// [`Self::from_accepted_bind`], which consumes those facts.
    pub fn from_bind(identity: &BindIdentity, principal: &Option<Principal>) -> Self {
        Self::from_accepted_bind(identity, principal, None)
    }

    /// Read identity from the accepted bind facts. `admission_facts` is already
    /// carried by the daemon's `route.bind`; tool request bodies are not involved.
    pub fn from_accepted_bind(
        identity: &BindIdentity,
        _principal: &Option<Principal>,
        admission_facts: Option<&Value>,
    ) -> Self {
        let conversation_key = identity.session.clone();
        let agent_project_id = admitted_agent_project_id(admission_facts)
            .unwrap_or_default()
            .to_owned();
        let session_kind = session_kind_from_facts(admission_facts);
        let profile_disposition = ProfileDisposition::for_session_kind(session_kind);
        Self {
            conversation_key,
            agent_project_id,
            session_kind,
            profile_disposition,
            witness: crate::dispatch_witness::DispatchWitness::detached(),
            origin: crate::journal::CallOriginRecord::Absent,
        }
    }

    /// Compute the logical profile key without opening profile storage.
    pub fn logical_profile_key(&self) -> Option<LogicalProfileKey> {
        if self.agent_project_id.is_empty() {
            return None;
        }
        match self.profile_disposition {
            ProfileDisposition::Durable => {
                Some((self.agent_project_id.clone(), "default".to_string()))
            }
            ProfileDisposition::Disposable => {
                Some((self.agent_project_id.clone(), self.conversation_key.clone()))
            }
            ProfileDisposition::None => None,
        }
    }

    /// Resolve the logical profile boundary without opening profile storage.
    pub fn resolve_profile(&self) -> ProfileResolution {
        let logical_profile_key = self.logical_profile_key();
        #[cfg(any(test, feature = "test-observer"))]
        record_test_observation(self, logical_profile_key.clone());
        ProfileResolution::for_identity(self, logical_profile_key)
    }
}

/// Which of this module's advertised surfaces a route reaches.
///
/// The daemon binds a route to one surface, and the two this module could serve
/// take DIFFERENT REQUEST ENVELOPES: a tool call carries `{name, arguments}`
/// while a management operation carries `{method, params}`. So a request cannot
/// be parsed until the surface is known.
///
/// Retained from the bind rather than inferred from the request, because
/// inferring it means accepting whichever envelope a body happens to resemble —
/// and a caller could then reach a management operation by sending a tool-shaped
/// body, or the reverse. Which surface a caller reached is the daemon's
/// statement, and it belongs to the route rather than to any request on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteSurface {
    /// The internal agent-data participant, never an agent tool.
    AgentData,
    /// The internal ability package consumer, never an agent tool.
    CatalogConsumer,
    /// Tool calls.
    Tools,
    /// Management operations.
    Management,
    /// A surface this module does not advertise.
    ///
    /// Kept as a value rather than refused at bind, so a request arriving on
    /// such a route is refused with the surface named. Treating it as either of
    /// the others would serve one surface's callers from the other's envelope.
    Unsupported,
}

impl RouteSurface {
    /// Read the surface from the target the daemon bound.
    pub fn from_target(target: &RouteTarget) -> Self {
        match target {
            RouteTarget::ToolProvider { .. } => Self::Tools,
            RouteTarget::ManagementSurface { .. } => Self::Management,
            RouteTarget::InternalService {
                module_id,
                service_id,
            } if module_id == "cerebellum" && service_id == "agent-data" => Self::AgentData,
            RouteTarget::InternalService {
                module_id,
                service_id,
            } if module_id == "cerebellum" && service_id == "catalog-consumer" => {
                Self::CatalogConsumer
            }
            RouteTarget::InternalService { .. } => Self::Unsupported,
        }
    }
}

/// Why a route's attested facts do not admit a control operation.
///
/// One variant per REMEDY rather than per condition, because the remedy is
/// what a refused caller acts on. Two unattested facts with the same cause get
/// one variant: a route opened by anything other than the daemon's configured
/// admission carrier carries no admission facts at all, and naming only the
/// first missing fact would read as a carrier that stamped some and dropped one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlOperationRefusal {
    /// Neither fact is attested: the route did not come through the carrier.
    AdmissionFactsAbsent,
    /// Session kind is attested and project id is not: the carrier dropped it.
    AgentProjectIdUnattested,
    /// Project id is attested and session kind is not: the carrier dropped it.
    SessionKindUnattested,
    /// Both facts are attested and the carrier did not grant this operation.
    OperationNotGranted,
}

impl ControlOperationRefusal {
    /// Every variant, for callers that declare the reply vocabulary.
    pub const ALL: [Self; 4] = [
        Self::AdmissionFactsAbsent,
        Self::AgentProjectIdUnattested,
        Self::SessionKindUnattested,
        Self::OperationNotGranted,
    ];

    /// The wire reason code.
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::AdmissionFactsAbsent => "admission_facts_absent",
            Self::AgentProjectIdUnattested => "agent_project_id_unattested",
            Self::SessionKindUnattested => "session_kind_unattested",
            Self::OperationNotGranted => "operation_not_granted",
        }
    }

    /// What the refused caller does next.
    pub const fn remedy(self) -> &'static str {
        match self {
            Self::AdmissionFactsAbsent => {
                "this route carries no admission facts: they are stamped only when the daemon's \
                 configured admission carrier opens the route, so a route opened any other way \
                 cannot perform control operations; call through the carrier"
            }
            Self::AgentProjectIdUnattested => {
                "the admission carrier stamped this route without agentProjectId; a caller cannot \
                 supply it, so report this to whoever operates the carrier"
            }
            Self::SessionKindUnattested => {
                "the admission carrier stamped this route without sessionKind; a caller cannot \
                 supply it, so report this to whoever operates the carrier"
            }
            Self::OperationNotGranted => {
                "the admission carrier did not grant this operation on this route; its \
                 browserControlOperations list must include it"
            }
        }
    }
}

/// Facts retained after a route bind has passed principal admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedBindFacts {
    pub identity: RouteIdentity,
    pub principal: Option<Principal>,
    /// Operator app and peer build stamped by the daemon on the bind envelope.
    pub operator_app: Option<subc_protocol::peer::OperatorApp>,
    pub peer_build: Option<String>,
    /// True only when the project id is daemon-vouched: either the bind's
    /// admission facts carried `agentProjectId` (stamped by the daemon's
    /// configured carrier, never by the caller), or an authorized scope stamp
    /// admitted for this route named it as `agent_id` (see [`Self::flow_id`]).
    /// Caller-supplied bind metadata never counts.
    pub agent_project_id_attested: bool,
    /// Permits durable browser profiles and reading or offering standing browser
    /// and persistent application grants for the attested agent.
    pub acts_as_agent: bool,
    /// True only when daemon facts or an eligible scope identify the session kind; the
    /// compatibility default to `primary` is not attested and therefore must not
    /// authorize durable storage.
    pub session_kind_attested: bool,
    /// Exact control-operation identifiers admitted by daemon authority.
    pub control_operations: Vec<String>,
    /// `None` means the legacy bind had no explicit scope and receives the
    /// module's first-party default. `Some(empty)` is an explicitly empty scope.
    pub effective_capability_scope: Option<Vec<String>>,
    /// Reverse-request families the consumer declared it can service, such as
    /// asking a human a question.
    ///
    /// A DECLARATION, NOT A GRANT, and the distinction decides how it may be
    /// used. The consumer states this about itself and nothing verifies it, so
    /// its presence is not evidence that anyone is listening — a consumer that
    /// over-declares produces a question nobody answers. It may therefore be
    /// read to decide whether asking is worth attempting, and never to conclude
    /// that an unanswered question means refusal.
    ///
    /// Absent means no capability rather than an unknown one, so a bind that
    /// omits it is treated exactly as one that declares nothing.
    pub consumer_capabilities: Vec<String>,
    /// Which surface this route reaches, so a request on it is parsed as the
    /// envelope that surface uses rather than as whichever one it resembles.
    pub surface: RouteSurface,
    /// The session scope the daemon stamped on this route's bind, if it was
    /// opened under one. The daemon's word, fixed for the route's life: a
    /// change that revokes authority closes the route instead. Never read from
    /// a request body. `None` for a route opened without a scope, which is
    /// served exactly as routes were before scopes existed.
    pub scope: Option<subc_protocol::scope::ScopeStamp>,
    /// Execution mode stamped by the daemon, never chosen by tool arguments.
    pub call_mode: subc_protocol::call_mode::CallMode,
    /// The provider-admitted head route a codemode run borrows. The carrier
    /// chooses the run bind's session id; only this head route may select the
    /// browser session, handle tables and execution lane used by the run.
    pub codemode_head: Option<Box<AcceptedBindFacts>>,
    /// The flow's id, fixed at bind time and retained only for an admitted carrier.
    ///
    /// A **flow** is an unattended workflow that the Basal module runs on an
    /// agent's behalf, with no person available to answer a consent question.
    /// The scope stamp's `agent_id` identifies the agent, if any, and is distinct
    /// from the module that owns the scope. The daemon stamps `owner_authorized`
    /// when that module has authority to publish the flow identity. The
    /// **carrier** is the module that opened the route; it must be `reserved:basal`.
    pub flow_id: Option<String>,
    /// The Connected Devices peer behind this route, classified once at bind by
    /// [`PairedBind::classify`]. `None` on every route Callosum did not open for a paired
    /// device, including any route whose harness merely resembles one.
    pub paired_device: Option<PairedDevice>,
    pub history_device: Option<HistoryDevice>,
    /// Callosum opened this route for itself, to deliver signed permission
    /// records. Set only from [`PairedBind::RecordCarrier`].
    pub record_carrier: bool,
}

/// The module the daemon names as the opener of every Connected Devices route.
pub const PAIRED_DEVICE_CARRIER: &str = "callosum";

/// A paired device that Callosum relays onto this module's management surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairedDevice {
    /// A phone whose production build the daemon attested with `peer_build`.
    ProductionPhone,
    /// A phone without that attestation, such as a development build.
    UnprovenPhone,
    /// A paired Alfonso app on another computer. The daemon attests builds
    /// only for phones, so an app never carries `peer_build`.
    App,
}

/// Names the device in Approvals' history; no decision may depend on it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HistoryDevice([u8; 32]);

impl HistoryDevice {
    fn parse(id: &str) -> Option<Self> {
        let bytes: [u8; 32] = id.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            .then_some(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("validated hexadecimal digits")
    }
}

impl std::fmt::Debug for HistoryDevice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HistoryDevice(..)")
    }
}

/// The harness and session of the route on which Callosum delivers signed
/// permission records to a module.
pub const RECORD_CARRIER_HARNESS: &str = "callosum-fleet";
pub const RECORD_CARRIER_SESSION: &str = "callosum-fleet-guard";

/// What a route bind says about a paired device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairedBind {
    /// Not opened by Callosum, so no paired device; the harness is ignored.
    NotPaired,
    /// Opened by Callosum for this kind of paired device.
    Device(PairedDevice, HistoryDevice),
    /// Opened by Callosum for itself, to deliver signed permission records.
    /// It stands for no device and may call only the operations for that.
    RecordCarrier,
    /// Opened by Callosum with an identity that names no admitted device, or
    /// alongside facts a paired-device route never carries. Refuse the bind.
    Refused,
}

impl PairedBind {
    /// Classify a management-surface bind from the daemon-stamped principal,
    /// the bind identity's harness and the daemon's peer stamps.
    ///
    /// The harness is caller-supplied, so it counts only on a route the daemon
    /// says Callosum opened; from any other principal it classifies nothing.
    /// From Callosum it must be `fed-phone:` or `fed-app:` followed by exactly
    /// 32 lowercase hex digits. A phone is a production phone only with the
    /// daemon's exact `production` stamp, and any other stamp value counts as
    /// absent, as the protocol specifies. An app carrying any build stamp, a
    /// route carrying an operator app or a session scope, or a harness of any
    /// other shape is refused rather than read as some weaker device.
    ///
    /// The one other identity that Callosum uses names no device: its own route
    /// for signed permission records, with exactly [`RECORD_CARRIER_HARNESS`]
    /// and [`RECORD_CARRIER_SESSION`] and without a build stamp.
    ///
    /// `peer` is the result of [`Self::peer_stamps`]; `None` means the stamps
    /// could not be read strictly, which refuses a Callosum bind rather than
    /// reading it as a device without stamps.
    pub fn classify(
        principal: &Option<Principal>,
        identity: &BindIdentity,
        peer: Option<&subc_protocol::peer::RouteBindPeer>,
        scope: Option<&subc_protocol::scope::ScopeStamp>,
    ) -> Self {
        if !matches!(principal, Some(Principal::Reserved { module_id }) if module_id == PAIRED_DEVICE_CARRIER)
        {
            return Self::NotPaired;
        }
        let Some(peer) = peer else {
            return Self::Refused;
        };
        if scope.is_some() || peer.operator_app.is_some() {
            return Self::Refused;
        }
        let harness = identity.harness.as_str();
        let peer_build = peer.peer_build.as_deref();
        if let Some(device) = harness
            .strip_prefix("fed-phone:")
            .and_then(HistoryDevice::parse)
        {
            Self::Device(
                if peer_build == Some(subc_protocol::BUILD_CLASS_PRODUCTION) {
                    PairedDevice::ProductionPhone
                } else {
                    PairedDevice::UnprovenPhone
                },
                device,
            )
        } else if let Some(device) = harness
            .strip_prefix("fed-app:")
            .filter(|_| peer_build.is_none())
            .and_then(HistoryDevice::parse)
        {
            Self::Device(PairedDevice::App, device)
        } else if harness == RECORD_CARRIER_HARNESS
            && identity.session == RECORD_CARRIER_SESSION
            && peer_build.is_none()
        {
            Self::RecordCarrier
        } else {
            Self::Refused
        }
    }

    /// Read the daemon's peer stamps from a `route.bind` body strictly.
    ///
    /// A paired desktop app has its own harness and no phone build stamp.
    /// A malformed stamp must never satisfy that absence check.
    /// `None` when the body is not a JSON object, when a stamp has the wrong
    /// type or appears twice, or when a stamp is present as `null`: the daemon
    /// omits a stamp it does not send and never sends `null`. A key that is
    /// simply missing still reads as absent.
    pub fn peer_stamps(body: &[u8]) -> Option<subc_protocol::peer::RouteBindPeer> {
        const STAMPS: [&str; 4] = ["observed_peer", "operator_app", "caller", "peer_build"];
        let fields: serde_json::Map<String, Value> = serde_json::from_slice(body).ok()?;
        if STAMPS
            .iter()
            .any(|key| fields.get(*key).is_some_and(Value::is_null))
        {
            return None;
        }
        // The typed decode refuses a wrong type or a repeated stamp; the map
        // above keeps only one of two repeated keys and cannot see them.
        serde_json::from_slice(body).ok()
    }

    /// The classified device, if the bind names one.
    pub fn device(self) -> Option<PairedDevice> {
        match self {
            Self::Device(device, _) => Some(device),
            Self::NotPaired | Self::RecordCarrier | Self::Refused => None,
        }
    }

    pub fn history_device(self) -> Option<HistoryDevice> {
        match self {
            Self::Device(_, device) => Some(device),
            Self::NotPaired | Self::RecordCarrier | Self::Refused => None,
        }
    }
}

impl AcceptedBindFacts {
    pub fn from_bind(
        identity: &BindIdentity,
        principal: Option<Principal>,
        admission_facts: Option<&Value>,
        consumer_capabilities: Option<&[String]>,
        target: &RouteTarget,
    ) -> Self {
        Self {
            identity: RouteIdentity::from_accepted_bind(identity, &principal, admission_facts),
            principal,
            operator_app: None,
            peer_build: None,
            agent_project_id_attested: admitted_agent_project_id(admission_facts).is_some(),
            acts_as_agent: admitted_agent_project_id(admission_facts).is_some(),
            session_kind_attested: admitted_session_kind(admission_facts).is_some(),
            control_operations: control_operations_from_facts(admission_facts),
            // A bind carrying a malformed scope or one under a retired name is
            // refused before it is retained (see `admission_facts_refusal`). Should any caller
            // build facts from such a bind without that check, the scope is
            // taken as explicitly empty rather than absent: absent means the
            // permissive default, and a scope the carrier meant to restrict
            // must never widen into it.
            effective_capability_scope: if misplaced_capability_scope_key(admission_facts).is_some()
            {
                Some(Vec::new())
            } else {
                effective_capability_scope_from_facts(admission_facts)
                    .unwrap_or_else(|()| Some(Vec::new()))
            },
            consumer_capabilities: consumer_capabilities.unwrap_or_default().to_vec(),
            surface: RouteSurface::from_target(target),
            scope: None,
            call_mode: subc_protocol::call_mode::CallMode::Classic,
            codemode_head: None,
            flow_id: None,
            paired_device: None,
            history_device: None,
            record_carrier: false,
        }
    }

    /// Attach the scope stamp the daemon put on the bind (`None` for a route
    /// opened without a scope).
    pub fn with_scope(mut self, scope: Option<subc_protocol::scope::ScopeStamp>) -> Self {
        if let Some(stamp) = scope
            .as_ref()
            .filter(|stamp| flow_carrier_admitted(stamp, &self.principal))
        {
            self.flow_id = stamp.attributes.flow_id.clone();
            self.identity.conversation_key = flow_conversation_key(stamp)
                .expect("an admitted flow carrier has a stamped flow id");
            // Bind admission facts identify the carrier, not the agent the flow
            // may act for. Discard them and use only the scope's agent identity.
            self.identity.agent_project_id.clear();
            self.identity.profile_disposition = ProfileDisposition::None;
            self.agent_project_id_attested = false;
            self.session_kind_attested = false;
            self.acts_as_agent = false;
            self.control_operations.clear();
        }
        if let Some(stamp) = scope.as_ref().filter(|stamp| {
            self.surface == RouteSurface::Tools
                && runner_head_scope_admitted(stamp, &self.principal)
        }) {
            // The runner supplies BindIdentity::session. Using it here would
            // let one chat select another chat's browser or permissions.
            self.identity.conversation_key = runner_conversation_key(stamp);
        }
        if let Some(stamp) = scope
            .as_ref()
            .filter(|stamp| scope_admission_eligible(stamp, &self.principal, self.surface))
        {
            if let Some(agent) = stamp
                .attributes
                .agent_id
                .as_ref()
                .filter(|_| self.flow_id.is_none() || stamp.attributes.delegates)
            {
                self.identity.agent_project_id = agent.clone();
                // A run's ephemeral lifetime does not change the head browser's
                // storage identity. Its bind still names the head conversation.
                if stamp.attributes.run_id.is_none() {
                    self.identity.session_kind = session_kind_from_scope(stamp.kind);
                }
                self.identity.profile_disposition = if !stamp.attributes.delegates
                    && self.identity.session_kind == SessionKind::Primary
                {
                    ProfileDisposition::None
                } else {
                    ProfileDisposition::for_session_kind(self.identity.session_kind)
                };
                self.agent_project_id_attested = true;
                self.session_kind_attested = true;
                self.acts_as_agent = stamp.attributes.delegates;
                self.control_operations = match if stamp.attributes.run_id.is_some() {
                    match self.identity.session_kind {
                        SessionKind::Primary => subc_protocol::scope::ScopeKind::Head,
                        SessionKind::Subagent => subc_protocol::scope::ScopeKind::Worker,
                        SessionKind::Ephemeral => subc_protocol::scope::ScopeKind::Ephemeral,
                    }
                } else {
                    stamp.kind
                } {
                    subc_protocol::scope::ScopeKind::Head
                    | subc_protocol::scope::ScopeKind::Worker => {
                        ["browser.launch", "browser.status", "browser.close"]
                            .map(String::from)
                            .to_vec()
                    }
                    _ => Vec::new(),
                };
            }
        }
        self.scope = scope;
        self
    }

    /// Why these admission facts must refuse the bind outright, if they must.
    ///
    /// The route is not bound at all when this returns a refusal, so nothing on
    /// it is served.
    pub fn admission_facts_refusal(
        admission_facts: Option<&Value>,
    ) -> Option<AdmissionFactsRefusal> {
        if let Some(key) = misplaced_capability_scope_key(admission_facts) {
            return Some(AdmissionFactsRefusal::CapabilityScopeMisspelled { key });
        }
        effective_capability_scope_from_facts(admission_facts)
            .err()
            .map(|()| AdmissionFactsRefusal::CapabilityScopeMalformed)
    }

    /// Refuse a bind when its eligible scope stamp and daemon admission facts
    /// name different agents or session kinds, rather than choosing one claim.
    pub fn scope_facts_refusal(
        principal: &Option<Principal>,
        scope: Option<&subc_protocol::scope::ScopeStamp>,
        facts: Option<&Value>,
        surface: RouteSurface,
    ) -> Option<AdmissionFactsRefusal> {
        let stamp = scope.filter(|stamp| scope_admission_eligible(stamp, principal, surface))?;
        let agent = stamp.attributes.agent_id.as_deref()?;
        if admitted_agent_project_id(facts).is_some_and(|fact| fact != agent) {
            return Some(AdmissionFactsRefusal::ScopeFactsConflict {
                field: "agentProjectId",
            });
        }
        if stamp.attributes.run_id.is_none()
            && admitted_session_kind(facts)
                .is_some_and(|kind| kind != session_kind_from_scope(stamp.kind))
        {
            return Some(AdmissionFactsRefusal::ScopeFactsConflict {
                field: "sessionKind",
            });
        }
        None
    }

    /// Consumer declarations retained from the daemon's accepted route bind.
    /// An absent or empty list declares no reverse requests or result readers.
    pub fn consumer_capabilities(&self) -> Option<&[String]> {
        (!self.consumer_capabilities.is_empty()).then_some(self.consumer_capabilities.as_slice())
    }

    /// Whether daemon-attested bind facts admit this control operation. Caller
    /// request fields cannot substitute for missing identity or authority facts.
    pub fn allows_control_operation(&self, operation: &str) -> bool {
        self.control_operation_refusal(operation).is_none()
    }

    /// A missing scoped identity must be repaired by the scope owner, not by
    /// adding caller-controlled request fields or enabling a legacy carrier.
    pub fn control_refusal_remedy(&self, refusal: ControlOperationRefusal) -> &'static str {
        if self.scope.is_some() && !self.agent_project_id_attested {
            "this scoped route has no attested agent; ask the agent's orchestrator to open a non-flow scope with agent_id under its authorized owner, or use a route with daemon admission facts"
        } else {
            refusal.remedy()
        }
    }

    /// Which attested fact fails to admit this control operation, if any.
    ///
    /// Three independent facts decide admission, and a single boolean hides the
    /// one thing a refused caller needs: whether to change how the route is
    /// opened, or report a defect in whatever opened it. Without a reason on
    /// the reply, the only record of which fact failed is the daemon's log,
    /// which a caller cannot read.
    pub fn control_operation_refusal(&self, operation: &str) -> Option<ControlOperationRefusal> {
        match (self.agent_project_id_attested, self.session_kind_attested) {
            (false, false) => return Some(ControlOperationRefusal::AdmissionFactsAbsent),
            (false, true) => return Some(ControlOperationRefusal::AgentProjectIdUnattested),
            (true, false) => return Some(ControlOperationRefusal::SessionKindUnattested),
            (true, true) => {}
        }
        if self
            .control_operations
            .iter()
            .any(|allowed| allowed == operation)
        {
            None
        } else {
            Some(ControlOperationRefusal::OperationNotGranted)
        }
    }

    /// Whether this route's opener may make calls in a conversation's name.
    ///
    /// Requires an admitted flow/run carrier context, an authorized runner head
    /// stamp, or the orchestrator's principal. A caller-supplied conversation
    /// key or raw identity attribute never admits a caller to act in it.
    pub fn admits_session_calls(&self) -> bool {
        self.codemode_head.is_some()
            || self.flow_id.is_some()
            || self.is_runner_head_route()
            || crate::principal::admits_session_calls(&self.principal)
    }

    /// Whether this route was opened by the runner of an authorized head.
    pub fn is_runner_head_route(&self) -> bool {
        self.surface == RouteSurface::Tools
            && self
                .scope
                .as_ref()
                .is_some_and(|stamp| runner_head_scope_admitted(stamp, &self.principal))
    }

    /// Borrow only an already-admitted head, never identity supplied by Basal.
    /// Keep the run's principal, scope and result-reader declarations: those
    /// still govern call records, withdrawal and the reply to the carrier.
    pub fn with_codemode_head(mut self, head: &Self) -> Self {
        self.identity = head.identity.clone();
        self.agent_project_id_attested = head.agent_project_id_attested;
        self.session_kind_attested = head.session_kind_attested;
        self.acts_as_agent = head.acts_as_agent;
        self.control_operations = head.control_operations.clone();
        self.codemode_head = Some(Box::new(head.clone()));
        self
    }

    /// Consent and cursor attribution belong to the head, while cancellation
    /// and call records remain attached to the inbound run route.
    pub fn head_context(&self) -> &Self {
        self.codemode_head.as_deref().unwrap_or(self)
    }

    /// These facts as an operator's call outside any conversation sees them.
    ///
    /// Every standing permission is keyed on the conversation or the agent
    /// project, so the view carries neither: an empty conversation key (which
    /// no grant is ever recorded under), no project id, the ephemeral session
    /// kind (which resolves no browser profile), no attested facts, no browser
    /// controls and an explicitly empty capability scope. An operator whose
    /// route happens to name a live conversation therefore still sees none of
    /// that conversation's grants. The principal and surface are kept, but no
    /// agent session remains under which an operator could raise a permission card.
    pub fn outside_session_scope(&self) -> Self {
        Self {
            identity: RouteIdentity {
                conversation_key: String::new(),
                agent_project_id: String::new(),
                session_kind: SessionKind::Ephemeral,
                profile_disposition: ProfileDisposition::None,
                witness: self.identity.witness.clone(),
                origin: self.identity.origin.clone(),
            },
            principal: self.principal.clone(),
            operator_app: None,
            peer_build: None,
            agent_project_id_attested: false,
            acts_as_agent: false,
            session_kind_attested: false,
            control_operations: Vec::new(),
            effective_capability_scope: Some(Vec::new()),
            consumer_capabilities: self.consumer_capabilities.clone(),
            surface: self.surface,
            call_mode: self.call_mode.clone(),
            codemode_head: None,
            // A scope is session identity, like the conversation above, so an
            // operator's view outside any session carries none.
            scope: None,
            flow_id: None,
            paired_device: None,
            history_device: None,
            record_carrier: false,
        }
    }

    /// Whether the accepted scope permits a capability. This uses only facts
    /// retained from `route.bind`; callers cannot widen it through a request.
    pub fn allows_capability(&self, capability: &str) -> bool {
        let Some(scope) = &self.effective_capability_scope else {
            return true;
        };
        scope.iter().any(|entry| {
            entry == "*"
                || entry == capability
                || (entry.ends_with(":*") && capability.starts_with(&entry[..entry.len() - 1]))
        })
    }
}

/// A candidate is not admitted until the provider resolves its live parent
/// route. In particular, neither a bare Basal bind nor a legacy run qualifies.
pub fn codemode_carrier_candidate(
    stamp: &subc_protocol::scope::ScopeStamp,
    principal: &Option<Principal>,
    mode: &subc_protocol::call_mode::CallMode,
) -> bool {
    stamp.kind == subc_protocol::scope::ScopeKind::Ephemeral
        && stamp.attributes.run_id.is_some()
        && stamp.attributes.flow_id.is_none()
        && stamp.owner_authorized
        && crate::principal::is_prefrontal(&stamp.owner)
        && principal.as_ref()
            == Some(&Principal::Reserved {
                module_id: "basal".into(),
            })
        && *mode == subc_protocol::call_mode::CallMode::Codemode
}

fn scope_admission_eligible(
    stamp: &subc_protocol::scope::ScopeStamp,
    principal: &Option<Principal>,
    surface: RouteSurface,
) -> bool {
    flow_carrier_admitted(stamp, principal)
        || (surface == RouteSurface::Tools && runner_head_scope_admitted(stamp, principal))
        || (stamp.owner_authorized
            && crate::principal::is_prefrontal(&stamp.owner)
            && principal
                .as_ref()
                .is_some_and(crate::principal::is_prefrontal)
            && stamp.attributes.flow_id.is_none())
}

/// The daemon has checked that the scope owner named this route's runner as a
/// carrier. Only a local Prefrontal head with an agent can lend that identity;
/// workers, runs and flows have separate authorities.
pub fn runner_head_scope_admitted(
    stamp: &subc_protocol::scope::ScopeStamp,
    principal: &Option<Principal>,
) -> bool {
    stamp.owner_authorized
        && crate::principal::is_prefrontal(&stamp.owner)
        && stamp.kind == subc_protocol::scope::ScopeKind::Head
        && stamp.attributes.flow_id.is_none()
        && stamp.attributes.run_id.is_none()
        && stamp
            .attributes
            .agent_id
            .as_ref()
            .is_some_and(|id| !id.is_empty())
        && principal
            .as_ref()
            .is_some_and(crate::principal::is_session_runner)
}

/// A runner's admitted head ref belongs to the agent. A new chat keeps that
/// ref but advances the epoch, so conversation-local state needs both.
pub fn runner_conversation_key(stamp: &subc_protocol::scope::ScopeStamp) -> String {
    format!("prefrontal-head:{}:{}", stamp.scope_ref, stamp.scope_epoch)
}

/// A flow's browser session belongs to the exact stamped owner, scope ref,
/// epoch and flow ID, not an opener-supplied label. Byte lengths keep separators
/// inside the opaque strings from changing the boundaries between them.
///
/// The key also names the agent the flow acts for: the stamped `agent_id` when
/// the flow delegates, and no agent when it does not. The daemon may change a
/// live scope's `agent_id` or `delegates` without advancing its epoch, and the
/// browser outlives the routes it drains. Without the agent in the key, a route
/// bound after such a change would reach the browser launched for the previous
/// agent, with that agent's profile, cookies and logins.
pub fn flow_conversation_key(stamp: &subc_protocol::scope::ScopeStamp) -> Option<String> {
    let Principal::Reserved { module_id: owner } = &stamp.owner else {
        return None;
    };
    let flow_id = stamp.attributes.flow_id.as_ref()?;
    let scope_ref = &stamp.scope_ref;
    let acting_for = match stamp.attributes.agent_id.as_ref() {
        Some(agent) if stamp.attributes.delegates => format!("agent:{}:{agent}", agent.len()),
        _ => "no-agent".to_owned(),
    };
    Some(format!(
        "flow:{}:{}:{owner}:{}:{scope_ref}:{}:{flow_id}:{acting_for}",
        stamp.scope_epoch,
        owner.len(),
        scope_ref.len(),
        flow_id.len(),
    ))
}

/// Admit the exact Basal opener only for a valid flow ID vouched for by the
/// daemon. The reserved owner's name does not confer authority on its own.
/// A codemode run is a separate identity and cannot also be a flow.
/// For flow vocabulary, see [`AcceptedBindFacts::flow_id`].
pub fn flow_carrier_admitted(
    stamp: &subc_protocol::scope::ScopeStamp,
    principal: &Option<Principal>,
) -> bool {
    stamp.owner_authorized
        && matches!(stamp.owner, Principal::Reserved { .. })
        && matches!(principal, Some(Principal::Reserved { module_id }) if module_id == "basal")
        && stamp.attributes.run_id.is_none()
        && stamp
            .attributes
            .flow_id
            .as_deref()
            .is_some_and(|id| subc_protocol::scope::validate_flow_id(id).is_ok())
}

/// A flow can start a tool call when it has no parent or the daemon stamped
/// a linked parent. The link says nothing about which agent the flow can act for.
pub fn flow_parent_not_admitted(stamp: &subc_protocol::scope::ScopeStamp) -> bool {
    use subc_protocol::scope::ParentState;

    stamp.attributes.flow_id.is_some()
        && !matches!(
            (&stamp.parent, stamp.parent_state),
            (None, None) | (Some(_), Some(ParentState::Linked))
        )
}

/// Map daemon scope kinds explicitly to the older session-kind vocabulary.
fn session_kind_from_scope(kind: subc_protocol::scope::ScopeKind) -> SessionKind {
    match kind {
        subc_protocol::scope::ScopeKind::Head => SessionKind::Primary,
        subc_protocol::scope::ScopeKind::Worker => SessionKind::Subagent,
        _ => SessionKind::Ephemeral,
    }
}

/// Why a bind's admission facts are refused before the route is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionFactsRefusal {
    /// A capability scope was stamped under a name or location this module no
    /// longer reads. `key` is where it was found, as a dotted path from the
    /// root of the facts (for example `accepted.effectiveCapabilityScope`).
    CapabilityScopeMisspelled { key: String },
    /// The canonical scope fact is present but cannot be read as a capability list.
    CapabilityScopeMalformed,
    /// The scope stamp and daemon admission facts disagree about this identity field.
    ScopeFactsConflict { field: &'static str },
}

impl AdmissionFactsRefusal {
    /// The wire reason code.
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::CapabilityScopeMisspelled { .. } => "admission_fact_misspelled",
            Self::CapabilityScopeMalformed => "admission_fact_malformed",
            Self::ScopeFactsConflict { .. } => "scope_admission_conflict",
        }
    }

    /// A human-readable account of the refusal and what to do about it.
    pub fn message(&self) -> String {
        match self {
            Self::CapabilityScopeMalformed => "the admission fact 'effectiveCapabilityScope' must be \
                 a string, a string array, or an object with a string array at 'capabilities', \
                 'allowed', or 'tools'; restamp the scope rather than omitting its restriction"
                .to_owned(),
            Self::ScopeFactsConflict { field } => format!("scope stamp and admission facts disagree about {field}; reopen the route with consistent daemon-stamped identity"),
            Self::CapabilityScopeMisspelled { key } => format!(
                "the admission facts carry a capability scope at '{key}', which is not read; \
                 the scope is read only from the root key 'effectiveCapabilityScope'. The bind \
                 is refused rather than admitted without the restriction the scope was meant \
                 to impose; restamp the scope under that key"
            ),
        }
    }

    /// Structured facts about the refusal, for the error body's `detail`.
    pub fn detail(&self) -> Value {
        match self {
            Self::CapabilityScopeMalformed => {
                serde_json::json!({"key": "effectiveCapabilityScope"})
            }
            Self::ScopeFactsConflict { field } => serde_json::json!({"field": field}),
            Self::CapabilityScopeMisspelled { key } => serde_json::json!({
                "key": key,
                "expected_key": "effectiveCapabilityScope",
            }),
        }
    }
}

/// Read one admission fact by its single exact name, at the root of the facts
/// object and nowhere else.
///
/// The admission carrier stamps each fact at the root in camelCase, and these
/// facts decide which durable browser profile a route opens and which browser
/// controls it may call. Every additional place a fact could be read from (a
/// nested object, another spelling, a similarly named key from a different
/// schema) is another way to pick up a value the carrier never stamped for this
/// purpose, so there is exactly one. Every other key is an unknown fact and is
/// ignored rather than refused: providers ignore facts they do not recognise,
/// so a carrier can add facts for other consumers without breaking this one.
/// The one exception is a capability scope in a place it used to be read from,
/// which refuses the bind instead; `misplaced_capability_scope_key` says why.
fn fact<'a>(facts: Option<&'a Value>, name: &str) -> Option<&'a Value> {
    facts?.as_object()?.get(name)
}

/// Root names under which a capability scope used to be read and no longer is.
const RETIRED_CAPABILITY_SCOPE_NAMES: [&str; 3] = [
    "effective_capability_scope",
    "capabilityScope",
    "capability_scope",
];

/// Nested objects under which any spelling of the capability scope used to be
/// read and no longer is.
const RETIRED_FACT_CONTAINERS: [&str; 4] = ["accepted", "bind", "bind_identity", "identity"];

/// Where a capability scope sits that this module used to read and no longer
/// does, as a dotted path from the root of the facts.
///
/// Unlike every other fact, the scope RESTRICTS: when it is absent the route
/// receives the permissive first-party default. Ignoring a scope written in a
/// retired place would therefore silently widen the route to everything,
/// whereas ignoring a retired spelling of a granting fact only refuses. So a
/// retired scope location is refused rather than treated as an unknown fact.
/// Any other unknown key stays ignored.
fn misplaced_capability_scope_key(facts: Option<&Value>) -> Option<String> {
    let root = facts?.as_object()?;
    if let Some(name) = RETIRED_CAPABILITY_SCOPE_NAMES
        .iter()
        .find(|name| root.contains_key(**name))
    {
        return Some((*name).to_string());
    }
    RETIRED_FACT_CONTAINERS.iter().find_map(|container| {
        let nested = root.get(*container)?.as_object()?;
        std::iter::once("effectiveCapabilityScope")
            .chain(RETIRED_CAPABILITY_SCOPE_NAMES)
            .find(|name| nested.contains_key(*name))
            .map(|name| format!("{container}.{name}"))
    })
}

fn admitted_agent_project_id(facts: Option<&Value>) -> Option<&str> {
    fact(facts, "agentProjectId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn admitted_session_kind(facts: Option<&Value>) -> Option<SessionKind> {
    fact(facts, "sessionKind")
        .and_then(Value::as_str)
        .and_then(SessionKind::from_str)
}

fn session_kind_from_facts(facts: Option<&Value>) -> SessionKind {
    // An absent or unrecognised kind resolves to Primary for identity purposes.
    // That default is not an attestation: the durable disposition path refuses
    // a kind nobody stamped, so a compatibility bind still resolves as Primary
    // without selecting the durable profile.
    admitted_session_kind(facts).unwrap_or(SessionKind::Primary)
}

fn control_operations_from_facts(facts: Option<&Value>) -> Vec<String> {
    fact(facts, "browserControlOperations")
        .and_then(Value::as_array)
        .map(|operations| {
            operations
                .iter()
                .filter_map(Value::as_str)
                .filter(|operation| {
                    matches!(
                        *operation,
                        "browser.launch" | "browser.status" | "browser.close"
                    )
                })
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn effective_capability_scope_from_facts(facts: Option<&Value>) -> Result<Option<Vec<String>>, ()> {
    let Some(value) = fact(facts, "effectiveCapabilityScope") else {
        return Ok(None);
    };
    if let Some(scope) = value.as_str() {
        return Ok(Some(vec![scope.to_string()]));
    }
    let scope = value
        .as_array()
        .or_else(|| {
            let object = value.as_object()?;
            ["capabilities", "allowed", "tools"]
                .iter()
                .find_map(|key| object.get(*key))
                .and_then(Value::as_array)
        })
        .ok_or(())?;
    scope
        .iter()
        .map(|entry| entry.as_str().map(ToOwned::to_owned))
        .collect::<Option<Vec<_>>>()
        .map(Some)
        .ok_or(())
}

#[cfg(any(test, feature = "test-observer"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityResolutionObservation {
    pub conversation_key: String,
    pub agent_project_id: String,
    pub session_kind: SessionKind,
    pub logical_profile_key: Option<LogicalProfileKey>,
}

#[cfg(any(test, feature = "test-observer"))]
mod test_observer {
    use std::sync::{Mutex, OnceLock};

    use super::{IdentityResolutionObservation, LogicalProfileKey, RouteIdentity};

    static OBSERVATIONS: OnceLock<Mutex<Vec<IdentityResolutionObservation>>> = OnceLock::new();

    pub(super) fn record(identity: &RouteIdentity, logical_profile_key: Option<LogicalProfileKey>) {
        let observations = OBSERVATIONS.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut observations) = observations.lock() {
            observations.push(IdentityResolutionObservation {
                conversation_key: identity.conversation_key.clone(),
                agent_project_id: identity.agent_project_id.clone(),
                session_kind: identity.session_kind,
                logical_profile_key,
            });
        }
    }

    pub(super) fn take() -> Vec<IdentityResolutionObservation> {
        let observations = OBSERVATIONS.get_or_init(|| Mutex::new(Vec::new()));
        observations
            .lock()
            .map(|mut observations| std::mem::take(&mut *observations))
            .unwrap_or_default()
    }
}

#[cfg(any(test, feature = "test-observer"))]
fn record_test_observation(
    identity: &RouteIdentity,
    logical_profile_key: Option<LogicalProfileKey>,
) {
    test_observer::record(identity, logical_profile_key);
}

/// Drain observations produced by the test-only identity-resolution observer.
#[cfg(any(test, feature = "test-observer"))]
pub fn take_test_observations() -> Vec<IdentityResolutionObservation> {
    test_observer::take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_admission_ephemeral_kind_is_not_worker() {
        let core = Principal::Reserved {
            module_id: "prefrontal".into(),
        };
        let stamp = subc_protocol::scope::ScopeStamp::new(
            core.clone(),
            "ephemeral",
            1,
            subc_protocol::scope::ScopeKind::Ephemeral,
        )
        .with_attributes(
            subc_protocol::scope::ScopeAttributes::new()
                .with_agent_id(Some("pj-agent".into()))
                .with_delegates(true),
        )
        .with_owner_authorized(true);
        let accepted = AcceptedBindFacts::from_bind(
            &bind_identity("conversation"),
            Some(core),
            None,
            None,
            &tool_route(),
        )
        .with_scope(Some(stamp));
        assert_eq!(accepted.identity.session_kind, SessionKind::Ephemeral);
        assert_eq!(
            accepted.identity.profile_disposition,
            ProfileDisposition::None
        );
        assert!(accepted.control_operations.is_empty());
    }

    #[test]
    fn scope_admission_flow_stamp_attests_nothing() {
        let core = Principal::Reserved {
            module_id: "prefrontal".into(),
        };
        let stamp = subc_protocol::scope::ScopeStamp::new(
            core.clone(),
            "flow-head",
            1,
            subc_protocol::scope::ScopeKind::Head,
        )
        .with_attributes(
            subc_protocol::scope::ScopeAttributes::new()
                .with_agent_id(Some("pj-agent".into()))
                .with_delegates(true)
                .with_flow_id(Some("flow".into())),
        )
        .with_owner_authorized(true);
        let accepted = AcceptedBindFacts::from_bind(
            &bind_identity("conversation"),
            Some(core),
            None,
            None,
            &tool_route(),
        )
        .with_scope(Some(stamp));
        assert!(!accepted.agent_project_id_attested);
        assert!(!accepted.session_kind_attested);
        assert!(!accepted.acts_as_agent);
        assert!(accepted.control_operations.is_empty());
        assert_eq!(accepted.effective_capability_scope, None);
    }

    fn tool_route() -> RouteTarget {
        RouteTarget::ToolProvider {
            module_id: "cerebellum".to_string(),
        }
    }

    fn bind_identity(session: &str) -> BindIdentity {
        BindIdentity::new("opencode", session)
    }

    fn facts(project: &str, kind: &str) -> Value {
        serde_json::json!({
            "agentProjectId": project,
            "sessionKind": kind,
            "effectiveCapabilityScope": ["browser.status"],
        })
    }

    #[test]
    fn session_kind_round_trips() {
        for kind in [
            SessionKind::Primary,
            SessionKind::Subagent,
            SessionKind::Ephemeral,
        ] {
            assert_eq!(SessionKind::from_str(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn unknown_session_kind_is_none() {
        assert!(SessionKind::from_str("unknown").is_none());
    }

    #[test]
    fn profile_disposition_matches_session_kind() {
        assert_eq!(
            ProfileDisposition::for_session_kind(SessionKind::Primary),
            ProfileDisposition::Durable
        );
        assert_eq!(
            ProfileDisposition::for_session_kind(SessionKind::Subagent),
            ProfileDisposition::Disposable
        );
        assert_eq!(
            ProfileDisposition::for_session_kind(SessionKind::Ephemeral),
            ProfileDisposition::None
        );
    }

    #[test]
    fn primary_resolves_default_durable_profile() {
        let identity = bind_identity("conversation-1");
        let route = RouteIdentity::from_accepted_bind(
            &identity,
            &Some(Principal::Direct),
            Some(&facts("pj-project", "primary")),
        );
        assert_eq!(
            route.resolve_profile(),
            ProfileResolution {
                profile_disposition: ProfileDisposition::Durable,
                profile_name: Some("default".to_string()),
                logical_profile_key: Some(("pj-project".to_string(), "default".to_string())),
            }
        );
    }

    #[test]
    fn subagent_resolves_conversation_scoped_disposable_profile() {
        let identity = bind_identity("conversation-1");
        let route = RouteIdentity::from_accepted_bind(
            &identity,
            &Some(Principal::Direct),
            Some(&facts("pj-project", "subagent")),
        );
        assert_eq!(
            route.resolve_profile(),
            ProfileResolution {
                profile_disposition: ProfileDisposition::Disposable,
                profile_name: Some("default".to_string()),
                logical_profile_key: Some(("pj-project".to_string(), "conversation-1".to_string())),
            }
        );
    }

    #[test]
    fn ephemeral_resolves_without_profile_name_or_key() {
        let identity = bind_identity("conversation-1");
        let route = RouteIdentity::from_accepted_bind(
            &identity,
            &Some(Principal::Direct),
            Some(&facts("pj-project", "ephemeral")),
        );
        assert_eq!(
            route.resolve_profile(),
            ProfileResolution {
                profile_disposition: ProfileDisposition::None,
                profile_name: None,
                logical_profile_key: None,
            }
        );
    }

    #[test]
    fn admitted_project_and_conversation_facts_are_not_request_fields() {
        let identity = bind_identity("conversation-1");
        let route = RouteIdentity::from_accepted_bind(
            &identity,
            &Some(Principal::Direct),
            Some(&facts("pj-accepted", "subagent")),
        );
        assert_eq!(route.agent_project_id, "pj-accepted");
        assert_eq!(route.conversation_key, "conversation-1");
    }

    /// The bind's `harness` and `session` fields identify the caller, not its
    /// project. Only an attested project fact can authorize a durable profile.
    #[test]
    fn bind_identity_alone_is_not_attested_project_provenance() {
        let bind = bind_identity("conversation-1");

        let route = RouteIdentity::from_accepted_bind(&bind, &Some(Principal::Direct), None);
        assert!(route.agent_project_id.is_empty());

        let accepted =
            AcceptedBindFacts::from_bind(&bind, Some(Principal::Direct), None, None, &tool_route());
        assert!(
            !accepted.agent_project_id_attested,
            "harness and session alone must not attest a project"
        );

        let admitted = AcceptedBindFacts::from_bind(
            &bind,
            Some(Principal::Direct),
            Some(&facts("pj-stamped", "primary")),
            None,
            &tool_route(),
        );
        assert_eq!(admitted.identity.agent_project_id, "pj-stamped");
        assert!(admitted.agent_project_id_attested);
    }

    #[test]
    fn control_operation_requires_attested_project_kind_and_operation() {
        let bind = bind_identity("conversation-1");
        let accepted = AcceptedBindFacts::from_bind(
            &bind,
            Some(Principal::Direct),
            Some(&serde_json::json!({
                "agentProjectId": "pj-accepted",
                "sessionKind": "primary",
                "effectiveCapabilityScope": ["browser.launch"],
                "browserControlOperations": ["browser.launch"],
            })),
            None,
            &tool_route(),
        );
        assert!(accepted.allows_control_operation("browser.launch"));
        assert!(!accepted.allows_control_operation("browser.status"));

        for facts in [
            serde_json::json!({
                "sessionKind": "primary",
                "effectiveCapabilityScope": ["browser.launch"],
                "browserControlOperations": ["browser.launch"],
            }),
            serde_json::json!({
                "agentProjectId": "pj-accepted",
                "effectiveCapabilityScope": ["browser.launch"],
                "browserControlOperations": ["browser.launch"],
            }),
        ] {
            let accepted = AcceptedBindFacts::from_bind(
                &bind,
                Some(Principal::Direct),
                Some(&facts),
                None,
                &tool_route(),
            );
            assert!(!accepted.allows_control_operation("browser.launch"));
        }
    }

    /// Each refusal names the fact that failed, as a literal wire code.
    ///
    /// The expected codes are written out rather than read back through
    /// `reason_code`, so a mapping that swapped two codes fails here instead of
    /// agreeing with itself. The no-facts case is the one a directly opened
    /// route produces, and it must not be reported as a carrier that dropped a
    /// single fact.
    #[test]
    fn a_control_refusal_names_the_fact_that_failed() {
        let bind = bind_identity("conversation-1");
        let refusal = |facts: Option<serde_json::Value>| {
            AcceptedBindFacts::from_bind(
                &bind,
                Some(Principal::Direct),
                facts.as_ref(),
                None,
                &tool_route(),
            )
            .control_operation_refusal("browser.status")
            .map(ControlOperationRefusal::reason_code)
        };
        let granted = serde_json::json!(["browser.status"]);

        assert_eq!(refusal(None), Some("admission_facts_absent"));
        assert_eq!(
            refusal(Some(serde_json::json!({
                "sessionKind": "primary",
                "browserControlOperations": granted,
            }))),
            Some("agent_project_id_unattested")
        );
        assert_eq!(
            refusal(Some(serde_json::json!({
                "agentProjectId": "pj-accepted",
                "browserControlOperations": granted,
            }))),
            Some("session_kind_unattested")
        );
        assert_eq!(
            refusal(Some(serde_json::json!({
                "agentProjectId": "pj-accepted",
                "sessionKind": "primary",
                "browserControlOperations": ["browser.launch"],
            }))),
            Some("operation_not_granted")
        );
        assert_eq!(
            refusal(Some(serde_json::json!({
                "agentProjectId": "pj-accepted",
                "sessionKind": "primary",
                "browserControlOperations": granted,
            }))),
            None
        );
    }

    /// Admit a bind carrying `facts` and report the control refusal for
    /// `browser.launch`, alongside the accepted facts themselves.
    fn launch_refusal(facts: serde_json::Value) -> (AcceptedBindFacts, Option<&'static str>) {
        let accepted = AcceptedBindFacts::from_bind(
            &bind_identity("conversation-1"),
            Some(Principal::Direct),
            Some(&facts),
            None,
            &tool_route(),
        );
        let refusal = accepted
            .control_operation_refusal("browser.launch")
            .map(ControlOperationRefusal::reason_code);
        (accepted, refusal)
    }

    /// A project id anywhere but the root `agentProjectId` key is not admitted.
    ///
    /// The durable profile a route opens is keyed on this fact, so a value read
    /// from a nested object or under another spelling, possibly a different
    /// schema's `projectId`, would select a profile the carrier never named.
    /// Each misplaced id must leave the bind exactly as if the fact were absent:
    /// unattested, refused by name, and without a project or logical profile key.
    #[test]
    fn a_project_id_outside_the_root_camel_case_key_is_not_admitted() {
        let (absent, absent_refusal) = launch_refusal(serde_json::json!({
            "sessionKind": "primary",
            "browserControlOperations": ["browser.launch"],
        }));
        assert!(!absent.agent_project_id_attested);
        assert!(absent.identity.agent_project_id.is_empty());
        assert_eq!(absent.identity.logical_profile_key(), None);
        assert_eq!(absent_refusal, Some("agent_project_id_unattested"));

        for (shape, facts) in [
            (
                "nested under accepted",
                serde_json::json!({
                    "sessionKind": "primary",
                    "browserControlOperations": ["browser.launch"],
                    "accepted": {"agentProjectId": "pj-misplaced"},
                }),
            ),
            (
                "nested under bind",
                serde_json::json!({
                    "sessionKind": "primary",
                    "browserControlOperations": ["browser.launch"],
                    "bind": {"agentProjectId": "pj-misplaced"},
                }),
            ),
            (
                "nested under bind_identity",
                serde_json::json!({
                    "sessionKind": "primary",
                    "browserControlOperations": ["browser.launch"],
                    "bind_identity": {"agentProjectId": "pj-misplaced"},
                }),
            ),
            (
                "nested under identity",
                serde_json::json!({
                    "sessionKind": "primary",
                    "browserControlOperations": ["browser.launch"],
                    "identity": {"agentProjectId": "pj-misplaced"},
                }),
            ),
            (
                "spelled agent_project_id",
                serde_json::json!({
                    "sessionKind": "primary",
                    "browserControlOperations": ["browser.launch"],
                    "agent_project_id": "pj-misplaced",
                }),
            ),
            (
                "spelled projectId",
                serde_json::json!({
                    "sessionKind": "primary",
                    "browserControlOperations": ["browser.launch"],
                    "projectId": "pj-misplaced",
                }),
            ),
            (
                "spelled project_id",
                serde_json::json!({
                    "sessionKind": "primary",
                    "browserControlOperations": ["browser.launch"],
                    "project_id": "pj-misplaced",
                }),
            ),
        ] {
            let (accepted, refusal) = launch_refusal(facts);
            assert!(!accepted.agent_project_id_attested, "{shape}");
            assert_eq!(refusal, absent_refusal, "{shape}");
            assert_eq!(
                accepted.identity, absent.identity,
                "{shape}: the misplaced id must not reach the route identity"
            );
        }
    }

    /// A session kind spelled `session_kind` is not admitted, and neither is
    /// a control-operation list nested under another object: each refuses as
    /// if its fact were absent.
    #[test]
    fn a_session_kind_or_operation_list_outside_its_root_key_is_not_admitted() {
        let (absent_kind, absent_kind_refusal) = launch_refusal(serde_json::json!({
            "agentProjectId": "pj-accepted",
            "browserControlOperations": ["browser.launch"],
        }));
        assert_eq!(absent_kind_refusal, Some("session_kind_unattested"));
        let (snake_kind, snake_kind_refusal) = launch_refusal(serde_json::json!({
            "agentProjectId": "pj-accepted",
            "session_kind": "subagent",
            "browserControlOperations": ["browser.launch"],
        }));
        assert!(!snake_kind.session_kind_attested);
        assert_eq!(snake_kind_refusal, absent_kind_refusal);
        assert_eq!(snake_kind.identity, absent_kind.identity);

        let (absent_operations, absent_operations_refusal) = launch_refusal(serde_json::json!({
            "agentProjectId": "pj-accepted",
            "sessionKind": "primary",
        }));
        assert_eq!(absent_operations_refusal, Some("operation_not_granted"));
        for container in ["accepted", "bind", "bind_identity", "identity"] {
            let (nested, nested_refusal) = launch_refusal(serde_json::json!({
                "agentProjectId": "pj-accepted",
                "sessionKind": "primary",
                container: {"browserControlOperations": ["browser.launch"]},
            }));
            assert!(nested.control_operations.is_empty(), "{container}");
            assert_eq!(nested_refusal, absent_operations_refusal, "{container}");
            assert_eq!(
                nested.control_operations,
                absent_operations.control_operations
            );
        }
    }

    /// A fact this module does not know is ignored, never refused, so a
    /// carrier can stamp facts for other consumers beside the ones read here.
    #[test]
    fn an_unknown_top_level_fact_beside_the_three_root_keys_admits_normally() {
        let (accepted, refusal) = launch_refusal(serde_json::json!({
            "agentProjectId": "pj-accepted",
            "sessionKind": "primary",
            "browserControlOperations": ["browser.launch"],
            "ck.project-trust/v1": {"projectId": "pj-other-schema", "trusted": true},
        }));
        assert_eq!(refusal, None);
        assert!(accepted.agent_project_id_attested);
        assert!(accepted.session_kind_attested);
        assert_eq!(accepted.identity.agent_project_id, "pj-accepted");
        assert_eq!(accepted.identity.session_kind, SessionKind::Primary);
    }

    /// A capability scope under a retired name or inside a retired container
    /// refuses the bind by name, and the facts built from such a bind never
    /// carry the permissive absent scope.
    ///
    /// The scope restricts, so ignoring it as an unknown fact would admit the
    /// route with every capability. Keys that are not retired scope locations,
    /// including another schema's object and a misplaced granting fact, are
    /// still ignored.
    #[test]
    fn a_capability_scope_in_a_retired_place_refuses_rather_than_widening() {
        let bind = bind_identity("conversation-1");
        let base = serde_json::json!({
            "agentProjectId": "pj-accepted",
            "sessionKind": "primary",
            "browserControlOperations": ["browser.launch"],
        });
        let mut cases = Vec::new();
        for name in RETIRED_CAPABILITY_SCOPE_NAMES {
            let mut facts = base.clone();
            facts[name] = serde_json::json!(["other.capability"]);
            cases.push((name.to_string(), facts));
        }
        for container in RETIRED_FACT_CONTAINERS {
            for name in [
                "effectiveCapabilityScope",
                "effective_capability_scope",
                "capabilityScope",
                "capability_scope",
            ] {
                let mut facts = base.clone();
                facts[container] = serde_json::json!({ name: ["other.capability"] });
                cases.push((format!("{container}.{name}"), facts));
            }
        }
        assert_eq!(cases.len(), 19);

        for (key, facts) in cases {
            assert_eq!(
                AcceptedBindFacts::admission_facts_refusal(Some(&facts)),
                Some(AdmissionFactsRefusal::CapabilityScopeMisspelled { key: key.clone() }),
                "{key}"
            );
            let accepted = AcceptedBindFacts::from_bind(
                &bind,
                Some(Principal::Direct),
                Some(&facts),
                None,
                &tool_route(),
            );
            assert_eq!(
                accepted.effective_capability_scope,
                Some(Vec::new()),
                "{key}: a retired scope must not read as the absent, permissive one"
            );
            assert!(!accepted.allows_capability("browser.status"), "{key}");
        }

        for (shape, facts) in [
            ("no scope", base.clone()),
            (
                "scope under its read name",
                serde_json::json!({"effectiveCapabilityScope": ["browser.status"]}),
            ),
            (
                "another schema's object",
                serde_json::json!({"ck.project-trust/v1": {"capabilityScope": ["x"]}}),
            ),
            (
                "a misplaced granting fact",
                serde_json::json!({"accepted": {"agentProjectId": "pj-misplaced"}}),
            ),
        ] {
            assert_eq!(
                AcceptedBindFacts::admission_facts_refusal(Some(&facts)),
                None,
                "{shape}"
            );
        }
        assert_eq!(AcceptedBindFacts::admission_facts_refusal(None), None);
    }

    #[test]
    fn a_malformed_capability_scope_refuses_rather_than_widening() {
        let bind = bind_identity("conversation-1");
        for scope in [
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!(42),
            serde_json::json!({"unknown": ["browser.status"]}),
            serde_json::json!({"capabilities": null, "allowed": ["browser.status"]}),
            serde_json::json!(["browser.status", false]),
            serde_json::json!({"tools": ["browser.status", 42]}),
        ] {
            let facts = serde_json::json!({"effectiveCapabilityScope": scope});
            let refusal = AcceptedBindFacts::admission_facts_refusal(Some(&facts));
            assert_eq!(
                refusal.as_ref().map(AdmissionFactsRefusal::reason_code),
                Some("admission_fact_malformed"),
                "{facts}"
            );
            assert_eq!(refusal.unwrap().detail()["key"], "effectiveCapabilityScope");
            let accepted = AcceptedBindFacts::from_bind(
                &bind,
                Some(Principal::Direct),
                Some(&facts),
                None,
                &tool_route(),
            );
            assert!(!accepted.allows_capability("browser.status"), "{facts}");
        }
    }

    #[test]
    fn valid_and_absent_capability_scopes_keep_their_meaning() {
        let bind = bind_identity("conversation-1");
        for scope in [
            serde_json::json!("browser.status"),
            serde_json::json!(["browser.status"]),
            serde_json::json!({"capabilities": ["browser.status"]}),
            serde_json::json!({"allowed": ["browser.status"]}),
            serde_json::json!({"tools": ["browser.status"]}),
            serde_json::json!([]),
        ] {
            let facts = serde_json::json!({"effectiveCapabilityScope": scope});
            assert_eq!(
                AcceptedBindFacts::admission_facts_refusal(Some(&facts)),
                None
            );
            let accepted = AcceptedBindFacts::from_bind(
                &bind,
                Some(Principal::Direct),
                Some(&facts),
                None,
                &tool_route(),
            );
            assert_eq!(
                accepted.allows_capability("browser.status"),
                scope != serde_json::json!([])
            );
            assert!(!accepted.allows_capability("computer.type"));
        }
        let accepted =
            AcceptedBindFacts::from_bind(&bind, Some(Principal::Direct), None, None, &tool_route());
        assert!(accepted.allows_capability("browser.status"));
        assert!(accepted.allows_capability("computer.type"));
    }

    #[test]
    fn explicit_scope_is_enforced_without_request_body_input() {
        let bind = bind_identity("conversation-1");
        let accepted = AcceptedBindFacts::from_bind(
            &bind,
            Some(Principal::Direct),
            Some(&serde_json::json!({
                "effectiveCapabilityScope": ["other.capability"]
            })),
            None,
            &tool_route(),
        );
        assert!(!accepted.allows_capability("browser.status"));
    }

    /// The surface a route reaches is read from the bind, not from a request.
    ///
    /// The two surfaces this module could serve take different request
    /// envelopes, so parsing a request requires knowing which one arrived on.
    /// Inferring it from the body would let a caller reach one surface by
    /// sending the other's shape.
    #[test]
    fn each_route_target_names_its_surface() {
        let bind = bind_identity("conversation-1");

        let tools = AcceptedBindFacts::from_bind(
            &bind,
            Some(Principal::Direct),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".to_string(),
            },
        );
        assert_eq!(tools.surface, RouteSurface::Tools);

        let management = AcceptedBindFacts::from_bind(
            &bind,
            Some(Principal::Direct),
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".to_string(),
            },
        );
        assert_eq!(management.surface, RouteSurface::Management);
    }

    /// A surface this module does not advertise is named as unsupported.
    ///
    /// Not folded into either served surface: a request arriving on it must be
    /// refused with the surface named, and mapping it onto one of the others
    /// would serve that surface's callers from a route bound to something else.
    #[test]
    fn an_unadvertised_surface_is_neither_of_the_served_ones() {
        let bind = bind_identity("conversation-1");
        let internal = AcceptedBindFacts::from_bind(
            &bind,
            Some(Principal::Direct),
            None,
            None,
            &RouteTarget::InternalService {
                module_id: "cerebellum".to_string(),
                service_id: "anything".to_string(),
            },
        );
        assert_eq!(internal.surface, RouteSurface::Unsupported);
    }

    #[test]
    fn observer_records_identity_and_logical_key() {
        let identity = bind_identity("conversation-observed");
        let route = RouteIdentity::from_accepted_bind(
            &identity,
            &Some(Principal::Direct),
            Some(&facts("pj-observed", "subagent")),
        );
        let _ = route.resolve_profile();
        let observations = take_test_observations();
        assert!(observations.iter().any(|observation| {
            observation.conversation_key == "conversation-observed"
                && observation.agent_project_id == "pj-observed"
                && observation.session_kind == SessionKind::Subagent
                && observation.logical_profile_key
                    == Some((
                        "pj-observed".to_string(),
                        "conversation-observed".to_string(),
                    ))
        }));
    }

    #[test]
    fn legacy_bind_defaults_to_primary() {
        let identity = bind_identity("session-0001");
        let route = RouteIdentity::from_bind(&identity, &None);
        assert_eq!(route.session_kind, SessionKind::Primary);
        assert_eq!(route.profile_disposition, ProfileDisposition::Durable);
    }

    #[test]
    fn unattested_bind_has_no_agent_project_or_logical_profile_key() {
        let bind = bind_identity("conversation-1");

        for admission_facts in [
            None,
            Some(serde_json::json!({"sessionKind": "primary"})),
            Some(serde_json::json!({"sessionKind": "subagent"})),
            Some(facts("", "primary")),
        ] {
            let route = RouteIdentity::from_accepted_bind(
                &bind,
                &Some(Principal::Direct),
                admission_facts.as_ref(),
            );
            assert!(
                route.agent_project_id.is_empty(),
                "a bind without an admitted project must have no project identity"
            );
            assert_eq!(route.logical_profile_key(), None);
            assert_eq!(route.resolve_profile().logical_profile_key, None);
        }
    }

    #[test]
    fn absent_session_kind_is_not_attested() {
        let identity = bind_identity("session-0001");
        let accepted = AcceptedBindFacts::from_bind(
            &identity,
            Some(Principal::Direct),
            Some(&serde_json::json!({
                "agentProjectId": "pj-attested",
            })),
            None,
            &tool_route(),
        );
        assert!(accepted.agent_project_id_attested);
        assert!(!accepted.session_kind_attested);
        assert_eq!(accepted.identity.session_kind, SessionKind::Primary);
        assert_eq!(
            accepted.identity.profile_disposition,
            ProfileDisposition::Durable
        );
    }

    #[test]
    fn distinct_projects_and_conversations_have_distinct_keys() {
        let same_conversation_a = bind_identity("conversation-shared");
        let same_conversation_b = bind_identity("conversation-shared");
        let project_a = RouteIdentity::from_accepted_bind(
            &same_conversation_a,
            &Some(Principal::Direct),
            Some(&facts("pj-a", "primary")),
        );
        let project_b = RouteIdentity::from_accepted_bind(
            &same_conversation_b,
            &Some(Principal::Direct),
            Some(&facts("pj-b", "primary")),
        );
        assert_ne!(
            project_a.resolve_profile().logical_profile_key,
            project_b.resolve_profile().logical_profile_key,
            "different projects must not share a durable profile key"
        );

        let same_project_a = bind_identity("conversation-a");
        let same_project_b = bind_identity("conversation-b");
        let conversation_a = RouteIdentity::from_accepted_bind(
            &same_project_a,
            &Some(Principal::Direct),
            Some(&facts("pj-shared", "subagent")),
        );
        let conversation_b = RouteIdentity::from_accepted_bind(
            &same_project_b,
            &Some(Principal::Direct),
            Some(&facts("pj-shared", "subagent")),
        );
        assert_ne!(
            conversation_a.resolve_profile().logical_profile_key,
            conversation_b.resolve_profile().logical_profile_key,
            "different subagent conversations must not share a disposable key"
        );
    }

    /// An operator's call outside any conversation keeps nothing that a
    /// standing permission or a durable profile is keyed on, even when its
    /// route named a conversation and carried fully attested facts.
    #[test]
    fn outside_session_scope_carries_no_session_identity() {
        let accepted = AcceptedBindFacts::from_bind(
            &bind_identity("conversation-live"),
            Some(Principal::Direct),
            Some(&serde_json::json!({
                "agentProjectId": "pj-live",
                "sessionKind": "primary",
                "effectiveCapabilityScope": ["*"],
                "browserControlOperations": ["browser.launch"],
            })),
            Some(&["elicitation".to_string()]),
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".to_string(),
            },
        );
        let operator = accepted.outside_session_scope();
        assert_eq!(operator.identity.conversation_key, "");
        assert_eq!(operator.identity.agent_project_id, "");
        assert_eq!(operator.identity.session_kind, SessionKind::Ephemeral);
        assert_eq!(operator.identity.logical_profile_key(), None);
        assert!(!operator.agent_project_id_attested);
        assert!(!operator.session_kind_attested);
        assert!(!operator.allows_control_operation("browser.launch"));
        assert!(!operator.allows_capability("browser.status"));
        // Kept: who opened the route and which surface it reaches.
        assert_eq!(operator.principal, Some(Principal::Direct));
        assert_eq!(operator.surface, RouteSurface::Management);
    }

    fn prefrontal_admission_cases() -> Vec<(Principal, bool)> {
        vec![
            (
                Principal::Reserved {
                    module_id: "prefrontal-core".into(),
                },
                false,
            ),
            (
                Principal::Reserved {
                    module_id: "prefrontal".into(),
                },
                true,
            ),
            (
                Principal::Reserved {
                    module_id: "prefrontal-corex".into(),
                },
                false,
            ),
            (Principal::Unverified, false),
            (Principal::Direct, false),
        ]
    }

    fn prefrontal_admission_stamp(owner: Principal) -> subc_protocol::scope::ScopeStamp {
        subc_protocol::scope::ScopeStamp::new(
            owner,
            "scope-alias",
            1,
            subc_protocol::scope::ScopeKind::Head,
        )
        .with_owner_authorized(true)
        .with_attributes(
            subc_protocol::scope::ScopeAttributes::new()
                .with_agent_id(Some("pj-agent".into()))
                .with_delegates(true),
        )
    }

    #[test]
    fn only_prefrontal_admits_scope_identity() {
        for (owner, owner_admitted) in prefrontal_admission_cases() {
            for (caller, caller_admitted) in prefrontal_admission_cases() {
                for authorized in [true, false] {
                    let stamp =
                        prefrontal_admission_stamp(owner.clone()).with_owner_authorized(authorized);
                    let accepted = AcceptedBindFacts::from_bind(
                        &bind_identity("conversation"),
                        Some(caller.clone()),
                        None,
                        None,
                        &tool_route(),
                    )
                    .with_scope(Some(stamp));
                    let expected = owner_admitted && caller_admitted && authorized;
                    assert_eq!(
                        accepted.agent_project_id_attested, expected,
                        "owner={owner:?}, caller={caller:?}, authorized={authorized}"
                    );
                    assert_eq!(accepted.acts_as_agent, expected);
                    assert_eq!(
                        accepted.allows_control_operation("browser.launch"),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn flow_carrier_requires_a_daemon_authorized_reserved_owner_and_only_flow_identity() {
        let basal = Some(Principal::Reserved {
            module_id: "basal".into(),
        });
        let cases = prefrontal_admission_cases()
            .into_iter()
            .map(|(owner, _)| owner)
            .chain(basal.clone());
        for owner in cases {
            let mut stamp = prefrontal_admission_stamp(owner.clone());
            stamp.attributes.flow_id = Some("flow".into());
            assert_eq!(
                flow_carrier_admitted(&stamp, &basal),
                matches!(owner, Principal::Reserved { .. }),
                "{owner:?}"
            );
            for caller in prefrontal_admission_cases()
                .into_iter()
                .map(|(caller, _)| Some(caller))
                .chain([
                    None,
                    Some(Principal::Reserved {
                        module_id: "basal-relay".into(),
                    }),
                ])
            {
                assert!(!flow_carrier_admitted(&stamp, &caller), "{caller:?}");
            }
            stamp.owner_authorized = false;
            assert!(!flow_carrier_admitted(&stamp, &basal), "{owner:?}");
            stamp.owner_authorized = true;
            stamp.attributes.run_id = Some("run-1".into());
            assert!(!flow_carrier_admitted(&stamp, &basal), "{owner:?}");
            stamp.attributes.run_id = None;
            for invalid in [None, Some(""), Some("flow id")] {
                stamp.attributes.flow_id = invalid.map(String::from);
                assert!(
                    !flow_carrier_admitted(&stamp, &basal),
                    "{owner:?}: {invalid:?}"
                );
            }
        }
    }

    #[test]
    fn flow_conversation_key_separates_exact_owners_refs_epochs_and_opaque_ids() {
        let stamp = |owner: &str, scope_ref, epoch, flow: &str| {
            subc_protocol::scope::ScopeStamp::new(
                Principal::Reserved {
                    module_id: owner.into(),
                },
                scope_ref,
                epoch,
                subc_protocol::scope::ScopeKind::Head,
            )
            .with_attributes(
                subc_protocol::scope::ScopeAttributes::new().with_flow_id(Some(flow.into())),
            )
        };
        let original = stamp("basal", "réf:/a:b", 1, "c:d/7");
        let key = flow_conversation_key(&original).unwrap();
        for other in [
            stamp("prefrontal", "réf:/a:b", 1, "c:d/7"),
            stamp("basal", "réf:/other", 1, "c:d/7"),
            stamp("basal", "réf:/a:b", 2, "c:d/7"),
            stamp("basal", "réf:/a:b", 1, "c:d/8"),
            // These have the same ref and flow ID text if joined only with a colon.
            stamp("basal", "réf:/a", 1, "b:c:d/7"),
        ] {
            assert_ne!(key, flow_conversation_key(&other).unwrap(), "{other:?}");
        }
    }

    #[test]
    fn flow_conversation_key_separates_the_agent_the_flow_acts_for() {
        use subc_protocol::scope::ScopeAttributes;
        let stamp = |agent: Option<&str>, delegates: bool| {
            subc_protocol::scope::ScopeStamp::new(
                Principal::Reserved {
                    module_id: "basal".into(),
                },
                "flow-scope",
                1,
                subc_protocol::scope::ScopeKind::Head,
            )
            .with_attributes(
                ScopeAttributes::new()
                    .with_flow_id(Some("flow-x".into()))
                    .with_agent_id(agent.map(str::to_owned))
                    .with_delegates(delegates),
            )
        };
        let key = |agent, delegates| flow_conversation_key(&stamp(agent, delegates)).unwrap();
        let acting_for_a = key(Some("agent-a"), true);
        assert_eq!(
            acting_for_a,
            "flow:1:5:basal:10:flow-scope:6:flow-x:agent:7:agent-a"
        );
        for (agent, delegates) in [
            (Some("agent-b"), true),
            (Some("agent-a"), false),
            (None, true),
            (None, false),
            (Some(""), true),
            (Some("no-agent"), true),
        ] {
            assert_ne!(acting_for_a, key(agent, delegates), "{agent:?} {delegates}");
        }
        // A flow that delegates nothing acts for no agent, whichever it names.
        assert_eq!(key(Some("agent-a"), false), key(Some("agent-b"), false));
        assert_eq!(key(Some("agent-a"), false), key(None, true));
        assert_ne!(key(Some("no-agent"), true), key(None, false));
    }

    #[test]
    fn only_prefrontal_admits_codemode_owners() {
        use subc_protocol::call_mode::CallMode;
        let basal = Some(Principal::Reserved {
            module_id: "basal".into(),
        });
        for (owner, expected) in prefrontal_admission_cases() {
            let mut stamp = prefrontal_admission_stamp(owner.clone());
            stamp.kind = subc_protocol::scope::ScopeKind::Ephemeral;
            stamp.attributes.run_id = Some("run".into());
            assert_eq!(
                codemode_carrier_candidate(&stamp, &basal, &CallMode::Codemode),
                expected,
                "{owner:?}"
            );
            for (caller, _) in prefrontal_admission_cases() {
                assert!(!codemode_carrier_candidate(
                    &stamp,
                    &Some(caller),
                    &CallMode::Codemode
                ));
            }
            for mode in [CallMode::Classic, CallMode::Flow] {
                assert!(!codemode_carrier_candidate(&stamp, &basal, &mode));
            }
            stamp.owner_authorized = false;
            assert!(!codemode_carrier_candidate(
                &stamp,
                &basal,
                &CallMode::Codemode
            ));
        }
    }

    #[test]
    fn only_a_prefrontal_bind_admits_session_calls() {
        let bind = |principal| {
            AcceptedBindFacts::from_bind(
                &bind_identity("conversation-live"),
                principal,
                Some(&facts("pj-live", "primary")),
                None,
                &tool_route(),
            )
        };
        assert!(bind(Some(Principal::Reserved {
            module_id: "prefrontal".to_string()
        }))
        .admits_session_calls());
        assert!(!bind(Some(Principal::Direct)).admits_session_calls());
        assert!(!bind(Some(Principal::Reserved {
            module_id: "aft".to_string()
        }))
        .admits_session_calls());
    }

    fn runner_head_stamp() -> subc_protocol::scope::ScopeStamp {
        let mut stamp = prefrontal_admission_stamp(Principal::Reserved {
            module_id: "prefrontal".into(),
        });
        stamp.scope_ref = "runner-chat".into();
        stamp
    }

    fn scoped_tool_facts(
        module_id: &str,
        stamp: subc_protocol::scope::ScopeStamp,
    ) -> AcceptedBindFacts {
        AcceptedBindFacts::from_bind(
            &bind_identity("unattested-runner-session"),
            Some(Principal::Reserved {
                module_id: module_id.into(),
            }),
            None,
            None,
            &tool_route(),
        )
        .with_scope(Some(stamp))
    }

    fn assert_runner_head_admitted(module_id: &str) {
        let accepted = scoped_tool_facts(module_id, runner_head_stamp());
        assert!(accepted.admits_session_calls(), "{module_id}");
        assert!(accepted.agent_project_id_attested);
        assert!(accepted.session_kind_attested);
        assert!(accepted.acts_as_agent);
        assert_eq!(accepted.identity.agent_project_id, "pj-agent");
        assert_eq!(
            accepted.identity.conversation_key,
            "prefrontal-head:runner-chat:1"
        );
        assert_eq!(accepted.identity.session_kind, SessionKind::Primary);
        assert_eq!(
            accepted.identity.profile_disposition,
            ProfileDisposition::Durable
        );
        assert_eq!(
            accepted.control_operations,
            ["browser.launch", "browser.status", "browser.close"]
        );
        assert!(accepted.allows_control_operation("browser.status"));
        assert!(!accepted.allows_control_operation("browser.capture_login"));
    }

    #[test]
    fn runner_scope_admits_broca_head() {
        assert_runner_head_admitted("broca");
    }

    #[test]
    fn runner_scope_admits_thalamus_harness_head() {
        assert_runner_head_admitted("thalamus-harness");
        assert!(
            !crate::principal::trust_for_principal(&Some(Principal::Reserved {
                module_id: "thalamus-harness".into(),
            }))
            .is_first_party()
        );
    }

    fn assert_runner_scope_refused(module_id: &str, stamp: subc_protocol::scope::ScopeStamp) {
        let accepted = scoped_tool_facts(module_id, stamp);
        assert!(!accepted.admits_session_calls(), "{accepted:?}");
        assert!(!accepted.agent_project_id_attested);
        assert!(!accepted.session_kind_attested);
        assert!(!accepted.acts_as_agent);
        assert!(!accepted.allows_control_operation("browser.status"));
        // Check the admitted control case too: a blanket denial is not the rule.
        assert_runner_head_admitted("broca");
    }

    #[test]
    fn runner_scope_refuses_worker() {
        let mut stamp = runner_head_stamp();
        stamp.kind = subc_protocol::scope::ScopeKind::Worker;
        assert_runner_scope_refused("broca", stamp);
    }

    #[test]
    fn runner_scope_refuses_another_first_party_module() {
        for module_id in ["aft", "striatum"] {
            assert_runner_scope_refused(module_id, runner_head_stamp());
        }
    }

    #[test]
    fn runner_scope_refuses_unauthorized_owner() {
        assert_runner_scope_refused("broca", runner_head_stamp().with_owner_authorized(false));
    }

    #[test]
    fn runner_scope_refuses_non_prefrontal_owner() {
        let mut stamp = runner_head_stamp();
        stamp.owner = Principal::Reserved {
            module_id: "prefrontal-core".into(),
        };
        assert_runner_scope_refused("broca", stamp);
    }

    #[test]
    fn runner_scope_refuses_flow_stamp() {
        let mut stamp = runner_head_stamp();
        stamp.attributes.flow_id = Some("flow".into());
        assert_runner_scope_refused("broca", stamp);
    }

    #[test]
    fn runner_scope_refuses_run_stamp() {
        let mut stamp = runner_head_stamp();
        stamp.attributes.run_id = Some("run".into());
        assert_runner_scope_refused("broca", stamp);
    }

    #[test]
    fn the_record_carrier_is_exactly_callosums_own_route() {
        use subc_protocol::peer::{OperatorApp, RouteBindPeer};
        let reserved = |module_id: &str| {
            Some(Principal::Reserved {
                module_id: module_id.into(),
            })
        };
        let callosum = reserved(PAIRED_DEVICE_CARRIER);
        let own = BindIdentity::new(RECORD_CARRIER_HARNESS, RECORD_CARRIER_SESSION);
        let bare = RouteBindPeer::new();
        let classify =
            |principal: &Option<Principal>, identity: &BindIdentity, peer: &RouteBindPeer| {
                PairedBind::classify(principal, identity, Some(peer), None)
            };
        let carrier = classify(&callosum, &own, &bare);
        assert_eq!(carrier, PairedBind::RecordCarrier);
        assert_eq!(carrier.device(), None, "it stands for no paired device");
        for identity in [
            BindIdentity::new(RECORD_CARRIER_HARNESS, "another-session"),
            BindIdentity::new("callosum-self", RECORD_CARRIER_SESSION),
            BindIdentity::new("fed-app:", RECORD_CARRIER_SESSION),
        ] {
            assert_eq!(
                classify(&callosum, &identity, &bare),
                PairedBind::Refused,
                "{identity:?}"
            );
        }
        for peer in [
            RouteBindPeer::new().with_peer_build(Some("production".into())),
            RouteBindPeer::new().with_operator_app(Some(OperatorApp::new("x", 1))),
        ] {
            assert_eq!(classify(&callosum, &own, &peer), PairedBind::Refused);
        }
        for other in [reserved("callosum-x"), Some(Principal::Direct), None] {
            assert_eq!(classify(&other, &own, &bare), PairedBind::NotPaired);
        }
    }

    #[test]
    fn paired_devices_are_classified_only_from_callosum_with_exact_harnesses() {
        use subc_protocol::peer::{OperatorApp, RouteBindPeer};
        const PHONE: &str = "fed-phone:0123456789abcdef0123456789abcdef";
        const APP: &str = "fed-app:0123456789abcdef0123456789abcdef";
        let callosum = Some(Principal::Reserved {
            module_id: PAIRED_DEVICE_CARRIER.into(),
        });
        let production = RouteBindPeer::new().with_peer_build(Some("production".into()));
        let development = RouteBindPeer::new().with_peer_build(Some("development".into()));
        let bare = RouteBindPeer::new();
        let classify = |principal: &Option<Principal>, harness: &str, peer: &RouteBindPeer| {
            PairedBind::classify(
                principal,
                &BindIdentity::new(harness, "s"),
                Some(peer),
                None,
            )
        };
        let device = |kind, harness: &str| {
            PairedBind::Device(
                kind,
                HistoryDevice::parse(harness.split_once(':').unwrap().1).unwrap(),
            )
        };
        for (harness, peer, expected) in [
            (
                PHONE,
                &production,
                device(PairedDevice::ProductionPhone, PHONE),
            ),
            (PHONE, &bare, device(PairedDevice::UnprovenPhone, PHONE)),
            (
                PHONE,
                &development,
                device(PairedDevice::UnprovenPhone, PHONE),
            ),
            (APP, &bare, device(PairedDevice::App, APP)),
            (APP, &production, PairedBind::Refused),
            (APP, &development, PairedBind::Refused),
            (
                "fed-phone:0123456789ABCDEF0123456789ABCDEF",
                &production,
                PairedBind::Refused,
            ),
            (
                "fed-phone:0123456789abcdef0123456789abcde",
                &production,
                PairedBind::Refused,
            ),
            ("fed-app:", &bare, PairedBind::Refused),
            ("test", &bare, PairedBind::Refused),
        ] {
            assert_eq!(
                classify(&callosum, harness, peer),
                expected,
                "{harness} {peer:?}"
            );
        }
        for principal in [
            Some(Principal::Direct),
            Some(Principal::Unverified),
            None,
            Some(Principal::Reserved {
                module_id: PHONE.into(),
            }),
            Some(Principal::Reserved {
                module_id: "callosum-x".into(),
            }),
        ] {
            for harness in [PHONE, APP, "test"] {
                assert_eq!(
                    classify(&principal, harness, &production),
                    PairedBind::NotPaired
                );
            }
        }
        let operator = RouteBindPeer::new().with_operator_app(Some(OperatorApp::new("x", 1)));
        assert_eq!(classify(&callosum, APP, &operator), PairedBind::Refused);
        let scope = subc_protocol::scope::ScopeStamp::new(
            callosum.clone().unwrap(),
            "s",
            1,
            subc_protocol::scope::ScopeKind::Head,
        );
        let identity = BindIdentity::new(APP, "s");
        assert_eq!(
            PairedBind::classify(&callosum, &identity, Some(&bare), Some(&scope)),
            PairedBind::Refused
        );
        // Unreadable stamps refuse a Callosum bind and change nothing for others.
        assert_eq!(
            PairedBind::classify(&callosum, &identity, None, None),
            PairedBind::Refused
        );
        assert_eq!(
            PairedBind::classify(&Some(Principal::Direct), &identity, None, None),
            PairedBind::NotPaired
        );
    }

    #[test]
    fn peer_stamps_read_missing_keys_as_absent_and_refuse_null_bad_types_and_repeats() {
        let read = |body: &str| PairedBind::peer_stamps(body.as_bytes());
        let empty = read(r#"{"op":"route.bind"}"#).unwrap();
        assert!(empty.peer_build.is_none() && empty.operator_app.is_none());
        let stamped = read(r#"{"op":"route.bind","peer_build":"production"}"#).unwrap();
        assert_eq!(stamped.peer_build.as_deref(), Some("production"));
        for body in [
            r#"{"peer_build":null}"#,
            r#"{"operator_app":null}"#,
            r#"{"observed_peer":null}"#,
            r#"{"caller":null}"#,
            r#"{"peer_build":5}"#,
            r#"{"peer_build":["production"]}"#,
            r#"{"operator_app":"alfonso-desktop"}"#,
            r#"{"peer_build":"production","peer_build":"production"}"#,
            r#"{"peer_build":"development","peer_build":"production"}"#,
            "[]",
            "not json",
        ] {
            assert!(read(body).is_none(), "{body}");
        }
    }
}
