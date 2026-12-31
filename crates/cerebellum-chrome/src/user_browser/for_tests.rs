//! Chrome policy fixtures and state assertions for the module's wire tests.

pub use super::document_peers::PeerScope;
pub use super::revision::{
    EXTENSION_REVISION, MINIMUM_EXTENSION_REVISION, NAVIGATION_GUARD_MIN_REVISION,
};
pub use super::website_offer::{requested_site_question, site_question};
pub use super::{
    classification_changed, command, dispatched_outcome, invoke, mutating_plan, origin, refusal,
    serve_inner, validate, InputCheck, CONSENT_DEADLINE, OBSERVER_WAIT, SITE_DENY,
};

use super::{
    AcceptedBindFacts, BackendNodeIdentity, CancelHandle, FrameDocument, HazardClass, Route,
    Services, Severity, UserBrowser, UserBrowserBridge, Value,
};
use super::{
    Context, Document, InvocationGrant, ShownRef, SiteCardEffects, SiteCardHold, SiteCardHolders,
    Snapshot, State,
};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::sync::Arc;

impl UserBrowser {
    pub fn state_for_test(&self) -> impl Deref<Target = State> + '_ {
        self.state()
    }

    pub fn seed_claim_for_test(&self, tab: String, route: Route) {
        self.state().claims.insert(tab, Arc::new(route));
    }

    pub fn replace_claim_for_test(&self, tab: &str) {
        let mut state = self.state();
        let replacement = Arc::new(state.claim_owner(tab).unwrap());
        state.claims.insert(tab.to_owned(), replacement);
    }

    pub fn require_document_peers_for_test(&self, required: bool) {
        self.strict_document_peers
            .store(required, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn grants_for_test(&self) -> &super::StandingBrowserGrants {
        &self.grants
    }

    pub fn workers_available_for_test(&self) -> usize {
        self.workers.available()
    }

    pub fn seed_unconfirmed_input_for_test(
        &self,
        route: Route,
        action: &str,
        args: &Value,
        budget: &cerebellum_core::budgets::ActionBudget,
    ) {
        let execution = self.execution(route, action, args, budget);
        execution.begin(true);
        execution.finish(true, false);
    }

    pub fn owned_for_test(&self, route: Route, tab: &str, connection: u64) -> Result<(), Value> {
        self.owned(route, tab, connection)
    }

    pub fn set_claim_clock_for_test(&self, now: std::time::Instant) {
        self.set_claim_clock(now);
    }
}

impl State {
    pub fn claim_owner_for_test(&self, tab: &str) -> Option<Route> {
        self.claim_owner(tab)
    }

    pub fn claims_for_test(&self) -> &BTreeMap<String, Arc<Route>> {
        &self.claims
    }

    pub fn snapshots_for_test(&self) -> &BTreeMap<String, Snapshot> {
        &self.snapshots
    }

    pub fn snapshot_order_for_test(&self) -> &Vec<String> {
        &self.snapshot_order
    }

    pub fn ended_routes_for_test(&self) -> &BTreeSet<Route> {
        &self.ended_routes
    }

    pub fn settlement_noted_for_test(&self) -> &BTreeSet<String> {
        &self.settlement_noted
    }

    pub fn unobserved_blank_for_test(&self) -> &BTreeSet<String> {
        &self.unobserved_blank
    }
}

impl Snapshot {
    pub fn refs_for_test(&self) -> &BTreeMap<String, ShownRef> {
        &self.refs
    }

    pub fn outline_refs_for_test(&self) -> &[(FrameDocument, Vec<(u64, u64)>)] {
        &self.outline_refs
    }
}

impl ShownRef {
    pub fn frame_for_test(&self) -> &FrameDocument {
        &self.frame
    }

    pub fn identity_for_test(&self) -> &BackendNodeIdentity {
        &self.identity
    }
}

impl SiteCardHolders {
    pub fn holds_for_test(&self, id: &str) -> bool {
        self.holds(id)
    }

    pub fn holders_for_test(&self, id: &str) -> Option<usize> {
        self.0.lock().unwrap().get(id).copied()
    }
}

pub fn apply_site_card_for_test(
    holders: Arc<SiteCardHolders>,
    grants: &Arc<cerebellum_permissions::agent_grants::AgentGrants>,
    desk: &Arc<cerebellum_permissions::cingulate_client::desk::ConsentDesk>,
    card: &super::RaisedCard,
    record: &super::Record,
    ending: &super::Ending,
) -> Result<super::AppliedSettlement, super::ApplyFailed> {
    use super::ConsentEffects;
    SiteCardEffects {
        holders,
        agent_grants: Arc::downgrade(grants),
        desk: Arc::downgrade(desk),
    }
    .apply(card, record, ending)
}

pub fn hold_site_card_for_test<'a>(holders: &'a SiteCardHolders, id: &str) -> impl Sized + use<'a> {
    SiteCardHold::enter(holders, id)
}

