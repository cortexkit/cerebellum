//! Tombstones: the agents that `release` moved off this computer.
//!
//! After `release` answers `{"enforced": true}`, Browser and Computer Use
//! refuses every tool call made for those agents here, because each such call
//! could record new private-content flags for an agent whose data now lives
//! on another computer or in an archive file. Those flags would be a fork.
//!
//! The released agents are kept in their own small file beside the move
//! checkpoint (`agent-data/released.json`), not inside the checkpoint, so the
//! checkpoint's format and its format floor stay unchanged. An older build
//! ignores this file. That only loses the refusal, and such a build answered
//! `{"enforced": false}` anyway.
//!
//! Ordering against tool calls: a call is admitted and counted under one
//! lock, and `release` publishes an admission block under the same lock. It
//! syncs that block before waiting for calls already counted to finish their
//! flag writes. Only after they finish does it save a receipt in the move
//! checkpoint. A restarted process can refuse calls without having a receipt.

use super::{
    checkpoint, unavailable, ErrorBody, Op, Outcome, Participant, Request, Step, WriteContext,
};
use crate::{
    agent_data::write_context::AgentDataWrite,
    private_content::{self, ReplaceError},
};
use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_permissions::{agent_grants::GrantHolder, permission_scope::authorizing_holder};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

/// The file beside the move checkpoint (`cuts.json`) that lists released agents.
pub const FILE_NAME: &str = "released.json";
const VERSION: u64 = 1;
/// One entry per released agent is tiny; anything this large is not ours.
const SIZE_LIMIT: u64 = 4 * 1024 * 1024;
const READ_RETRY_DELAY: Duration = Duration::from_secs(3);

/// The refusal code a released agent's tool calls get.
pub(crate) const REFUSAL_CODE: &str = "agent_moved";

/// Where `release` said the agent's data went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    /// Another computer now holds the agent.
    Computer,
    /// The agent was saved to an archive file that no computer holds.
    Archive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tombstone {
    /// The cut whose `release` left this tombstone.
    cut: String,
    to: Destination,
    /// Only a fresh import can bind to this release. An activation-time
    /// marker cannot establish which release was current at import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bound_import: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    v: u64,
    agents: BTreeMap<String, Tombstone>,
}

type Tombstones = BTreeMap<String, Tombstone>;

enum Known {
    /// Nothing read yet. A participant without a file reads as empty.
    Unread,
    Read(Tombstones),
    /// The file exists but could not be read or decoded. Every agent's calls
    /// are refused until a read succeeds, since any of them may be released.
    Unreadable {
        retry_at: Instant,
    },
}

struct Inner {
    known: Known,
    /// The effective map differs from the last synced file.
    dirty: bool,
    /// Blocks whose initial write has not been confirmed. They refuse calls
    /// in this process, but unrelated writes must not include them.
    provisional: BTreeMap<String, Destination>,
    /// An outgoing replacement may have installed a newer map than `known`.
    /// Do not write another map until the surviving file is confirmed.
    uncertain_release: Option<UncertainRelease>,
    /// Admitted tool calls still running, per agent.
    running: BTreeMap<String, usize>,
}

struct UncertainRelease {
    agents: Vec<String>,
    cut: String,
    to: Destination,
}

/// Why a tool call is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Moved(Destination),
    /// The tombstone file could not be read, so no agent's calls can be
    /// shown to be safe.
    Unknown,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        REFUSAL_CODE
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Moved(Destination::Computer) => {
                "This Fonso now lives on another computer, so Browser and Computer Use here \
                 doesn't run its calls."
            }
            Self::Moved(Destination::Archive) => {
                "This Fonso was moved into an archive, so Browser and Computer Use here doesn't \
                 run its calls."
            }
            Self::Unknown => {
                "Browser and Computer Use can't read which Fonsos have moved off this computer, \
                 so it doesn't run Fonso calls here until that record is readable again."
            }
        }
    }
}

