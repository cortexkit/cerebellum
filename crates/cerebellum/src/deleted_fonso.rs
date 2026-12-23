//! When a Fonso is deleted or merged into another, its permissions, its open
//! approval cards and its own browser with every sign-in go too.
//!
//! Agents and Projects never gives such an id to a Fonso again. An archived or
//! moved Fonso can come back, so it loses nothing here, and neither does one
//! that Agents and Projects doesn't know or answers about in a new way.
//!
//! The work runs at the start, when Agents and Projects says that its registry
//! changed, and when the bus was away. There is no timer: what fails is tried
//! again the next time.

mod browser;
mod identity;
mod permissions;

#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard, PoisonError},
};

use serde_json::json;

use crate::{
    ability_catalog::route::CatalogOpener,
    browser_session::BrowserSessions,
    journal::{
        GoverningObservation, GrantDecision, JournalEntry, JournalIdentity, Phase, SessionKind,
        FORMAT_VERSION,
    },
    Planes,
};
pub(crate) use identity::RESOLVE;

/// How many rows of each kind were durably removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts(BTreeMap<&'static str, usize>);

impl Counts {
    pub(crate) fn add(&mut self, kind: &'static str, count: usize) {
        if count > 0 {
            *self.0.entry(kind).or_default() += count;
        }
    }
}

/// What this process knows about Fonsos that no longer exist.
#[derive(Default)]
pub(crate) struct Ended(Mutex<State>);

#[derive(Default)]
struct State {
    agents: BTreeSet<String>,
    /// The conversations in which each Fonso started a browser. A browser can
    /// outlive the route that started it.
    launches: BTreeMap<String, BTreeSet<String>>,
    /// Removals whose journal row couldn't be written yet.
    unjournaled: BTreeMap<String, Counts>,
    /// Gone Fonsos whose browser the last attempt left as it was.
    browsers_left: BTreeSet<String>,
    /// Whether a folder of a removed browser is still partly on the disk.
    folders_left: bool,
}

/// What `ck health` says while [`Ended::has_browser_left`]. The product owner
/// hasn't approved the wording yet.
pub(crate) const BROWSER_LEFT_MESSAGE: &str = "The browser of a deleted Fonso couldn't be removed yet, so its sign-ins may still be on this computer. Restart the computer to try again.";

impl Ended {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether this Fonso was deleted or merged into another.
    pub(crate) fn has_ended(&self, agent: &str) -> bool {
        self.state().agents.contains(agent)
    }

    /// Whether sign-ins of a deleted Fonso may still be on this computer.
    pub(crate) fn has_browser_left(&self) -> bool {
        let state = self.state();
        state.folders_left || !state.browsers_left.is_empty()
    }

    /// Whether this Fonso may start a browser. Its conversation must already
    /// hold the launch slot.
    pub(crate) fn admit_launch(
        &self,
        sessions: &BrowserSessions,
        identity: &cerebellum_core::identity::RouteIdentity,
    ) -> bool {
        let mut state = self.state();
        if state.agents.contains(&identity.agent_project_id) {
            return false;
        }
        let conversations = state
            .launches
            .entry(identity.agent_project_id.clone())
            .or_default();
        conversations.retain(|conversation| sessions.has_open_session(conversation));
        conversations.insert(identity.conversation_key.clone());
        true
    }

    /// From here on the Fonso starts no browser. Returns the conversations in
    /// which it already did.
    fn end(&self, agent: &str) -> BTreeSet<String> {
        let mut state = self.state();
        state.agents.insert(agent.to_owned());
        state.launches.get(agent).cloned().unwrap_or_default()
    }
}

/// Stops the work when the module ends.
#[cfg(not(test))]
pub(crate) struct Task(tokio::task::JoinHandle<()>);

#[cfg(not(test))]
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(not(test))]
pub(crate) fn start(planes: Planes) -> Option<Task> {
    let consumer = planes.catalog.clone()?;
    Some(Task(tokio::spawn(async move {
        run(&planes, consumer.opener(), consumer.registry_changes()).await;
    })))
}

/// Changes that arrive during one pass lead to one more pass after it.
async fn run(
    planes: &Planes,
    opener: &dyn CatalogOpener,
    mut changes: tokio::sync::watch::Receiver<()>,
) {
    loop {
        changes.borrow_and_update();
        sweep(planes, opener).await;
        if changes.changed().await.is_err() {
            return;
        }
    }
}