pub struct PolicyContext<'a>(Context<'a>);

impl<'a> PolicyContext<'a> {
    pub fn new(
        services: &'a Services<'a>,
        facts: &'a AcceptedBindFacts,
        route: Route,
        cancel: CancelHandle,
        connection: u64,
        action: &'a str,
    ) -> Self {
        Self(Context {
            planes: services,
            facts,
            route,
            inbound: route,
            cancel,
            connection,
            action,
            key: None,
            waited_for_revoke_drain: Default::default(),
        })
    }

    pub async fn authorize(
        &self,
        origin: &str,
        severity: Severity,
        hazards: BTreeSet<HazardClass>,
    ) -> Result<InvocationGrant, Value> {
        self.0.authorize(origin, severity, hazards).await
    }

    pub async fn authorize_site(
        &self,
        origin: &str,
        severity: Severity,
        hazards: BTreeSet<HazardClass>,
        peer: PeerScope,
        usage: agent_enforcement::SiteUse<'_>,
    ) -> Result<InvocationGrant, Value> {
        self.0
            .authorize_site(origin, severity, hazards, peer, usage)
            .await
    }

    pub fn granted(
        &self,
        origin: &str,
        severity: Severity,
        hazards: &BTreeSet<HazardClass>,
        grant: Option<&InvocationGrant>,
    ) -> bool {
        self.0.granted(origin, severity, hazards, grant)
    }

    pub async fn observed_document(&self, tab: &str) -> Result<Document, Value> {
        self.0.observed_document(tab).await
    }

    pub async fn capture(
        &self,
        tab: &str,
        args: &Value,
        document: &Document,
        grant: &InvocationGrant,
    ) -> Result<Value, Value> {
        super::capture(&self.0, tab, args, document, grant.into(), None).await
    }
}

impl InvocationGrant {
    pub fn checked_coverage_for_test(
        &self,
        origin: &str,
        severity: Severity,
        hazards: &BTreeSet<HazardClass>,
    ) -> bool {
        self.covers(origin, severity, hazards)
    }

    pub fn authorizing_row_for_test(
        &self,
    ) -> Option<&cerebellum_permissions::agent_grants::GrantUse> {
        self.authorizing_row.as_ref()
    }

    pub fn into_authorizing_row_for_test(
        self,
    ) -> Option<cerebellum_permissions::agent_grants::GrantUse> {
        self.authorizing_row
    }

    pub fn classification_for_test(
        &self,
    ) -> Option<&Arc<cerebellum_permissions::agent_grants::ClassificationUse>> {
        self.classification.as_ref()
    }

    pub fn is_all_sites_for_test(&self) -> bool {
        self.is_all_sites()
    }
}

pub fn decode_refusal_for_test(
    detail: Value,
    input_dispatched: bool,
) -> Result<(Value, Option<bool>), Value> {
    use crate::user_browser_bridge::{ActionOutcome, Reason, Terminal};
    super::decode_invocation(
        "cdp",
        super::revision::MINIMUM_EXTENSION_REVISION,
        EXTENSION_REVISION,
        ActionOutcome {
            id: 1,
            epoch: 1,
            phases: vec![],
            terminal: Terminal::Refused,
            reason: Some(Reason::ExtensionRefused),
            extension_reason: Some(detail.to_string()),
            attachment_revision_mismatch: None,
            input_dispatched: Some(input_dispatched),
            result: None,
            remedy: None,
        },
    )
}

pub async fn empty_plan_for_test(
    bridge: &UserBrowserBridge,
    route: Route,
    tab: &str,
    connection: u64,
    cancel: &CancelHandle,
) -> Result<(), Value> {
    super::plan(
        bridge,
        route,
        tab,
        connection,
        None,
        cancel,
        vec![],
        false,
        None,
    )
    .await
    .map(|_| ())
}

pub mod agent_enforcement {
    pub use super::super::agent_enforcement::SiteUse;
}

pub mod edit_text {
    pub use super::super::edit_text::{needed, METHOD};
}

pub mod functions {
    pub use super::super::functions::{APPEND_CARET, SELECT};
}

pub mod input {
    pub use super::super::input::NATIVE_SELECT_METHOD;
}

pub mod observer {
    pub use super::super::observer::unavailable;
}

pub mod revision {
    pub use super::super::revision::{
        needed, EXTENSION_REVISION, MINIMUM_EXTENSION_REVISION, NAVIGATION_GUARD_MIN_REVISION,
        PRESENT_MIN_REVISION,
    };
}

pub mod settle {
    pub use super::super::settle::METHOD;
}

pub mod typing {
    pub use super::super::typing::{
        HAS_FOCUS_METHOD, PREPARE_TYPE_CLEAR_METHOD, TYPE_CLEAR_STATE_METHOD,
    };
}

pub mod unproven {
    pub use super::super::unproven::TAB_BUSY_REMEDY;
}

pub use super::unconfirmed_read::LIMIT as UNCONFIRMED_READ_LIMIT;
