//! Remembers which Fonsos no longer exist, also after a restart.
//!
//! A session can outlive its Fonso. Without this memory a restart would forget
//! that the Fonso has ended, and the setting that lets signed apps go without a
//! question could save a new permission for it.
//!
//! An id gets in, and out again, only after Agents and Projects said so about
//! exactly this id. So nothing here can stop a living Fonso, and a file that
//! can't be read counts as empty: the next pass finds the same ids again.
//!
//! For the same reason the file raises no format floor. An older version of this
//! program loses nothing by not knowing it, so it must not block the way back.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use cerebellum_core::format_floor::DurableFormat;
use serde::{Deserialize, Serialize};

pub(crate) const FORMAT: DurableFormat = DurableFormat::new("ended-fonsos", 1);
pub(crate) const FILE: &str = "ended-fonsos.json";

/// How many rows of each kind were durably removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts(BTreeMap<&'static str, usize>);

impl Counts {
    pub(crate) fn add(&mut self, kind: &'static str, count: usize) {
        if count > 0 {
            *self.0.entry(kind).or_default() += count;
        }
    }

    pub(crate) fn total(&self) -> Option<usize> {
        (!self.0.is_empty()).then(|| self.0.values().sum())
    }
}

/// The ids of Fonsos that no longer exist. Every store that saves something for
/// a Fonso holds the same set and asks it under its own lock.
#[derive(Clone, Debug, Default)]
pub(crate) struct EndedAgents(Arc<Mutex<BTreeSet<String>>>);

impl EndedAgents {
    fn ids(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn contains(&self, agent: &str) -> bool {
        self.ids().contains(agent)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ids().is_empty()
    }

    pub(super) fn all(&self) -> BTreeSet<String> {
        self.ids().clone()
    }

    pub(crate) fn insert(&self, agent: &str) {
        self.ids().insert(agent.to_owned());
    }

    pub(super) fn remove(&self, agent: &str) {
        self.ids().remove(agent);
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u64,
    agents: BTreeSet<String>,
}

enum OnDisk {
    /// None when the file is missing or can't be read.
    Ids(BTreeSet<String>),
    /// Written by a newer version of this program, which may need it whole.
    Newer,
}

/// The file, and the ids that need no other attempt to save them.
#[derive(Default)]
pub(super) struct EndedFile {
    /// `None` in a test or probe that must not touch the person's data. Then
    /// the ids last as long as the process.
    place: Option<PathBuf>,
    settled: BTreeSet<String>,
}

impl EndedFile {
    /// Read the file at `path` into `ended`.
    pub(super) fn open(path: PathBuf, ended: &EndedAgents) -> Self {
        let mut file = Self {
            place: Some(path),
            settled: BTreeSet::new(),
        };
        if let OnDisk::Ids(ids) = file.read() {
            ended.ids().extend(ids.iter().cloned());
            file.settled = ids;
        }
        file
    }

    fn read(&self) -> OnDisk {
        let Some(path) = &self.place else {
            return OnDisk::Ids(BTreeSet::new());
        };
        let value: serde_json::Value = crate::permission_files::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if value["version"]
            .as_u64()
            .is_some_and(|version| FORMAT.refuse_newer(version).is_err())
        {
            return OnDisk::Newer;
        }
        OnDisk::Ids(
            serde_json::from_value::<Saved>(value)
                .ok()
                .filter(|saved| saved.version == FORMAT.version)
                .map(|saved| saved.agents)
                .unwrap_or_default(),
        )
    }

    pub(super) fn is_settled(&self, agent: &str) -> bool {
        self.settled.contains(agent)
    }

    /// Whether none of `ended` needs another attempt to save it.
    pub(super) fn has_all(&self, ended: &EndedAgents) -> bool {
        ended.ids().is_subset(&self.settled)
    }

    /// Save the ids after `change`. When this fails, the next pass tries again.
    pub(super) fn save(&mut self, change: impl FnOnce(&mut BTreeSet<String>)) -> io::Result<()> {
        // Another start of the module may have added some meanwhile.
        let on_disk = self.read();
        let writable = matches!(on_disk, OnDisk::Ids(_));
        let mut agents = match on_disk {
            OnDisk::Ids(ids) => ids,
            OnDisk::Newer => BTreeSet::new(),
        };
        agents.extend(self.settled.iter().cloned());
        change(&mut agents);
        if let Some(path) = self.place.as_ref().filter(|_| writable) {
            crate::permission_files::check(path)?;
            let saved = Saved {
                version: FORMAT.version,
                agents,
            };
            let bytes = serde_json::to_vec_pretty(&saved)?;
            cerebellum_core::file_replace::write_atomically(path, &bytes)?;
            agents = saved.agents;
        }
        self.settled = agents;
        Ok(())
    }
}
