//! Agent provenance survives scope replacement when an agent moves computers.

use super::*;
use crate::agent_data::waiting;
use crate::broker_scopes::{Requested, Verified};
use crate::scope_watch::BrokerScopeFailure;
use tokio::time::Instant;

// Model Runner waits one second. Leave room for the conservative reply.
const QUERY_READ_LIMIT: Duration = Duration::from_millis(900);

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
pub(super) async fn query(planes: &Planes, requested: &Requested) -> Value {
    let end = Instant::now() + QUERY_READ_LIMIT;
    let deadline = crate::call_context::CALL_DEADLINE
        .try_with(|inbound| end.min(*inbound))
        .unwrap_or(end);
    let verified = match requested.verify(&planes.scopes, Some(deadline)).await {
        Ok(verified) => verified,
        Err(BrokerScopeFailure::ResyncDeadline) => {
            return serde_json::json!({
                "outcome": "session_unverified",
                "context": null,
                "session": null,
                "detail": {"retry": true},
            });
        }
        Err(BrokerScopeFailure::NotVerified) => return recorder::closed_answer(),
    };
    checked_query(planes, &verified, deadline)
        .await
        .unwrap_or_else(recorder::closed_answer)
}

async fn checked_query(
    planes: &Planes,
    verified: &Verified<'_>,
    deadline: Instant,
) -> Option<Value> {
    let agent = verified.agent_id().filter(|id| !id.is_empty())?;
    let keys = verified
        .stamps()
        .map(SessionKey::from_stamp)
        .collect::<Option<Vec<_>>>()?;
    {
        let routes = planes.routes.inner.read().unwrap();
        // A bound route can contradict the supervisor's agent attribution,
        // but only the supervisor can verify the session.
        if routes_disagree(routes.values(), &keys, agent) {
            return None;
        }
    }
    if planes.private_content.activated_view_unavailable() {
        tokio::time::timeout_at(
            deadline,
            planes.agent_data.retry_view(&planes.private_content),
        )
        .await
        .ok()?;
    }
    // The startup task normally finished this long ago. Doing it here as well
    // lets a journal that could not be read be tried again.
    tokio::time::timeout_at(deadline, Box::pin(earlier_reads::settle(planes)))
        .await
        .ok()?;
    match planes.agent_data.waiting_source() {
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
    let (answer, pending, now) = verified.read(|| {
        let routes = planes.routes.inner.read().unwrap();
        if routes_disagree(routes.values(), &keys, agent) {
            return None;
        }
        let now = crate::wall_clock_ms();
        let (answer, pending) =
            planes
                .private_content
                .read_exact(keys.first()?, keys.get(1), agent, now);
        Some((answer, pending, now))
    })??;
    if let Some(failures) = pending {
        let store = Arc::clone(&planes.private_content);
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
