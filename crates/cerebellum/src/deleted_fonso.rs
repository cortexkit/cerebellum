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
//! or Agents and Projects didn't answer everything it was asked, a timer starts
//! it again too; see [`RETRIES`].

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
use tokio::time::Instant;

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

/// How long to wait before each new attempt while something is left to do. The
/// last one repeats. An attempt that leaves nothing starts over.
const RETRIES: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];

/// How long the answer that a Fonso is gone may be used for its removal. Later
/// it is asked for again.
const ANSWER_LASTS: Duration = Duration::from_secs(10);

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
    /// Whether a question about one Fonso got no answer in the last pass, or
    /// the list was incomplete while something is saved here. Such a Fonso can
    /// have been deleted, and perhaps no other change of the registry says so
    /// again.
    unanswered: bool,
    /// Fonsos whose last question got no answer. In the next pass they are
    /// asked after the others, and one that answers in any way leaves the set.
    /// Kept only in memory: after a restart every Fonso is asked afresh.
    silent: BTreeSet<String>,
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
    /// here on nothing is saved for it, and nothing saved for it counts. If the
    /// file can't be written, the removal goes on all the same, and the next
    /// pass writes the file.
    fn remember(&self, agent: &str) {
        self.agents.insert(agent);
        self.save_ended();
    }

    /// Save the ids that couldn't be saved before. What Agents and Projects said
    /// about them still holds, so nobody is asked again.
    fn save_ended(&self) {
        let mut file = self.file();
        if !file.has_all(&self.agents) {
            let _ = file.save(|agents| agents.extend(self.agents.all()));
        }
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
        self.has_browser_left()
            || {
                let state = self.state();
                state.unanswered || !state.unfinished.is_empty() || !state.unjournaled.is_empty()
            }
            || !self.file().has_all(&self.agents)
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
    let ended = &planes.deleted_fonsos;
    crate::journal::off_worker(|| ended.save_ended());
    let Known {
        agents: mut known,
        browsers_read,
    } = known_agents(planes).await;
    // A browser may be saved here when that can't be read.
    let something_saved = !known.is_empty() || !browsers_read;
    {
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
    // First those of which something is saved here, and among them also one that
    // is known to be gone and that the list doesn't name any more.
    let saved = known.iter().filter(|agent| {
        listed.gone.contains(*agent) || (ended.has_ended(agent) && !listed.live.contains(*agent))
    });
    // A Fonso without anything saved here can still have a session that runs.
    // Each is asked about until there is an answer.
    let not_saved = listed.gone.difference(&known);
    let not_saved = not_saved.filter(|agent| !ended.file().is_settled(agent));
    // Agents and Projects lists a deleted Fonso as live again only when its own
    // registry was restored from an older backup.
    let live = listed.live.iter();
    let live = live.filter(|agent| ended.has_ended(agent) || ended.file().is_settled(agent));
    let list_complete = listed.complete;
    let mut to_ask: Vec<&String> = saved.chain(not_saved).chain(live).collect();
    {
        // Those that gave no answer last time go last: two Fonsos that stay
        // silent must not keep every other Fonso from being asked pass after
        // pass. A stable sort keeps the order inside each group.
        let state = ended.state();
        to_ask.sort_by_key(|agent| state.silent.contains(agent.as_str()));
    }

    let mut questions = Questions::default();
    let mut gone = Vec::new();
    // Nothing is removed yet. A removal can take a while, and the permissions of
    // the other deleted Fonsos must not count for that long.
    for agent in to_ask {
        if *planes.drain_signal.borrow() {
            return;
        }
        if questions.stopped() {
            break;
        }
        let fate = ask(planes, opener, agent).await;
        questions.note(fate);
        // One that the list has as live isn't plainly gone.
        if fate == Fate::Gone && !listed.live.contains(agent) {
            ended.state().unfinished.insert(agent.clone());
            gone.push((agent, Instant::now()));
        }
    }
    #[cfg(test)]
    {
        let hook = ended.state().before_removal.take();
        if let Some(hook) = hook {
            hook();
        }
    }
    for (agent, answered_at) in gone {
        if *planes.drain_signal.borrow() {
            return;
        }
        // A wrong removal can't be undone, so the answer about exactly this Fonso
        // must be a new one. Once the pass has stopped asking, an answer that got
        // old waits for the next pass instead of holding up fresh ones.
        if answered_at.elapsed() > ANSWER_LASTS {
            if questions.stopped() {
                continue;
            }
            let fate = ask(planes, opener, agent).await;
            questions.note(fate);
            if fate != Fate::Gone {
                continue;
            }
        }
        remove(planes, agent).await;
    }
    // A question about one Fonso that went unanswered always calls for another
    // pass: that Fonso can have been deleted, and perhaps no other change of the
    // registry says so again. An incomplete list only calls for one while
    // something is saved here, so a computer that uses nothing of this doesn't
    // ask once an hour for ever.
    ended.state().unanswered = questions.unanswered || (!list_complete && something_saved);
    // Last, because a large folder takes long and no permission depends on it.
    browser::finish_deletions(planes).await;
}

/// Counts the questions about one Fonso that went unanswered in one pass. Two
/// in a row stop all further questions in that pass; a new pass starts over.
#[derive(Default)]
struct Questions {
    unanswered: bool,
    silent_in_a_row: usize,
}

impl Questions {
    fn note(&mut self, fate: Fate) {
        if fate == Fate::NoAnswer {
            self.unanswered = true;
            self.silent_in_a_row += 1;
        } else {
            self.silent_in_a_row = 0;
        }
    }

    fn stopped(&self) -> bool {
        self.silent_in_a_row >= 2
    }
}

/// Ask about exactly this Fonso, and keep in mind what the answer says. It is
/// saved before the first row goes. If the computer stops in between, the next
/// start still saves nothing new for the Fonso and lets it use nothing that is
/// left.
async fn ask(planes: &Planes, opener: &dyn CatalogOpener, agent: &str) -> Fate {
    let fate = identity::fate(opener, agent).await;
    let ended = &planes.deleted_fonsos;
    {
        let mut state = ended.state();
        if fate == Fate::NoAnswer {
            state.silent.insert(agent.to_owned());
        } else {
            state.silent.remove(agent);
        }
    }
    match fate {
        Fate::Gone => crate::journal::off_worker(|| ended.remember(agent)),
        Fate::Live if ended.has_ended(agent) || ended.file().is_settled(agent) => {
            crate::journal::off_worker(|| ended.forget(agent));
        }
        Fate::Live | Fate::NoAnswer | Fate::Unclear => {}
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
