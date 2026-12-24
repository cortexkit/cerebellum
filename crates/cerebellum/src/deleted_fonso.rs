//! When a Fonso is deleted or merged into another, its permissions, its open
//! approval cards and its own browser with every sign-in go too.
//!
//! Agents and Projects never gives such an id to a Fonso again. An archived or
//! moved Fonso can come back, so it loses nothing here, and neither does one
//! that Agents and Projects doesn't know or answers about in a new way.
//!
//! From the moment it is known that a Fonso is gone, none of its saved
//! permissions counts any more, whether or not they could be removed. Every
//! store asks [`EndedAgents`] for that when it looks up a row.
//!
//! The work runs at the start, when Agents and Projects says that its registry
//! changed, and when the bus was away. Only while something is left to remove,
//! a timer starts it again too; see [`RETRIES`].

mod browser;
mod ended;
mod identity;
mod permissions;

#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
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
use identity::Fate;

pub(crate) use ended::{EndedAgents, FILE as ENDED_FILE, FORMAT as ENDED_FORMAT};
pub(crate) use identity::RESOLVE;

/// How long to wait before each new attempt while something is left to remove.
/// The last one repeats. An attempt that leaves nothing starts over.
const RETRIES: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];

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

/// What this computer knows about Fonsos that no longer exist.
#[derive(Default)]
pub(crate) struct Ended {
    agents: EndedAgents,
    file: Mutex<ended::EndedFile>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The conversations in which each Fonso started a browser. A browser can
    /// outlive the route that started it.
    launches: BTreeMap<String, BTreeSet<String>>,
    /// Removals whose journal row couldn't be written yet.
    unjournaled: BTreeMap<String, Counts>,
    /// Gone Fonsos of which something is still to be removed. One whose file
    /// can't be read is found only here.
    unfinished: BTreeSet<String>,
    /// Gone Fonsos whose browser the last attempt left as it was.
    browsers_left: BTreeSet<String>,
    /// Whether a folder of a removed browser is still partly on the disk.
    folders_left: bool,
    /// Whether a pass in this start of the module could read which Fonsos have
    /// a browser. `None` before the first pass. Until one could, an earlier
    /// start may have left a browser of which nothing is known here.
    browsers_read: Option<bool>,
    #[cfg(test)]
    before_removal: Option<Box<dyn FnOnce() + Send>>,
}

/// What `ck health` says while [`Ended::has_browser_left`].
pub(crate) const BROWSER_LEFT_MESSAGE: &str = "The browser of a deleted Fonso couldn't be removed yet, so its sign-ins may still be on this computer. Restart the computer to try again.";

impl Ended {
    /// What an earlier start of the module saved in the person's data.
    pub(crate) fn production() -> Self {
        cerebellum_core::journal::journal_data_path(ENDED_FILE)
            .map(Self::open)
            .unwrap_or_default()
    }

    pub(crate) fn open(path: std::path::PathBuf) -> Self {
        let agents = EndedAgents::default();
        Self {
            file: Mutex::new(ended::EndedFile::open(path, &agents)),
            agents,
            state: Mutex::default(),
        }
    }