pub(crate) struct Released {
    inner: Mutex<Inner>,
    /// Bumped each time an admitted call finishes, so `release` can wait
    /// for the calls that started before its tombstone.
    finished: tokio::sync::watch::Sender<()>,
    #[cfg(any(test, agent_data_fixtures))]
    pub(super) before_drain_wait: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl Default for Released {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                known: Known::Unread,
                dirty: false,
                provisional: BTreeMap::new(),
                uncertain_release: None,
                running: BTreeMap::new(),
            }),
            finished: tokio::sync::watch::Sender::new(()),
            #[cfg(any(test, agent_data_fixtures))]
            before_drain_wait: Mutex::default(),
        }
    }
}

/// Keeps an admitted tool call counted until it ends, flag writes included.
pub struct Hold {
    released: Arc<Released>,
    agents: Vec<String>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if self.agents.is_empty() {
            return;
        }
        {
            let mut inner = self.released.inner.lock().unwrap();
            for agent in &self.agents {
                if let Some(count) = inner.running.get_mut(agent) {
                    *count -= 1;
                    if *count == 0 {
                        inner.running.remove(agent);
                    }
                }
            }
        }
        self.released.finished.send_replace(());
    }
}

/// Agents verified for this route and any head it borrows, including a worker's
/// live parent resolved by the daemon for this call.
pub(crate) fn call_agents(facts: &AcceptedBindFacts) -> Vec<String> {
    let mut agents: Vec<String> = std::iter::once(facts)
        .chain(facts.codemode_head.as_deref())
        .flat_map(|facts| {
            [
                facts
                    .scope
                    .as_ref()
                    .and_then(|stamp| stamp.attributes.agent_id.as_deref()),
                facts
                    .agent_project_id_attested
                    .then_some(facts.identity.agent_project_id.as_str()),
            ]
            .into_iter()
            .flatten()
        })
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    if let Some(GrantHolder::Worker { agent_id, .. }) = authorizing_holder(facts) {
        agents.push(agent_id);
    }
    agents.sort();
    agents.dedup();
    agents
}

/// The tombstone file for a checkpoint at `checkpoint`.
pub(super) fn path_beside(checkpoint: &Path) -> PathBuf {
    checkpoint.with_file_name(FILE_NAME)
}

fn read_file(path: &Path) -> io::Result<Tombstones> {
    Ok(read_image(path)?.map_or_else(BTreeMap::new, |(agents, _)| agents))
}

fn read_image(path: &Path) -> io::Result<Option<(Tombstones, Vec<u8>)>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(SIZE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > SIZE_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "tombstone file too large",
        ));
    }
    let stored: Stored = serde_json::from_slice(&bytes)?;
    if stored.v != VERSION || stored.agents.keys().any(String::is_empty) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported tombstone file",
        ));
    }
    Ok(Some((stored.agents, bytes)))
}

fn write_file(path: &Path, agents: &Tombstones) -> Result<(), ReplaceError> {
    let bytes = serde_json::to_vec(&Stored {
        v: VERSION,
        agents: agents.clone(),
    })
    .map_err(|error| ReplaceError::BeforeRename(io::Error::other(error)))?;
    if bytes.len() as u64 > SIZE_LIMIT {
        return Err(ReplaceError::BeforeRename(io::Error::new(
            io::ErrorKind::InvalidData,
            "tombstone file too large",
        )));
    }
    #[cfg(any(test, agent_data_fixtures))]
    checkpoint::replacement::faults::run(
        path,
        checkpoint::replacement::faults::Point::BeforeReplace,
    )
    .map_err(ReplaceError::BeforeRename)?;
    private_content::replace_atomically(path, &bytes, |directory| {
        #[cfg(any(test, agent_data_fixtures))]
        checkpoint::replacement::faults::run(
            path,
            checkpoint::replacement::faults::Point::AfterRename,
        )?;
        private_content::sync_directory(directory)
    })
}

#[cfg(not(windows))]
fn confirm_survivor(path: &Path) -> io::Result<Tombstones> {
    private_content::sync_directory(path.parent().expect("directory of released-agent record"))?;
    read_file(path)
}

