//! Agent provenance survives scope replacement when an agent moves computers.

use super::*;
use crate::agent_data::waiting;
use crate::broker_scopes::Requested;
use subc_protocol::scope::ScopeParent;
use tokio::time::Instant;

// Model Runner waits one second. Leave room for the conservative reply.
const QUERY_READ_LIMIT: Duration = Duration::from_millis(900);

/// A delivery may lack a local route for its parent. Keep the flag
/// unattributed when transferring it to another computer rather than guessing
/// the parent's identity from its reference alone.
pub(super) fn bound_parent_agent(planes: &Planes, parent: &ScopeParent) -> Option<String> {
    let routes = planes.routes.inner.read().unwrap();
    let mut agents = routes
        .values()
        .filter_map(|facts| facts.scope.as_ref())
        .filter(|s| {
            s.owner == parent.owner
                && s.scope_ref == parent.scope_ref
                && s.scope_epoch == parent.scope_epoch
        })
        .filter_map(|s| s.attributes.agent_id.as_deref().filter(|id| !id.is_empty()));
    let first = agents.next()?;
    agents.all(|other| other == first).then(|| first.to_owned())
}

/// Even an empty local store cannot clear a session until we know whose
/// flags to look for and whether a transfer of those flags is still pending.
pub(super) async fn query(planes: &Planes, requested: &Requested) -> Value {
    let end = Instant::now() + QUERY_READ_LIMIT;
    let deadline = crate::call_context::CALL_DEADLINE
        .try_with(|inbound| end.min(*inbound))
        .unwrap_or(end);
    checked_query(planes, requested, deadline)
        .await
        .unwrap_or_else(|| json!({"private_content":true,"sources":SOURCES}))
}

async fn checked_query(planes: &Planes, requested: &Requested, deadline: Instant) -> Option<Value> {
    let verified = requested.verify(&planes.scopes, Some(deadline)).await?;
    let mut agents = Vec::with_capacity(2);
    let mut refs = Vec::with_capacity(2);
    {
        let routes = planes.routes.inner.read().unwrap();
        for stamp in verified.stamps() {
            let agent = stamp
                .attributes
                .agent_id
                .as_deref()
                .filter(|id| !id.is_empty())?;
            // A route may disagree, never stand in for a live description.
            if routes
                .values()
                .filter_map(|facts| facts.scope.as_ref())
                .any(|s| {
                    s.owner == stamp.owner
                        && s.scope_ref == stamp.scope_ref
                        && s.scope_epoch == stamp.scope_epoch
                        && s.attributes
                            .agent_id
                            .as_deref()
                            .is_some_and(|id| id != agent)
                })
            {
                return None;
            }
            agents.push(agent);
            refs.push(stamp.scope_ref.as_str());
        }
    }
    match planes.agent_data.waiting_source() {
        waiting::Source::Isolated => {}
        waiting::Source::Unwired => return None,
        waiting::Source::Wired(opener) => {
            let mut reader = waiting::WaitingReader::new(opener, deadline);
            for (index, agent) in agents.iter().enumerate() {
                if !agents[..index].contains(agent)
                    && reader.read(agent).await != Ok(waiting::Waiting::NotWaiting)
                {
                    return None;
                }
            }
        }
    }
    // Read last: flags arriving while we waited must affect this answer.
    verified.read(|| {
        let now = crate::wall_clock_ms();
        if let ([child, parent], [agent, parent_agent]) = (&refs[..], &agents[..]) {
            planes
                .private_content
                .propagate(child, agent, parent, parent_agent, now);
        }
        planes.private_content.answer_agents(&refs, &agents, now)
    })
}

impl PrivateContent {
    pub(crate) fn export_agent(&self, agent: &str) -> BTreeSet<Source> {
        let mut state = self.state.lock().unwrap();
        let now = crate::wall_clock_ms();
        prune(&mut state.document, now);
        let mut sources = state
            .document
            .agents
            .get(agent)
            .cloned()
            .unwrap_or_default();
        for marks in state
            .document
            .heads
            .values()
            .chain(state.document.runs.values())
        {
            for (source, mark) in marks {
                match mark.agent() {
                    Some(owner) if owner == agent => {
                        sources.insert(*source);
                    }
                    None => {
                        sources.insert(Source::Unattributed);
                    }
                    _ => {}
                }
            }
        }
        if state.fails_closed(now) {
            sources.insert(Source::Unattributed);
        }
        sources
    }

    pub(crate) async fn import_agent(
        self: &Arc<Self>,
        agent: &str,
        sources: &BTreeSet<Source>,
    ) -> bool {
        let failures = {
            let mut state = self.state.lock().unwrap();
            state.document.version = 3;
            state
                .document
                .agents
                .entry(agent.to_owned())
                .or_default()
                .extend(sources);
            state.failures
        };
        self.path.is_none() || self.write(failures, crate::wall_clock_ms()).await
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod waiting_tests;
