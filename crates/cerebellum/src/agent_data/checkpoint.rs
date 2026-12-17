//! Per-cut replay records are separate from permanent privacy marks.
//!
//! Finished cuts are kept for good, holding only their step and saved
//! replies, so a repeated request keeps getting its first reply. Retiring
//! them would need two things first. The agent-data move contract
//! (`cortexkit-role-agent-data`) would have to state how long a repeated
//! request must keep its first answer, since a retired cut answers as
//! unknown; it states no such window today. And the checkpoint would need a
//! new format version recording when each cut finished, declared in the
//! format floor (the file that stops an older build from opening data it
//! can't read).

pub(super) mod schema;

// The reader never calls these helpers. The writer will wire admission,
// migration and replacement together with its stop and recovery handling.
#[allow(dead_code)]
pub(super) mod admission;
#[allow(dead_code)]
pub(super) mod replacement;

use super::*;
use crate::private_content::{sync_directory, write_atomically, Activated};
use cerebellum_ability::package::parse_json_with_unique_members;
use cerebellum_core::format_floor::{FormatFloor, FORMAT_FLOOR_FILE, FORMAT_FLOOR_FORMAT};
use std::{
    fs::File,
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::time::Instant;

/// The largest checkpoint file read or written.
const SIZE_LIMIT: usize = 16 * 1024 * 1024;

/// The first checkpoint version with activated labels and staged imports.
const VERSION_3: u64 = 3;
const VIEW_RETRY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reply {
    pub request: Value,
    pub reply: Value,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cut {
    pub step: Step,
    pub refs: Option<cortexkit_role_agent_data::refs::Refs>,
    pub payloads: BTreeMap<String, Payload>,
    pub replies: BTreeMap<String, Reply>,
    /// Version 3 only: present exactly while an imported cut waits for its
    /// activation or abort. Its payloads are held here without being
    /// applied to this computer's labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<Stage>,
}

/// How a version 3 checkpoint vouches for an imported cut's held payloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Stage {
    /// `{"proof":"<64 lowercase hex>"}`: the [`schema::stage_proof`] of the
    /// cut's saved import request and payloads, taken when they were staged.
    Proof(String),
    /// `{"legacy_applied":true}`: a cut imported by a version 1 or 2 writer,
    /// which applied its labels at import. It never has a proof.
    LegacyApplied(bool),
}

impl Default for Cut {
    fn default() -> Self {
        Self {
            step: Step::None,
            refs: None,
            payloads: BTreeMap::new(),
            replies: BTreeMap::new(),
            stage: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Document {
    format_version: u64,
    pub cuts: BTreeMap<String, Cut>,
    /// Version 2 only: each agent's local flag set right after its last
    /// export or import on this computer. `diverged` answers `at_cut` while
    /// the agent's flags here are still within that set. Version 1 files have
    /// no such member; they are written back as version 2.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last: BTreeMap<String, BTreeSet<Source>>,
    /// Version 3 only, and always present there: the label categories that
    /// activated moves made effective for each agent, kept apart from the
    /// labels this computer recorded itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activated: Option<BTreeMap<String, BTreeSet<Source>>>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            format_version: CHECKPOINT_WRITE_FORMAT.version,
            cuts: BTreeMap::new(),
            last: BTreeMap::new(),
            activated: None,
        }
    }
}

impl Document {
    /// Whether this is a version 3 record, which this build reads but never
    /// writes.
    pub(super) fn is_version_3(&self) -> bool {
        self.format_version >= VERSION_3
    }

    /// The labels activated moves made effective here; none before version 3.
    pub(super) fn activated_view(&self) -> Activated {
        self.activated.clone().unwrap_or_default()
    }

    /// Begin a version 3 candidate after converting any parked legacy cuts.
    /// The caller still has to admit and commit this candidate.
    #[allow(dead_code)]
    pub(super) fn upgrade_to_v3(&mut self) {
        self.format_version = VERSION_3;
        self.activated.get_or_insert_with(BTreeMap::new);
    }
}

impl Participant {
    /// Read the checkpoint at startup and give `marks` its activated labels
    /// before the first query is answered. If it can't be read, queries
    /// answer marked until a later read succeeds.
    pub(crate) fn publish_view_at_start(&self, marks: &PrivateContent) {
        match self.state.try_lock() {
            Ok(memory) => {
                let view = self.read_now(&memory).ok().map(|doc| doc.activated_view());
                marks.publish_activated(view);
            }
            Err(_) => marks.publish_activated(None),
        }
    }

    /// A privacy query can recover a missing view without waiting for an
    /// agent-data request. Never wait behind a move that holds the lock.
    pub(crate) async fn retry_view(self: &Arc<Self>, marks: &Arc<PrivateContent>) {
        let Ok(memory) = self.state.clone().try_lock_owned() else {
            return;
        };
        if !marks.activated_view_unavailable()
            || self
                .last_view_retry
                .lock()
                .unwrap()
                .is_some_and(|last| last.elapsed() < VIEW_RETRY_INTERVAL)
        {
            return;
        }
        let participant = self.clone();
        let marks = marks.clone();
        // Keep the checkpoint lock through publication even if the query
        // times out, so a retry can't overwrite a newer move's view.
        let _ = tokio::task::spawn_blocking(move || {
            let loaded = participant.read_now(&memory);
            #[cfg(test)]
            {
                let hook = participant.after_retry_read.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            *participant.last_view_retry.lock().unwrap() = Some(Instant::now());
            if let Ok(document) = loaded {
                marks.publish_activated(Some(document.activated_view()));
            }
        })
        .await;
    }

    /// Read the checkpoint on this thread: the in-memory copy, or the file.
    fn read_now(&self, memory: &Document) -> Result<Document, ErrorBody> {
        if self.requires_persistence && self.path.is_none() {
            return Err(unavailable("no durable data home"));
        }
        match &self.path {
            None => Ok(memory.clone()),
            Some(path) => read_synced(path, &self.directory_synced),
        }
    }

    pub(super) async fn load(&self, memory: &Document) -> Result<Document, ErrorBody> {
        if self.requires_persistence && self.path.is_none() {
            return Err(unavailable("no durable data home"));
        }
        let Some(path) = self.path.clone() else {
            return Ok(memory.clone());
        };
        let synced = self.directory_synced.clone();
        tokio::task::spawn_blocking(move || read_synced(&path, &synced))
            .await
            .map_err(unavailable)?
    }

    /// Persist `document`, then hand it back with the lock. Serializing and
    /// writing the whole document both run on a blocking thread, so a large
    /// checkpoint never occupies an async worker. A durable participant reads
    /// its state from the file on every request, so only the in-memory one
    /// keeps a copy under the lock.
    pub(super) async fn save(
        &self,
        mut document: Document,
        mut guard: tokio::sync::OwnedMutexGuard<Document>,
    ) -> Result<(tokio::sync::OwnedMutexGuard<Document>, Document), ErrorBody> {
        // Version 2 has no place for activated labels or a staged import, so
        // a document holding either is never written as version 2.
        if document.activated.is_some() || document.cuts.values().any(|c| c.stage.is_some()) {
            return Err(unavailable("checkpoint holds version 3 state"));
        }
        // Every write is version 2, including a version 1 file read back.
        document.format_version = CHECKPOINT_WRITE_FORMAT.version;
        let Some(path) = self.path.clone() else {
            *guard = document.clone();
            return Ok((guard, document));
        };
        tokio::task::spawn_blocking(move || {
            let bytes = serde_json::to_vec(&document).map_err(unavailable)?;
            if bytes.len() > SIZE_LIMIT {
                return Err(unavailable("checkpoint file exceeds size limit"));
            }
            // Keep the checkpoint lock held until the actual disk write ends,
            // even when the request waiting for this thread is cancelled.
            // The floor names version 2 before the first version 2 write, so
            // staging refuses a build that can't read it. A floor naming
            // version 3 already stays as it is: raising never lowers it.
            let floor = floor_path(&path);
            read_floor(&floor)?;
            FormatFloor::at(floor)
                .raise(CHECKPOINT_WRITE_FORMAT)
                .map_err(unavailable)?;
            // Any failure, including a failed directory sync after the
            // rename, is `unavailable`: the request may be retried.
            write_atomically(&path, &bytes).map_err(unavailable)?;
            Ok((guard, document))
        })
        .await
        .map_err(unavailable)?
    }
}

/// Read the checkpoint at `path` once its directory has been synced in this
/// process. Until then an entry in it may still vanish in a crash, so nothing
/// is read from it; each read retries the sync that startup could not finish.
fn read_synced(path: &Path, synced: &AtomicBool) -> Result<Document, ErrorBody> {
    if !synced.load(Ordering::SeqCst) {
        sync_at_start(path, synced)?;
    }
    read(path)
}

/// Sync the checkpoint directory before anything in it is trusted, and
/// remember a success in `synced`. A directory that does not exist yet is a
/// fresh home with nothing to lose; any other error opening or syncing it is
/// a failure.
pub(super) fn sync_at_start(path: &Path, synced: &AtomicBool) -> Result<(), ErrorBody> {
    let directory = path.parent().expect("checkpoint directory");
    match sync_directory(directory) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(unavailable(format!(
                "checkpoint directory not synced: {:?}",
                e.kind()
            )))
        }
    }
    synced.store(true, Ordering::SeqCst);
    Ok(())
}

fn floor_path(checkpoint: &Path) -> PathBuf {
    checkpoint
        .parent()
        .expect("checkpoint directory")
        .join(FORMAT_FLOOR_FILE)
}

fn floor_refused(why: &'static str) -> ErrorBody {
    unavailable(format!("checkpoint format floor is refused: {why}"))
}

/// The checkpoint version the floor file at `path` names, or 0 when the file
/// or its checkpoint entry is absent.
///
/// The shared floor reader keeps only the last of two repeated members, so
/// the original bytes are checked for repeats here first. A floor this build
/// cannot read, or one naming a checkpoint version newer than it reads, is
/// refused before it is trusted or raised.
fn read_floor(path: &Path) -> Result<u64, ErrorBody> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FloorFile {
        version: u64,
        floors: BTreeMap<String, u64>,
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(unavailable(format!(
                "checkpoint format floor unreadable: {:?}",
                e.kind()
            )))
        }
    };
    let value = parse_json_with_unique_members(&bytes)
        .map_err(|_| floor_refused("not JSON with unique members"))?;
    let file: FloorFile =
        serde_json::from_value(value).map_err(|_| floor_refused("not a floor file"))?;
    if file.version != FORMAT_FLOOR_FORMAT.version {
        return Err(floor_refused("unknown floor file version"));
    }
    let floor = file
        .floors
        .get(CHECKPOINT_READ_FORMAT.name)
        .copied()
        .unwrap_or(0);
    if CHECKPOINT_READ_FORMAT.refuse_newer(floor).is_err() {
        return Err(floor_refused("names a newer checkpoint version"));
    }
    Ok(floor)
}

/// Read and check the checkpoint at `path` together with its floor.
///
/// The file is decoded first, so a damaged record is refused for its own
/// reason. The floor must then agree with the file: a floor naming version 3
/// means a version 3 file was written, so a missing file is refused rather
/// than read as empty, and a version 3 file needs a floor naming it. A floor
/// of 3 beside a version 1 or 2 file is the image an interrupted first
/// version 3 write leaves, and is read normally.
pub(super) fn read(path: &Path) -> Result<Document, ErrorBody> {
    let document = match File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(SIZE_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(unavailable)?;
            if bytes.len() > SIZE_LIMIT {
                return Err(unavailable("checkpoint file exceeds size limit"));
            }
            Some(schema::decode(&bytes)?)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(unavailable(e)),
    };
    let floor = read_floor(&floor_path(path))?;
    match document {
        None if floor >= VERSION_3 => Err(floor_refused(
            "names version 3 but the checkpoint is missing",
        )),
        None => Ok(Document::default()),
        Some(document) if document.is_version_3() && floor < VERSION_3 => {
            Err(floor_refused("does not name the version 3 checkpoint"))
        }
        Some(document) => Ok(document),
    }
}
