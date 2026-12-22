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
//! lock, and `release` publishes the tombstone under the same lock. A call
//! counted before the tombstone keeps running, and `release` waits for it to
//! finish (including its private-content flag writes) before it answers. A
//! call that arrives after the tombstone is refused. So no flag for a
//! released agent is written after `release` has answered.

use super::{unavailable, ErrorBody};
use crate::AcceptedBindFacts;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// The file beside the move checkpoint (`cuts.json`) that lists released agents.
pub(crate) const FILE_NAME: &str = "released.json";
const VERSION: u64 = 1;
/// One entry per released agent is tiny; anything this large is not ours.
const SIZE_LIMIT: u64 = 4 * 1024 * 1024;

/// The refusal code a released agent's tool calls get.
pub(crate) const REFUSAL_CODE: &str = "agent_moved";

/// Where `release` said the agent's data went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Destination {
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
    Unreadable,
}

struct Inner {
    known: Known,
    /// Admitted tool calls still running, per agent.
    running: BTreeMap<String, usize>,
}

/// Why a tool call is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Moved(Destination),
    /// The tombstone file could not be read, so no agent's calls can be
    /// shown to be safe.
    Unknown,
}

impl Refusal {
    pub(crate) fn code(self) -> &'static str {
        REFUSAL_CODE
    }

    pub(crate) fn message(self) -> &'static str {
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
}

impl Default for Released {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                known: Known::Unread,
                running: BTreeMap::new(),
            }),
            finished: tokio::sync::watch::Sender::new(()),
        }
    }
}

/// Keeps an admitted tool call counted until it ends, flag writes included.
pub(crate) struct Hold {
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

/// The agents a tool call's private-content flags are recorded for: the
/// route's own agent and, for a codemode run, its head's agent.
pub(crate) fn call_agents(facts: &AcceptedBindFacts) -> Vec<String> {
    let own = facts
        .scope
        .as_ref()
        .and_then(|stamp| stamp.attributes.agent_id.as_deref());
    let head = facts
        .codemode_head
        .as_deref()
        .and_then(|head| head.scope.as_ref())
        .and_then(|stamp| stamp.attributes.agent_id.as_deref());
    let mut agents: Vec<String> = own
        .into_iter()
        .chain(head)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    agents.sort();
    agents.dedup();
    agents
}

/// The tombstone file for a checkpoint at `checkpoint`.
pub(super) fn path_beside(checkpoint: &Path) -> PathBuf {
    checkpoint.with_file_name(FILE_NAME)
}

fn read_file(path: &Path) -> io::Result<Tombstones> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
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
    Ok(stored.agents)
}

fn write_file(path: &Path, agents: &Tombstones) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Stored {
        v: VERSION,
        agents: agents.clone(),
    })
    .map_err(io::Error::other)?;
    crate::private_content::write_atomically(path, &bytes)
}

fn known_from(read: io::Result<Tombstones>) -> Known {
    match read {
        Ok(agents) => Known::Read(agents),
        Err(_) => Known::Unreadable,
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
    /// `path` is read here only when startup did not read it (participants
    /// built for tests); production reads it in `read_at_start`.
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
        match &inner.known {
            Known::Unread => unreachable!("read above"),
            Known::Unreadable => return Err(Refusal::Unknown),
            Known::Read(tombstones) => {
                if let Some(tombstone) = agents.iter().find_map(|agent| tombstones.get(agent)) {
                    return Err(Refusal::Moved(tombstone.to));
                }
            }
        }
        Ok(self.count(&mut inner, agents))
    }

    /// Another hold for work started by a call that is still counted.
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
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

    /// The current tombstones, read from the file if they are not known.
    /// Callers hold the checkpoint lock, so no other writer changes the file.
    async fn current(&self, path: Option<&Path>) -> Result<Tombstones, ErrorBody> {
        if let Known::Read(tombstones) = &self.inner.lock().unwrap().known {
            return Ok(tombstones.clone());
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
                inner.known = Known::Read(tombstones.clone());
                Ok(tombstones)
            }
            Err(error) => {
                inner.known = Known::Unreadable;
                Err(unavailable(format!(
                    "released-agent record unreadable: {error}"
                )))
            }
        }
    }

    /// Publish tombstones for `agents`, so their new tool calls are refused.
    /// The caller then waits with [`Self::drained`] and makes them durable
    /// with [`Self::persist`] before answering `release`.
    pub(super) async fn publish(
        &self,
        path: Option<&Path>,
        agents: &[String],
        cut: &str,
        to: Destination,
    ) -> Result<(), ErrorBody> {
        let mut tombstones = self.current(path).await?;
        for agent in agents {
            tombstones.insert(
                agent.clone(),
                Tombstone {
                    cut: cut.to_owned(),
                    to,
                },
            );
        }
        self.inner.lock().unwrap().known = Known::Read(tombstones);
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
            // The sender lives in `self`, so this only fails if it is gone.
            if finished.changed().await.is_err() {
                return;
            }
        }
    }

    /// Write the published tombstones to the file and sync it.
    pub(super) async fn persist(&self, path: Option<&Path>) -> Result<(), ErrorBody> {
        let Some(path) = path else {
            return Ok(());
        };
        let tombstones = self.current(Some(path)).await?;
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || write_file(&path, &tombstones))
            .await
            .map_err(unavailable)?
            .map_err(|error| unavailable(format!("released-agent record not written: {error}")))
    }

    /// Remove the tombstones of `agents`, which live on this computer again.
    /// The file is synced before memory changes, so a failed write leaves
    /// the refusal in force.
    pub(super) async fn lift(
        &self,
        path: Option<&Path>,
        agents: &[String],
    ) -> Result<(), ErrorBody> {
        let mut tombstones = self.current(path).await?;
        let before = tombstones.len();
        tombstones.retain(|agent, _| !agents.contains(agent));
        if tombstones.len() == before {
            return Ok(());
        }
        if let Some(path) = path {
            let path = path.to_owned();
            let written = tombstones.clone();
            tokio::task::spawn_blocking(move || write_file(&path, &written))
                .await
                .map_err(unavailable)?
                .map_err(|error| {
                    unavailable(format!("released-agent record not written: {error}"))
                })?;
        }
        self.inner.lock().unwrap().known = Known::Read(tombstones);
        Ok(())
    }
}
