//! Agent provenance survives scope replacement when an agent moves computers.

use super::*;
use crate::agent_data::{waiting, Participant};
use subc_protocol::scope::ScopeStamp;
use tokio::time::Instant;

pub(crate) trait VerifiedSession: Sync {
    fn agent_id(&self) -> Option<&str>;
    fn stamps(&self) -> [Option<&ScopeStamp>; 2];

    /// Catch a contradiction before starting any wait. A route snapshot cannot
    /// prove liveness and must not be used to read the store.
    fn inspect_routes(&self, visit: &mut VisitRoutes<'_>);

    /// Read only while the supervisor's scopes remain current and the route
    /// set is locked. The visitor is not called after the verification expires.
    fn read_current(&self, visit: &mut VisitRoutes<'_>);
}

fn routes_disagree<'a>(
    routes: impl Iterator<Item = &'a AcceptedBindFacts>,
    keys: &[SessionKey],
    agent: &str,
) -> bool {
    routes
        .filter_map(|facts| facts.scope.as_ref())
        .any(|stamp| {
            keys.iter().any(|key| key.matches(stamp))
                && stamp.attributes.agent_id.as_deref() != Some(agent)
        })
}

/// Even an empty local store cannot clear a session until we know whose
/// flags to look for and whether a transfer of those flags is still pending.
pub(crate) async fn checked_query(
    participant: &Arc<Participant>,
    store: &Arc<PrivateContent>,
    verified: &dyn VerifiedSession,
    deadline: Instant,
) -> Option<Value> {
    let agent = verified.agent_id().filter(|id| !id.is_empty())?;
    let keys = verified
        .stamps()
        .into_iter()
        .flatten()
        .map(SessionKey::from_stamp)
        .collect::<Option<Vec<_>>>()?;
    // A bound route can contradict the supervisor's agent attribution,
    // but only the supervisor can verify the session.
    let mut agrees = false;
    verified.inspect_routes(&mut |routes| agrees = !routes_disagree(routes, &keys, agent));
    if !agrees {
        return None;
    }
    if store.activated_view_unavailable() {
        tokio::time::timeout_at(deadline, participant.retry_view(store))
            .await
            .ok()?;
    }
    match participant.waiting_source() {
        waiting::Source::Isolated => {}
        waiting::Source::Unwired => return None,
        waiting::Source::Wired(opener) => {
            let mut reader = waiting::WaitingReader::new(opener, deadline);
            if !reader.is_exactly_settled(agent).await {
                return None;
            }
        }
    }
    // Read last: flags arriving while we waited must affect this answer.
    let mut result = None;
    verified.read_current(&mut |routes| {
        if routes_disagree(routes, &keys, agent) {
            return;
        }
        let Some(first) = keys.first() else { return };
        let now = crate::wall_clock_ms();
        let (answer, pending) = store.read_exact(first, keys.get(1), agent, now);
        result = Some((answer, pending, now));
    });
    let (answer, pending, now) = result?;
    if let Some(failures) = pending {
        let store = Arc::clone(store);
        tokio::spawn(async move { store.write(failures, now).await });
    }
    Some(answer)
}

impl PrivateContent {
    pub(crate) fn export_agent(&self, agent: &str) -> BTreeSet<Source> {
        self.export_agent_at(agent, crate::wall_clock_ms())
    }

    pub(crate) fn export_agent_at(&self, agent: &str, now: u64) -> BTreeSet<Source> {
        let mut state = self.state.lock().unwrap();
        prune(&mut state.document, now);
        let mut sources = state.permanent_labels(agent);
        let mut exact = state
            .document
            .sessions
            .heads
            .values()
            .chain(state.document.sessions.runs.values());
        let legacy = state
            .document
            .heads
            .values()
            .chain(state.document.runs.values());
        for marks in legacy.chain(exact.clone().map(|row| &row.marks)) {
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
        if exact.any(|row| {
            row.vetoes
                .keys()
                .any(|owner| owner.as_deref().is_none_or(|id| id == agent))
        }) {
            sources.insert(Source::Unattributed);
        }
        if state.fails_closed(now) {
            sources.insert(Source::Unattributed);
        }
        sources
    }

    /// Only a failed load hides the legacy permanent labels; other
    /// fail-closed causes still allow those labels to be read and merged.
    pub(crate) fn agent_labels_readable(&self) -> bool {
        !self.state.lock().unwrap().load_failed
    }

    pub(crate) fn legacy_agent_labels<'a>(
        &self,
        owners: impl Iterator<Item = &'a String>,
    ) -> Option<Activated> {
        let state = self.state.lock().unwrap();
        (!state.load_failed).then(|| {
            owners
                .map(|owner| {
                    (
                        owner.clone(),
                        state
                            .document
                            .agents
                            .get(owner)
                            .cloned()
                            .unwrap_or_default(),
                    )
                })
                .collect()
        })
    }

    /// Seed permanent legacy labels for tests of earlier checkpoints and local persistence.
    #[cfg(test)]
    pub(crate) async fn import_agent(
        self: &Arc<Self>,
        agent: &str,
        sources: &BTreeSet<Source>,
    ) -> bool {
        let failures = {
            let mut state = self.state.lock().unwrap();
            state.document.version = state.document.version.max(3);
            state
                .document
                .agents
                .entry(agent.to_owned())
                .or_default()
                .extend(sources);
            self.path.as_ref().map(|_| state.schedule_write())
        };
        match failures {
            None => true,
            Some(failures) => self.write(failures, crate::wall_clock_ms()).await,
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod waiting_tests;