    /// The set for the stores that save something for a Fonso. They let nothing
    /// that is still saved for one of these allow anything.
    pub(crate) fn agents(&self) -> EndedAgents {
        self.agents.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(&self) -> MutexGuard<'_, ended::EndedFile> {
        self.file.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether this Fonso was deleted or merged into another.
    pub(crate) fn has_ended(&self, agent: &str) -> bool {
        self.agents.contains(agent)
    }

    /// Agents and Projects said about exactly this Fonso that it's gone. From
    /// here on nothing is saved for it, and nothing saved for it counts. If the file can't be written, the
    /// removal goes on all the same, and the next pass writes the file.
    fn remember(&self, agent: &str) {
        self.agents.insert(agent);
        let _ = self.file().save(|agents| {
            agents.insert(agent.to_owned());
        });
    }

    /// Agents and Projects said about exactly this Fonso that it lives.
    fn forget(&self, agent: &str) {
        self.agents.remove(agent);
        {
            let mut state = self.state();
            state.browsers_left.remove(agent);
            state.unfinished.remove(agent);
        }
        let _ = self.file().save(|agents| {
            agents.remove(agent);
        });
    }

    /// Whether sign-ins of a deleted Fonso may still be on this computer.
    pub(crate) fn has_browser_left(&self) -> bool {
        let state = self.state();
        state.folders_left
            || !state.browsers_left.is_empty()
            || (state.browsers_read == Some(false) && !self.agents.is_empty())
    }

    /// Whether another attempt has something to do.
    fn has_something_left(&self) -> bool {
        self.has_browser_left() || {
            let state = self.state();
            !state.unfinished.is_empty() || !state.unjournaled.is_empty()
        }
    }

    /// Whether this Fonso may start a browser. Its conversation must already
    /// hold the launch slot.
    pub(crate) fn admit_launch(
        &self,
        sessions: &BrowserSessions,
        identity: &cerebellum_core::identity::RouteIdentity,
    ) -> bool {
        let mut state = self.state();
        if self.has_ended(&identity.agent_project_id) {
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
        // Under this lock, so that a launch is either refused or found here.
        let state = self.state();
        self.agents.insert(agent);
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

/// Changes that arrive during one pass lead to one more pass after it. A pass
/// that leaves something is followed by another one after a while.
async fn run(
    planes: &Planes,
    opener: &dyn CatalogOpener,
    mut changes: tokio::sync::watch::Receiver<()>,
) {
    let mut retries = 0;
    loop {
        changes.borrow_and_update();
        sweep(planes, opener).await;
        let retry = if planes.deleted_fonsos.has_something_left() {
            Some(RETRIES[retries.min(RETRIES.len() - 1)])
        } else {
            retries = 0;
            None
        };
        tokio::select! {
            changed = changes.changed() => if changed.is_err() {
                return;
            },
            () = after(retry) => retries += 1,
        }
    }
}

/// Never, and without a timer, when there is no wait.
async fn after(wait: Option<Duration>) {
    match wait {
        Some(wait) => tokio::time::sleep(wait).await,
        None => std::future::pending().await,
    }
}

async fn sweep(planes: &Planes, opener: &dyn CatalogOpener) {
    write_missing_journal_rows(planes).await;
    browser::finish_deletions(planes).await;
    let Known {
        agents: mut known,
        browsers_read,
    } = known_agents(planes).await;
    {
        let ended = &planes.deleted_fonsos;
        let mut state = ended.state();
        if browsers_read {
            state.browsers_read = Some(true);
            state.browsers_left.retain(|agent| known.contains(agent));
        } else {
            // What was known about the browsers still holds.
            state.browsers_read.get_or_insert(false);
        }
        // Also those that an earlier start of the module couldn't finish.
        let unfinished = known.iter().filter(|agent| ended.has_ended(agent));
        state.unfinished.extend(unfinished.cloned());
        known.extend(state.unfinished.iter().cloned());
    }
    let listed = identity::list(opener).await;
    for agent in known.intersection(&listed.gone) {
        if *planes.drain_signal.borrow() {
            return;
        }
        end_if_gone(planes, opener, agent).await;
    }
    // A Fonso without anything saved here can still have a session that runs.
    // Each is asked about once. If the connection breaks, the next pass goes on
    // with those that are left.
    for agent in listed.gone.difference(&known) {
        if *planes.drain_signal.borrow() {
            return;
        }
        if planes.deleted_fonsos.file().is_settled(agent) {
            continue;
        }
        if end_if_gone(planes, opener, agent).await == Fate::NoAnswer {
            break;
        }
    }
    // Agents and Projects lists a deleted Fonso as live again only when its own
    // registry was restored from an older backup.
    for agent in &listed.live {
        let ended = &planes.deleted_fonsos;
        if !ended.has_ended(agent) && !ended.file().is_settled(agent) {
            continue;
        }
        if *planes.drain_signal.borrow() {
            return;
        }
        match identity::fate(opener, agent).await {
            Fate::Live => crate::journal::off_worker(|| ended.forget(agent)),
            Fate::NoAnswer => break,
            Fate::Gone | Fate::Unclear => {}
        }
    }
}

/// The list may be some time old by now, and a wrong removal can't be undone, so
/// ask about exactly this Fonso right before it.
async fn end_if_gone(planes: &Planes, opener: &dyn CatalogOpener, agent: &str) -> Fate {
    let fate = identity::fate(opener, agent).await;
    if fate == Fate::Gone {
        // Saved before the first row goes. If the computer stops in between,
        // the next start still saves nothing new for the Fonso and lets it use
        // nothing that is left.
        crate::journal::off_worker(|| planes.deleted_fonsos.remember(agent));
        #[cfg(test)]
        if let Some(hook) = planes.deleted_fonsos.state().before_removal.take() {
            hook();
        }
        remove(planes, agent).await;
    }
    fate
}

struct Known {
    agents: BTreeSet<String>,
    /// Whether the Fonsos that have a browser are all among them.
    browsers_read: bool,
}

/// Every Fonso that a file of ours names, or that may use an app until it closes,
/// which no file says. A file that can't be read names none here, and nothing in
/// it is changed.
async fn known_agents(planes: &Planes) -> Known {
    let mut known = permissions::known_agents(planes).await;
    known.extend(planes.consent.agents_with_cards());
    known.extend(planes.signed_in.agents());
    #[cfg(any(windows, test))]
    known.extend(
        planes
            .management
            .computer_grants()
            .agents_with_process_approvals(),
    );
    let browsers = browser::known_agents(planes).await;
    let browsers_read = browsers.is_some();
    known.extend(browsers.unwrap_or_default());
    known.remove("");
    Known {
        agents: known,
        browsers_read,
    }
}

async fn remove(planes: &Planes, agent: &str) {
    let mut counts = Counts::default();
    // Without its permissions the Fonso can do nothing while the rest goes. If
    // one can't be removed, the browser stays until the next attempt too.
    let launched = planes.deleted_fonsos.end(agent);
    let permissions = permissions::remove(planes, agent, &mut counts).await;
    let cards = browser::end_live_work(planes, agent, launched, &mut counts).await;
    let has_browser = if permissions {
        !browser::delete_profile(planes, agent, &mut counts).await
    } else {
        // One may be left when that can't be read.
        let browsers = browser::known_agents(planes).await;
        browsers.is_none_or(|agents| agents.contains(agent))
    };
    let mut finished = permissions && cards && !has_browser;
    if permissions && !has_browser {
        match crate::journal::off_worker(|| planes.signed_in.remove_agent(agent)) {
            Ok(removed) => counts.add("signed_in_profiles", removed),
            Err(_) => finished = false,
        }
    }
    {
        let mut state = planes.deleted_fonsos.state();
        let mut mark = |left: bool, set: fn(&mut State) -> &mut BTreeSet<String>| {
            if left {
                set(&mut state).insert(agent.to_owned());
            } else {
                set(&mut state).remove(agent);
            }
        };
        mark(has_browser, |state| &mut state.browsers_left);
        mark(!finished, |state| &mut state.unfinished);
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