#[cfg(windows)]
fn confirm_survivor(path: &Path) -> io::Result<Tombstones> {
    let Some((agents, bytes)) = read_image(path)? else {
        return Ok(BTreeMap::new());
    };
    // A write-through move can fail without saying which image survived.
    // Confirm the validated survivor by replacing it with its own bytes.
    private_content::replace_atomically(path, &bytes, private_content::sync_directory)
        .map_err(replace_io_error)?;
    Ok(agents)
}

fn known_from(read: io::Result<Tombstones>) -> Known {
    match read {
        Ok(agents) => Known::Read(agents),
        Err(_) => unreadable(),
    }
}

fn unreadable() -> Known {
    Known::Unreadable {
        retry_at: Instant::now() + READ_RETRY_DELAY,
    }
}

impl Released {
    /// Read the file once at startup, before any tool call is served.
    pub(super) fn read_at_start(&self, path: Option<&Path>) {
        let known = match path {
            Some(path) => known_from(read_file(path)),
            None => Known::Read(BTreeMap::new()),
        };
        self.inner.lock().unwrap().known = known;
    }

    /// Admit a tool call for `agents`, or refuse it if any of them is released.
    /// Retry a failed startup read on demand. A healthy map needs no disk read.
    pub(crate) fn admit(
        self: &Arc<Self>,
        path: Option<&Path>,
        agents: Vec<String>,
    ) -> Result<Hold, Refusal> {
        if agents.is_empty() {
            return Ok(self.count(&mut self.inner.lock().unwrap(), agents));
        }
        let mut inner = self.inner.lock().unwrap();
        if matches!(inner.known, Known::Unread) {
            inner.known = match path {
                Some(path) => known_from(read_file(path)),
                None => Known::Read(BTreeMap::new()),
            };
        }
        if let Some(path) = path.filter(
            |_| matches!(inner.known, Known::Unreadable { retry_at } if Instant::now() >= retry_at),
        ) {
            inner.known = known_from(read_file(path));
        }
        match &inner.known {
            Known::Unread => unreachable!("read above"),
            Known::Unreadable { .. } => return Err(Refusal::Unknown),
            Known::Read(tombstones) => {
                if let Some(to) = agents.iter().find_map(|agent| {
                    inner
                        .provisional
                        .get(agent)
                        .copied()
                        .or_else(|| tombstones.get(agent).map(|tombstone| tombstone.to))
                }) {
                    return Err(Refusal::Moved(to));
                }
            }
        }
        Ok(self.count(&mut inner, agents))
    }

