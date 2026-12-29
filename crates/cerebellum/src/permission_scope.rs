//! Permission authority follows the calling scope, not the head a worker names.

use cerebellum_core::identity::{AcceptedBindFacts, SessionKind};
use subc_protocol::scope::{ScopeKind, ScopeStamp, ScopeStatus};
use subc_protocol::{session::ModuleControlResponseToModule, Principal};

use crate::agent_grants::GrantHolder;

mod key;
pub use key::ScopeKey;

#[derive(Clone)]
pub(crate) struct ResolvedWorker {
    parent: ScopeKey,
    worker: ScopeKey,
    holder: GrantHolder,
}

#[cfg(test)]
impl ResolvedWorker {
    pub(crate) fn inspect_binding(&self) -> (&ScopeKey, &GrantHolder) {
        (&self.parent, &self.holder)
    }
}

tokio::task_local! {
    // A head may end between calls, so a successful lookup must never become
    // route-wide authority. All grant readers in this call share this answer.
    pub(crate) static WORKER_HOLDER: Option<ResolvedWorker>;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeadRefusal {
    NoHolder,
    Unavailable,
}

/// Session stamps are the daemon-accepted identity records. A worker's record
/// names its parent head session rather than an agent, so use the head resolved
/// for this call. A head already carries its agent id; a project path proves none.
pub(crate) fn cursor_agent(
    facts: &AcceptedBindFacts,
    worker: Option<&ResolvedWorker>,
) -> Option<String> {
    let facts = facts.head_context();
    if is_worker(facts) {
        return worker.map(|worker| match &worker.holder {
            GrantHolder::Head { agent_id } | GrantHolder::Worker { agent_id, .. } => {
                agent_id.clone()
            }
        });
    }
    facts
        .scope
        .as_ref()
        .filter(|stamp| stamp.kind == ScopeKind::Head && stamp.owner_authorized)
        .and_then(|stamp| stamp.attributes.agent_id.clone())
        .filter(|id| !id.is_empty())
}

pub(crate) fn worker_parent(facts: &AcceptedBindFacts) -> Option<ScopeKey> {
    let stamp = facts.scope.as_ref()?;
    let parent = stamp.parent.as_ref()?;
    (stamp.kind == ScopeKind::Worker
        && stamp.owner_authorized
        && cerebellum_core::principal::is_prefrontal(&stamp.owner)
        && parent.owner == stamp.owner
        && facts
            .principal
            .as_ref()
            .is_some_and(cerebellum_core::principal::is_prefrontal)
        && stamp.attributes.flow_id.is_none()
        && facts.flow_id.is_none())
    .then(|| ScopeKey {
        owner: parent.owner.clone(),
        scope_ref: parent.scope_ref.clone(),
        scope_epoch: parent.scope_epoch,
    })
}

/// Verify the daemon's description of the parent stamped on this call before
/// any grant is read or minted. The caller sends the request on its daemon
/// connection and limits it to the remaining call time and describe timeout.
pub(crate) async fn resolve_worker(
    facts: &AcceptedBindFacts,
    describe: impl AsyncFnOnce(Principal, String) -> Option<serde_json::Value>,
) -> Result<Option<ResolvedWorker>, HeadRefusal> {
    let Some(stamp) = facts.scope.as_ref().filter(|s| s.kind == ScopeKind::Worker) else {
        return Ok(None);
    };
    let parent = worker_parent(facts).ok_or(HeadRefusal::NoHolder)?;
    let answer = describe(parent.owner.clone(), parent.scope_ref.clone()).await;
    let agent_id = described_head_agent(answer, &parent)?;
    Ok(Some(ResolvedWorker {
        parent,
        worker: ScopeKey::from_stamp(stamp),
        holder: GrantHolder::Worker {
            agent_id,
            // Revival keeps this ref; a fresh task gets a different one.
            scope_ref: stamp.scope_ref.clone(),
        },
    }))
}

fn described_head_agent(
    answer: Option<serde_json::Value>,
    parent: &ScopeKey,
) -> Result<String, HeadRefusal> {
    let Some(body) = answer else {
        return Err(HeadRefusal::Unavailable);
    };
    let Ok(ModuleControlResponseToModule::ScopeDescribe {
        status,
        scope_epoch,
        owner_synced,
        scope,
        ..
    }) = serde_json::from_value(body)
    else {
        return Err(HeadRefusal::Unavailable);
    };
    // After a daemon restart an owner has not yet published its full set.
    // Absence at that point is unknown, not proof that the head ended.
    if !owner_synced {
        return Err(HeadRefusal::Unavailable);
    }
    if status != ScopeStatus::Live || scope_epoch != Some(parent.scope_epoch) {
        return Err(HeadRefusal::NoHolder);
    }
    let head = scope.ok_or(HeadRefusal::NoHolder)?;
    if head.kind != ScopeKind::Head
        || head.owner != parent.owner
        || head.scope_ref != parent.scope_ref
        || head.scope_epoch != parent.scope_epoch
    {
        return Err(HeadRefusal::NoHolder);
    }
    head.attributes
        .agent_id
        .filter(|id| !id.is_empty())
        .ok_or(HeadRefusal::NoHolder)
}

/// Resolve authority from accepted admission facts and this call's daemon lookup.
/// A flow attribute alone is not delegation, and a caller-controlled project
/// directory cannot establish the agent identity used to hold permissions.
pub(crate) fn authorizing_holder(facts: &AcceptedBindFacts) -> Option<GrantHolder> {
    let facts = facts.head_context();
    if facts.flow_id.is_none()
        && facts
            .scope
            .as_ref()
            .is_some_and(|stamp| stamp.attributes.flow_id.is_some())
    {
        return None;
    }
    if let Some(stamp) = facts.scope.as_ref().filter(|s| s.kind == ScopeKind::Worker) {
        let parent = worker_parent(facts)?;
        return WORKER_HOLDER
            .try_with(|resolved| {
                resolved
                    .as_ref()
                    .filter(|resolved| resolved.parent == parent && resolved.worker.names(stamp))
                    .map(|resolved| resolved.holder.clone())
            })
            .ok()
            .flatten();
    }
    if !facts.agent_project_id_attested
        || !facts.session_kind_attested
        || facts.identity.agent_project_id.is_empty()
    {
        return None;
    }
    let agent_id = facts.identity.agent_project_id.clone();
    if facts.flow_id.is_some() {
        let stamp = facts.scope.as_ref()?;
        return (cerebellum_core::identity::flow_carrier_admitted(stamp, &facts.principal)
            && stamp.attributes.delegates
            && facts.acts_as_agent
            && stamp.attributes.agent_id.as_deref() == Some(agent_id.as_str()))
        .then_some(GrantHolder::Head { agent_id });
    }
    (facts.acts_as_agent
        && !is_worker(facts)
        && facts.identity.session_kind == SessionKind::Primary)
        .then_some(GrantHolder::Head { agent_id })
}

pub(crate) fn minting_holder(facts: &AcceptedBindFacts) -> Option<GrantHolder> {
    facts
        .flow_id
        .is_none()
        .then(|| authorizing_holder(facts))
        .flatten()
}

pub(crate) fn is_worker(facts: &AcceptedBindFacts) -> bool {
    facts
        .scope
        .as_ref()
        .is_some_and(|stamp| stamp.kind == ScopeKind::Worker)
        || facts.identity.session_kind == SessionKind::Subagent
}

/// Return a scope for an admitted, non-flow head or worker call. Workers carry
/// a parent rather than an agent identity: `LiveCall` requires that parent,
/// and Cingulate resolves it to a live head. A worker must still pass the same
/// admitted-caller check as a head session.
pub(crate) fn card_stamp(facts: &AcceptedBindFacts) -> Option<&ScopeStamp> {
    let facts = facts.head_context();
    (facts.admits_session_calls()
        && facts.flow_id.is_none()
        && (facts.agent_project_id_attested
            || facts
                .scope
                .as_ref()
                .is_some_and(|stamp| stamp.kind == ScopeKind::Worker)))
    .then_some(facts.scope.as_ref())
    .flatten()
}

pub(crate) mod correlations;
#[cfg(test)]
mod prefrontal_alias_tests;