async fn sweep(planes: &Planes, opener: &dyn CatalogOpener) {
    write_missing_journal_rows(planes).await;
    browser::finish_deletions(planes).await;
    let known = known_agents(planes).await;
    planes
        .deleted_fonsos
        .state()
        .browsers_left
        .retain(|agent| known.contains(agent));
    if known.is_empty() {
        return;
    }
    let listed = identity::listed_as_gone(opener).await;
    for agent in known.intersection(&listed) {
        if *planes.drain_signal.borrow() {
            return;
        }
        // The list may be some time old by now, and a wrong removal can't be
        // undone, so ask about exactly this one right before it.
        if identity::is_gone(opener, agent).await {
            remove(planes, agent).await;
        }
    }
}

/// Every Fonso that a file of ours names. A file that can't be read names none
/// here, and nothing in it is changed.
async fn known_agents(planes: &Planes) -> BTreeSet<String> {
    let mut known = permissions::known_agents(planes).await;
    known.extend(planes.consent.agents_with_cards());
    known.extend(planes.signed_in.agents());
    known.extend(browser::known_agents(planes).await);
    known.remove("");
    known
}

async fn remove(planes: &Planes, agent: &str) {
    let mut counts = Counts::default();
    // Without its permissions the Fonso can do nothing while the rest goes. If
    // one can't be removed, the browser stays until the next attempt too.
    let launched = planes.deleted_fonsos.end(agent);
    let permissions = permissions::remove(planes, agent, &mut counts).await;
    browser::end_live_work(planes, agent, launched, &mut counts).await;
    let has_browser = if permissions {
        !browser::delete_profile(planes, agent, &mut counts).await
    } else {
        browser::known_agents(planes).await.contains(agent)
    };
    {
        let mut state = planes.deleted_fonsos.state();
        if has_browser {
            state.browsers_left.insert(agent.to_owned());
        } else {
            state.browsers_left.remove(agent);
        }
    }
    if permissions && !has_browser {
        match crate::journal::off_worker(|| planes.signed_in.remove_agent(agent)) {
            Ok(removed) => counts.add("signed_in_profiles", removed),
            Err(_) => { /* The row stays and is found again. */ }
        }
    }
    if counts != Counts::default() {
        {
            let mut state = planes.deleted_fonsos.state();
            let unjournaled = state.unjournaled.entry(agent.to_owned()).or_default();
            for (kind, count) in counts.0 {
                unjournaled.add(kind, count);
            }
        }
        write_missing_journal_rows(planes).await;
    }
}

#[cfg(test)]
pub(crate) async fn remove_for_test(planes: &Planes, agent: &str) {
    remove(planes, agent).await;
}

async fn write_missing_journal_rows(planes: &Planes) {
    let rows = planes.deleted_fonsos.state().unjournaled.clone();
    for (agent, counts) in rows {
        let entry = journal_entry(&agent, &counts);
        let written = planes
            .browser
            .with_ability_journal(|store| match store {
                Some(store) => crate::journal::off_worker(|| store.commit_policy_event(entry)),
                None => Ok(()),
            })
            .await;
        if written.is_ok() {
            planes.deleted_fonsos.state().unjournaled.remove(&agent);
        }
    }
}

/// Counts only: no app, site or person is named.
fn journal_entry(agent: &str, counts: &Counts) -> JournalEntry {
    JournalEntry {
        format_version: FORMAT_VERSION.into(),
        sequence: 0,
        phase: Phase::PolicyEvent,
        identity: JournalIdentity {
            principal: "reserved:cerebellum".into(),
            conversation_key: "fonso_removed".into(),
            agent_project_id: agent.into(),
            session_kind: SessionKind::Primary,
            profile_uuid: None,
            profile_name: None,
            origin: Default::default(),
            witness: Default::default(),
        },
        capability: None,
        intent_redacted: None,
        requested_severity: None,
        effective_severity: None,
        grant_decision: GrantDecision::not_reached(),
        governing_observation: GoverningObservation::observation_not_required(),
        action: None,
        locator: None,
        snapshot_ids: Vec::new(),
        outcome: None,
        payload: None,
        detail: Some(json!({
            "event": "fonso_removed",
            "agent_id": agent,
            "removed": counts.0,
        })),
    }
}