    pub(super) fn health_message(&self) -> Option<&'static str> {
        matches!(self.inner.lock().unwrap().known, Known::Unreadable { .. })
            .then_some(Refusal::Unknown.message())
    }

    /// Another hold for work started by a call that is still counted.
    pub(super) fn extend(self: &Arc<Self>, agents: Vec<String>) -> Hold {
        self.count(&mut self.inner.lock().unwrap(), agents)
    }

    fn count(self: &Arc<Self>, inner: &mut Inner, agents: Vec<String>) -> Hold {
        for agent in &agents {
            *inner.running.entry(agent.clone()).or_default() += 1;
        }
        Hold {
            released: Arc::clone(self),
            agents,
        }
    }

    /// Retry an unreadable or uncertain record without touching disk on the
    /// usual path. The caller holds the checkpoint lock through publication.
    pub(super) async fn refresh(&self, path: Option<&Path>) -> Result<(), ErrorBody> {
        let uncertain = {
            let inner = self.inner.lock().unwrap();
            let uncertain = inner.uncertain_release.is_some();
            if !uncertain && matches!(inner.known, Known::Read(_)) {
                return Ok(());
            }
            uncertain
        };
        if uncertain {
            // Windows must rewrite the survivor. Only a worker owning the
            // checkpoint guard and authorized to write may do that.
            #[cfg(windows)]
            return Err(unavailable("released-agent record is not confirmed"));
            #[cfg(not(windows))]
            {
                let path = path.expect("an uncertain release has a file").to_owned();
                let read = tokio::task::spawn_blocking(move || confirm_survivor(&path))
                    .await
                    .map_err(unavailable)?;
                return self.publish_survivor(read);
            }
        }
        let read = match path {
            None => Ok(BTreeMap::new()),
            Some(path) => {
                let path = path.to_owned();
                tokio::task::spawn_blocking(move || read_file(&path))
                    .await
                    .map_err(unavailable)?
            }
        };
        let mut inner = self.inner.lock().unwrap();
        match read {
            Ok(tombstones) => {
                inner.known = Known::Read(tombstones);
                Ok(())
            }
            Err(error) => {
                inner.known = unreadable();
                Err(unavailable(format!(
                    "released-agent record unreadable: {error}"
                )))
            }
        }
    }

    #[cfg(windows)]
    fn needs_reconciliation(&self) -> bool {
        self.inner.lock().unwrap().uncertain_release.is_some()
    }

    fn publish_survivor(&self, read: io::Result<Tombstones>) -> Result<(), ErrorBody> {
        let tombstones = read.map_err(|error| {
            unavailable(format!("released-agent record not confirmed: {error}"))
        })?;
        let mut inner = self.inner.lock().unwrap();
        let pending = inner
            .uncertain_release
            .take()
            .expect("only an uncertain release needs confirmation");
        // The surviving file may predate compaction of a completed return.
        // Keep the checkpoint's projection and confirm only the blocks that
        // this outgoing write tried to install.
        let Inner {
            known: Known::Read(effective),
            provisional,
            dirty,
            ..
        } = &mut *inner
        else {
            unreachable!("an outgoing release starts from a known map");
        };
        for agent in pending.agents {
            if let Some(entry) = tombstones.get(&agent).filter(|entry| {
                entry.cut == pending.cut && entry.to == pending.to && entry.bound_import.is_none()
            }) {
                provisional.remove(&agent);
                effective.insert(agent, entry.clone());
            }
        }
        *dirty = *effective != tombstones;
        Ok(())
    }

    async fn current(&self, path: Option<&Path>) -> Result<Tombstones, ErrorBody> {
        self.refresh(path).await?;
        let inner = self.inner.lock().unwrap();
        let Known::Read(tombstones) = &inner.known else {
            unreachable!("refreshed above under the checkpoint lock");
        };
        Ok(tombstones.clone())
    }

    /// Publish the admission block before touching disk. Promote it into the
    /// map shared by other durable updates only after the write succeeds.
    fn block_and_persist_release(
        &self,
        path: Option<&Path>,
        mut tombstones: Tombstones,
        agents: Vec<String>,
        cut: &str,
        to: Destination,
        writes: &WriteContext,
    ) -> Outcome<()> {
        for agent in &agents {
            tombstones.insert(
                agent.clone(),
                Tombstone {
                    cut: cut.to_owned(),
                    to,
                    bound_import: None,
                },
            );
        }
        writes.authorize(AgentDataWrite::Intermediate)?;
        {
            let mut inner = self.inner.lock().unwrap();
            inner
                .provisional
                .extend(agents.iter().cloned().map(|agent| (agent, to)));
        }
        match replace_map(path, &tombstones) {
            Ok(()) => {}
            Err(ReplaceError::BeforeRename(error)) => return Err(write_failure(error).into()),
            Err(ReplaceError::AfterRename(error)) => {
                self.inner.lock().unwrap().uncertain_release = Some(UncertainRelease {
                    agents,
                    cut: cut.to_owned(),
                    to,
                });
                let path = path.expect("an uncertain release has a file");
                #[cfg(windows)]
                writes.authorize(AgentDataWrite::Intermediate)?;
                let _ = self.publish_survivor(confirm_survivor(path));
                // A confirmed block is still not a release receipt. Retry the
                // operation to drain any earlier calls and save its reply.
                return Err(write_failure(error).into());
            }
        }
        let mut inner = self.inner.lock().unwrap();
        inner.known = Known::Read(tombstones);
        inner.dirty = false;
        for agent in agents {
            inner.provisional.remove(&agent);
        }
        Ok(())
    }

    /// Resolve once no call admitted for `agents` is still running.
    pub(super) async fn drained(&self, agents: &[String]) {
        let mut finished = self.finished.subscribe();
        loop {
            {
                let inner = self.inner.lock().unwrap();
                if agents
                    .iter()
                    .all(|agent| !inner.running.contains_key(agent))
                {
                    return;
                }
            }
            #[cfg(any(test, agent_data_fixtures))]
            if let Some(entered) = self.before_drain_wait.lock().unwrap().take() {
                let _ = entered.send(());
            }
            // The sender lives in `self`, so this only fails if it is gone.
            if finished.changed().await.is_err() {
                return;
            }
        }
    }

    fn needs_persist(&self) -> bool {
        self.inner.lock().unwrap().dirty
    }

    /// Sync the effective map. The blocking caller owns the checkpoint lock
    /// through both the file replacement and publication.
    fn persist(&self, path: Option<&Path>) -> Result<(), ErrorBody> {
        let tombstones = {
            let inner = self.inner.lock().unwrap();
            if inner.uncertain_release.is_some() {
                return Err(unavailable("released-agent record is not confirmed"));
            }
            if !inner.dirty {
                return Ok(());
            }
            let Known::Read(tombstones) = &inner.known else {
                unreachable!("only a known map can be dirty");
            };
            tombstones.clone()
        };
        persist_map(path, &tombstones)?;
        self.inner.lock().unwrap().dirty = false;
        Ok(())
    }

    /// Bind to the releases present at import, not ones that arrive later.
    /// A live-only release block must not enter the durable map here.
    async fn import_candidate(
        &self,
        path: Option<&Path>,
        agents: &[String],
        cut: &str,
    ) -> Result<Option<Tombstones>, ErrorBody> {
        let mut tombstones = self.current(path).await?;
        let inner = self.inner.lock().unwrap();
        let mut armed = false;
        for agent in agents {
            if inner.provisional.contains_key(agent) {
                continue;
            }
            if let Some(tombstone) = tombstones.get_mut(agent) {
                tombstone.bound_import = Some(cut.to_owned());
                armed = true;
            }
        }
        Ok(armed.then_some(tombstones))
    }

    /// A synced admission block on its own does not show the old calls
    /// drained. Even a parked import bound to that block needs a receipt.
    async fn require_return_binding(
        &self,
        path: Option<&Path>,
        agents: &[String],
        id: &str,
        cut: &checkpoint::Cut,
        document: &checkpoint::Document,
    ) -> Result<(), ErrorBody> {
        let blocked = {
            let inner = self.inner.lock().unwrap();
            agents
                .iter()
                .any(|agent| inner.provisional.contains_key(agent))
        };
        if blocked {
            return Err(unavailable("a release admission block is not durable"));
        }
        let tombstones = self.current(path).await?;
        let mut proofs = BTreeMap::new();
        for agent in agents {
            let Some(tombstone) = tombstones.get(agent) else {
                continue;
            };
            if tombstone.bound_import.as_deref() != Some(id)
                || !matches!(cut.stage, Some(checkpoint::Stage::Proof(_)))
            {
                return Err(unavailable(
                    "import did not bind to the current agent release",
                ));
            }
            let released = proofs.entry(tombstone.cut.as_str()).or_insert_with(|| {
                committed_agents(document, &tombstone.cut, Op::Release, Step::Released)
            });
            if !released.contains(agent) {
                return Err(unavailable("an agent release has not committed"));
            }
        }
        Ok(())
    }

    /// Record the incoming cut before its checkpoint write, without admitting
    /// any more calls. Only a failure after replacement can leave a new
    /// marker to reconcile. Earlier failures must preserve the prior binding.
    fn arm(
        &self,
        path: Option<&Path>,
        tombstones: Tombstones,
        writes: &WriteContext,
    ) -> Outcome<()> {
        writes.authorize(AgentDataWrite::Intermediate)?;
        let written = match replace_map(path, &tombstones) {
            Err(ReplaceError::BeforeRename(error)) => return Err(write_failure(error).into()),
            Err(ReplaceError::AfterRename(error)) => Err(write_failure(error)),
            Ok(()) => Ok(()),
        };
        let mut inner = self.inner.lock().unwrap();
        inner.known = Known::Read(tombstones);
        inner.dirty = written.is_err();
        written.map_err(Into::into)
    }

    /// Resolve markers only against a validated, synced checkpoint. Parked
    /// imports keep their binding but cannot lift the refusal. No cleanup I/O
    /// is needed to admit calls after activation proof; a later tombstone
    /// write can compact the map.
    pub(super) fn project(&self, document: &checkpoint::Document) {
        let pending: Vec<_> = {
            let inner = self.inner.lock().unwrap();
            let Known::Read(tombstones) = &inner.known else {
                return;
            };
            tombstones
                .iter()
                .filter_map(|(agent, entry)| {
                    Some((
                        agent.clone(),
                        entry.cut.clone(),
                        entry.bound_import.clone()?,
                    ))
                })
                .collect()
        };
        if pending.is_empty() {
            return;
        }
        let mut activations = BTreeMap::new();
        let mut releases = BTreeMap::new();
        let resolved = pending
            .iter()
            .filter_map(|(agent, release, id)| {
                let parked = document.cuts.get(id).is_some_and(|cut| {
                    cut.step == Step::Imported
                        && matches!(cut.stage, Some(checkpoint::Stage::Proof(_)))
                        && cut.payloads.contains_key(agent)
                });
                if parked {
                    return None;
                }
                let activated = activations.entry(id.as_str()).or_insert_with(|| {
                    committed_agents(document, id, Op::Activate, Step::Activated)
                });
                let active = activated.contains(agent)
                    && releases
                        .entry(release.as_str())
                        .or_insert_with(|| {
                            committed_agents(document, release, Op::Release, Step::Released)
                        })
                        .contains(agent);
                Some((agent, active))
            })
            .collect::<Vec<_>>();
        if resolved.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        let Known::Read(tombstones) = &mut inner.known else {
            unreachable!("checkpoint lock excludes other tombstone writers");
        };
        for (agent, active) in resolved {
            if active {
                tombstones.remove(agent);
            } else if let Some(tombstone) = tombstones.get_mut(agent) {
                tombstone.bound_import = None;
            }
        }
        inner.dirty = true;
    }
}

