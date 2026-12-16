//! Agent provenance survives scope replacement when an agent moves computers.

use super::*;
use crate::agent_data::waiting;
use subc_protocol::session::{ModuleControlRequestFromModule, ModuleControlResponseToModule};
use tokio::time::Instant;

pub(crate) fn bound_agent(planes: &Planes, scope: &str) -> Option<String> {
    planes
        .routes
        .inner
        .read()
        .unwrap()
        .values()
        .filter_map(|facts| facts.scope.as_ref())
        .filter(|stamp| stamp.scope_ref == scope)
        .find_map(|stamp| {
            stamp
                .attributes
                .agent_id
                .clone()
                .filter(|id| !id.is_empty())
        })
}

/// The longest a query spends resolving agents and asking Entorhinal about
/// them, so a conservative answer still fits Broca's one-second budget.
const QUERY_READ_LIMIT: Duration = Duration::from_millis(900);

/// What the live routes bound to one scope ref say about its agent.
enum Binding {
    /// No live route carries an agent id for this scope ref.
    Unbound,
    /// Every live route for this scope ref has one owner, and every one that
    /// carries an agent id names the same agent.
    Agent(String),
    /// The routes name different agents, or the same ref under different
    /// owners: the identity is ambiguous.
    Contradictory,
}

fn binding(planes: &Planes, scope: &str) -> Binding {
    let routes = planes.routes.inner.read().unwrap();
    let stamps: Vec<_> = routes
        .values()
        .filter_map(|facts| facts.scope.as_ref())
        .filter(|stamp| stamp.scope_ref == scope)
        .collect();
    let mut owners = stamps.iter().map(|stamp| &stamp.owner);
    if let Some(first) = owners.next() {
        if owners.any(|owner| owner != first) {
            return Binding::Contradictory;
        }
    }
    // A route without an agent id says nothing either way; it neither
    // names nor contradicts an agent.
    let mut agents = stamps.iter().filter_map(|stamp| {
        stamp
            .attributes
            .agent_id
            .as_deref()
            .filter(|id| !id.is_empty())
    });
    match agents.next() {
        None => Binding::Unbound,
        Some(first) if agents.all(|agent| agent == first) => Binding::Agent(first.to_owned()),
        Some(_) => Binding::Contradictory,
    }
}

/// The agent `scope` belongs to: from its live routes when they agree, else
/// from the prefrontal owner's description of the scope. `None` when the
/// identity is unknown, ambiguous or could not be read by `deadline`.
async fn resolve_agent(planes: &Planes, scope: &str, deadline: Instant) -> Option<String> {
    match binding(planes, scope) {
        Binding::Agent(agent) => return Some(agent),
        Binding::Contradictory => return None,
        Binding::Unbound => {}
    }
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .min(planes.scopes.describe_timeout);
    if timeout.is_zero() {
        return None;
    }
    let lookup = async {
        let response = planes
            .scopes
            .control
            .request_connected(
                &ModuleControlRequestFromModule::ScopeDescribe {
                    owner: subc_protocol::Principal::Reserved {
                        module_id: cerebellum_core::principal::SESSION_CALLER_MODULE_ID.into(),
                    },
                    scope_ref: scope.to_owned(),
                },
                timeout,
            )
            .await;
        let Some(crate::scope_watch::ControlAnswer::Response(body)) = response else {
            return None;
        };
        let ModuleControlResponseToModule::ScopeDescribe {
            owner_synced: true,
            status: subc_protocol::scope::ScopeStatus::Live,
            scope_epoch: Some(epoch),
            scope: Some(stamp),
            ..
        } = serde_json::from_value(body).ok()?
        else {
            return None;
        };
        if stamp.scope_ref != scope
            || stamp.scope_epoch != epoch
            || !cerebellum_core::principal::is_prefrontal(&stamp.owner)
        {
            return None;
        }
        stamp.attributes.agent_id.filter(|id| !id.is_empty())
    };
    tokio::time::timeout(timeout, lookup).await.ok().flatten()
}

/// Resolves every scope's agent, stopping at the first that cannot be
/// resolved: one unknown agent already makes the answer private.
async fn resolve_all(planes: &Planes, scopes: &[&str], deadline: Instant) -> Vec<Option<String>> {
    let mut agents = Vec::new();
    for scope in scopes {
        let agent = resolve_agent(planes, scope, deadline).await;
        let unknown = agent.is_none();
        agents.push(agent);
        if unknown {
            break;
        }
    }
    agents
}

/// Answers `private_content.query` for the scope union `scopes`.
///
/// An agent that moved here may have read private content on the computer it
/// came from, and its flags arrive only when this computer imports the move's
/// cut. So for a participant a move can reach, every scope's agent is resolved
/// even when no flags are held here, and Entorhinal is asked once per distinct
/// agent whether a move is still arriving. Only a plain `waiting: false` for
/// that agent clears it; any other answer, or none by the deadline, answers
/// private with every source. Local flags are read last, so flags imported
/// while the query waited are included.
pub(super) async fn query(planes: &Planes, scopes: &[&str]) -> Value {
    let end = Instant::now() + QUERY_READ_LIMIT;
    let deadline = crate::call_context::CALL_DEADLINE
        .try_with(|inbound| end.min(*inbound))
        .unwrap_or(end);
    let agents = match planes.agent_data.waiting_source() {
        // No move reaches this participant, so an agent with no flags here
        // has none anywhere.
        waiting::Source::Isolated => {
            let has_agents = planes
                .private_content
                .state
                .lock()
                .unwrap()
                .document
                .agents
                .values()
                .any(|sources| !sources.is_empty());
            if has_agents {
                resolve_all(planes, scopes, deadline).await
            } else {
                Vec::new()
            }
        }
        waiting::Source::Unwired => vec![None],
        waiting::Source::Wired(opener) => {
            let mut agents = resolve_all(planes, scopes, deadline).await;
            if agents.iter().all(Option::is_some) {
                let mut distinct: Vec<&str> = Vec::new();
                for agent in agents.iter().flatten() {
                    if !distinct.contains(&agent.as_str()) {
                        distinct.push(agent);
                    }
                }
                let mut reader = waiting::WaitingReader::new(opener, deadline);
                let mut cleared = true;
                for agent in distinct {
                    if reader.read(agent).await != Ok(waiting::Waiting::NotWaiting) {
                        cleared = false;
                        break;
                    }
                }
                if !cleared {
                    agents.push(None);
                }
            }
            agents
        }
    };
    planes
        .private_content
        .answer_agents(scopes, &agents, crate::wall_clock_ms())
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