impl Participant {
    pub(super) async fn arm_import(
        &self,
        guard: checkpoint::Guard,
        writes: &WriteContext,
        agents: &[String],
        cut: &str,
    ) -> Outcome<checkpoint::Guard> {
        let Some(tombstones) = self
            .released
            .import_candidate(self.released_path().as_deref(), agents, cut)
            .await?
        else {
            return Ok(guard);
        };
        let worker_writes = writes.clone();
        let worker = self.update_released(guard, move |released, path| {
            released.arm(path, tombstones, &worker_writes)
        });
        writes
            .until_stopped(async { worker.await.map_err(|error| writes.worker_failed(error))? })
            .await
    }

    pub(super) async fn require_return_binding(
        &self,
        agents: &[String],
        id: &str,
        cut: &checkpoint::Cut,
        document: &checkpoint::Document,
    ) -> Result<(), ErrorBody> {
        self.released
            .require_return_binding(self.released_path().as_deref(), agents, id, cut, document)
            .await
    }

    pub(super) async fn persist_release(
        &self,
        guard: checkpoint::Guard,
        writes: &WriteContext,
        agents: &[String],
        cut: &str,
        to: Destination,
    ) -> Outcome<checkpoint::Guard> {
        let tombstones = self
            .released
            .current(self.released_path().as_deref())
            .await?;
        let worker_writes = writes.clone();
        let agents = agents.to_vec();
        let cut = cut.to_owned();
        let worker = self.update_released(guard, move |released, path| {
            released.block_and_persist_release(path, tombstones, agents, &cut, to, &worker_writes)
        });
        writes
            .until_stopped(async { worker.await.map_err(|error| writes.worker_failed(error))? })
            .await
    }

    #[cfg(windows)]
    pub(super) async fn recover_released(
        &self,
        guard: checkpoint::Guard,
        writes: &WriteContext,
    ) -> Outcome<checkpoint::Guard> {
        if !self.released.needs_reconciliation() {
            return Ok(guard);
        }
        let worker_writes = writes.clone();
        let worker = self.update_released(guard, move |released, path| {
            worker_writes.authorize(AgentDataWrite::Intermediate)?;
            let path = path.expect("an uncertain release has a file");
            // A failed confirmation keeps the live block and stops further
            // tombstone writes, but cannot change a saved checkpoint reply.
            let _ = released.publish_survivor(confirm_survivor(path));
            Ok(())
        });
        worker.await.map_err(|error| writes.worker_failed(error))?
    }

    /// Once the checkpoint proves the outcome, cleanup is only compaction.
    /// A failed or detached compaction cannot change the confirmed reply.
    pub(super) async fn compact_released(
        &self,
        guard: checkpoint::Guard,
        writes: &WriteContext,
        protected_reply: bool,
    ) -> Outcome<()> {
        if !self.released.needs_persist() {
            return Ok(());
        }
        // A saved reply may not yet be protected from a deadline. Do
        // not let cleanup turn a committed success into a timeout error.
        if !protected_reply {
            writes.authorize(AgentDataWrite::OutcomeBearing)?;
        }
        let worker = self.update_released(guard, |released, path| Ok(released.persist(path)?));
        writes
            .until_stopped(async {
                let _ = worker.await;
                Ok(())
            })
            .await
    }

    fn update_released(
        &self,
        guard: checkpoint::Guard,
        update: impl FnOnce(&Released, Option<&Path>) -> Outcome<()> + Send + 'static,
    ) -> tokio::task::JoinHandle<Outcome<checkpoint::Guard>> {
        let path = self.released_path();
        let released = Arc::clone(&self.released);
        let io = path.as_ref().map(|_| self.begin_destructive_io());
        tokio::task::spawn_blocking(move || {
            let _io = io;
            update(&released, path.as_deref())?;
            Ok(guard)
        })
    }
}

fn persist_map(path: Option<&Path>, tombstones: &Tombstones) -> Result<(), ErrorBody> {
    replace_map(path, tombstones).map_err(|error| write_failure(replace_io_error(error)))
}

fn replace_map(path: Option<&Path>, tombstones: &Tombstones) -> Result<(), ReplaceError> {
    if let Some(path) = path {
        write_file(path, tombstones)?;
    }
    Ok(())
}

fn replace_io_error(error: ReplaceError) -> io::Error {
    match error {
        ReplaceError::BeforeRename(error) | ReplaceError::AfterRename(error) => error,
    }
}

fn write_failure(error: io::Error) -> ErrorBody {
    unavailable(format!("released-agent record not written: {error}"))
}

fn committed_agents(
    document: &checkpoint::Document,
    id: &str,
    op: Op,
    step: Step,
) -> BTreeSet<String> {
    let Some(cut) = document.cuts.get(id).filter(|cut| cut.step == step) else {
        return BTreeSet::new();
    };
    let Some(saved) = cut.replies.get(op.method()) else {
        return BTreeSet::new();
    };
    let Ok(request) = Request::decode(op.method(), &saved.request) else {
        return BTreeSet::new();
    };
    let Some(refs) = request.refs() else {
        return BTreeSet::new();
    };
    let confirmed = match op {
        Op::Activate => {
            // Activation drops the staged payloads and their proof. The
            // saved import still has to name the same cut, refs and streams.
            saved
                .reply
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
                && cut.replies.get(Op::Import.method()).is_some_and(|import| {
                    import.request == saved.request
                        && import
                            .reply
                            .get("items")
                            .is_some_and(serde_json::Value::is_array)
                })
        }
        Op::Release => {
            saved
                .reply
                .get("enforced")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        }
        _ => false,
    };
    if !confirmed
        || request.cut_id().map(|cut| cut.as_str()) != Some(id)
        || request.with_sorted_refs().params() != saved.request
        || super::check_ref_kinds(op, refs).is_err()
    {
        return BTreeSet::new();
    }
    refs.as_slice().iter().map(|r| r.r#ref.clone()).collect()
}
