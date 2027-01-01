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

pub(super) mod admission;
pub(crate) mod replacement;
pub(super) mod schema;
mod writer;
pub(super) use writer::Save;

use super::*;
use crate::private_content::{sync_directory, Activated};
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

impl Cut {
    pub(super) fn finished(&self, next: Step, op: Op, canonical: &Value, reply: Value) -> Self {
        self.clone().finish(next, op, canonical, reply)
    }

    pub(super) fn finish(mut self, next: Step, op: Op, canonical: &Value, reply: Value) -> Self {
        self.step = next;
        // Only the finished cut gives up its snapshot and staged bytes.
        // Unrelated historical snapshots and parked imports are left intact.
        if matches!(next, Step::Activated | Step::Released | Step::Aborted) {
            self.payloads.clear();
            self.refs = None;
            self.stage = None;
        }
        self.replies.insert(
            op.method().into(),
            Reply {
                request: canonical.clone(),
                reply,
            },
        );
        self
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Document {
    format_version: u64,
    pub cuts: BTreeMap<String, Cut>,
    /// The labels recorded at an export or activation. Legacy files can also
    /// hold baselines from immediate imports. Version 1 has no such member.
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
    pub(super) fn is_version_3(&self) -> bool {
        self.format_version >= VERSION_3
    }

    /// The labels activated moves made effective here; none before version 3.
    pub(super) fn activated_view(&self) -> Activated {
        self.activated.clone().unwrap_or_default()
    }

    fn image_imports(&self) -> BTreeSet<String> {
        self.cuts
            .values()
            // Legacy imports already applied their labels; they do not hold
            // any labels back from the receiving computer.
            .filter(|cut| matches!(cut.stage, Some(Stage::Proof(_))))
            .flat_map(|cut| cut.payloads.keys().cloned())
            .collect()
    }

    /// Begin a version 3 candidate after converting any parked legacy cuts.
    /// The caller still has to admit and commit this candidate.
    pub(super) fn upgrade_to_v3(&mut self) {
        self.format_version = VERSION_3;
        self.activated.get_or_insert_with(BTreeMap::new);
    }
}

/// Staged import owners from the last trusted checkpoint, plus any import
/// about to be written. `None` means the checkpoint could not be read or its
/// write outcome could not be confirmed. External edits are not seen until
/// the next checkpoint read because egress consults only this view.
#[derive(Default)]
pub(super) struct ImageImports(Mutex<Option<BTreeSet<String>>>);

impl ImageImports {
    pub(super) fn readable_empty() -> Self {
        Self(Mutex::new(Some(BTreeSet::new())))
    }

    fn replace(&self, view: Option<BTreeSet<String>>) -> Option<BTreeSet<String>> {
        std::mem::replace(&mut *self.0.lock().unwrap(), view)
    }

    fn publish(&self, document: Option<&Document>) {
        self.replace(document.map(Document::image_imports));
    }
}

#[derive(Default)]
pub(super) struct State {
    pub document: Document,
    /// Advances when an agent-data request takes over reading or writing the checkpoint.
    generation: u64,
    /// The operation whose final rename may not be durable yet.
    pending: Option<WriteKey>,
    /// A Unix confirmation can outlive its request. While it runs, a new
    /// replacement needs a successful sync and read of the surviving image.
    #[cfg(unix)]
    pub(super) confirming: Option<tokio::sync::watch::Receiver<()>>,
    /// A v3 checkpoint has been synced by this process after its own write.
    wrote_v3: bool,
}

#[derive(Default)]
pub(super) enum ViewRetry {
    #[default]
    Never,
    Reading,
    Finished(Instant),
}

struct FinishViewRetry(Arc<Participant>);

impl Drop for FinishViewRetry {
    fn drop(&mut self) {
        *self.0.view_retry.lock().unwrap() = ViewRetry::Finished(Instant::now());
    }
}

pub(super) type Guard = tokio::sync::OwnedMutexGuard<State>;

pub(super) fn require_no_confirmation(_guard: &Guard) -> Result<(), ErrorBody> {
    #[cfg(unix)]
    if _guard
        .confirming
        .as_ref()
        .is_some_and(|io| io.has_changed().is_ok())
    {
        return Err(unavailable("checkpoint confirmation is still running"));
    }
    Ok(())
}

pub(super) struct WriteKey {
    pub op: Op,
    pub canonical: Value,
}

/// Bound the final source-side image before the request can save a snapshot
/// or upload anything. The caller replaces the preview with the actual cut
/// before any save.
pub(super) async fn admit_source(
    mut document: Document,
    id: &str,
    preview: Cut,
    growth: usize,
) -> Result<Document, ErrorBody> {
    document.cuts.insert(id.to_owned(), preview);
    tokio::task::spawn_blocking(move || {
        admission::admit(&document, growth)?;
        Ok(document)
    })
    .await
    .map_err(unavailable)?
}

impl Participant {
    pub fn image_disclosure_allowed(&self, agent: &str) -> bool {
        self.image_imports
            .0
            .lock()
            .ok()
            .is_some_and(|view| view.as_ref().is_some_and(|owners| !owners.contains(agent)))
    }

    fn publish_read_views(&self, marks: &PrivateContent, document: Option<&Document>) {
        marks.publish_activated(document.map(Document::activated_view));
        self.image_imports.publish(document);
    }

    /// Load activated labels and staged import owners before serving requests.
    /// If the checkpoint can't be read, queries report content as private and
    /// agent-owned screenshots stay unavailable until a later read succeeds.
    pub fn publish_view_at_start(&self, marks: &PrivateContent) {
        match self.state.try_lock() {
            Ok(guard) => {
                let document = self.read_now(&guard.document).ok();
                if let Some(doc) = &document {
                    self.released.project(doc);
                }
                self.publish_read_views(marks, document.as_ref());
            }
            Err(_) => self.publish_read_views(marks, None),
        }
    }

    /// A privacy query can recover a missing view without waiting for an
    /// agent-data request. Never wait behind a move that holds the lock.
    pub async fn retry_view(self: &Arc<Self>, marks: &Arc<PrivateContent>) {
        let Ok(guard) = self.state.try_lock() else {
            return;
        };
        // A renamed image with an uncertain outcome needs agent-data
        // recovery; a privacy query must not trust an ordinary read of it.
        if guard.pending.is_some() || !marks.activated_view_unavailable() {
            return;
        }
        let Some(path) = self.path.clone() else {
            if !self.requires_persistence {
                self.publish_read_views(marks, Some(&guard.document));
            }
            return;
        };
        // Only agent-data requests can retry a failed Windows startup
        // rewrite, since it is a replacement and must own the write lock.
        if cfg!(windows) && !self.directory_synced.load(Ordering::SeqCst) {
            return;
        }
        let generation = guard.generation;
        {
            let mut retry = self.view_retry.lock().unwrap();
            match *retry {
                ViewRetry::Reading => return,
                ViewRetry::Finished(last) if last.elapsed() < VIEW_RETRY_INTERVAL => return,
                _ => *retry = ViewRetry::Reading,
            }
        }
        drop(guard);

        let finish = FinishViewRetry(self.clone());
        let marks = marks.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let participant = &finish.0;
            #[cfg(any(test, agent_data_fixtures))]
            {
                let hook = participant.before_retry_read.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            let loaded = read_synced(&path, &participant.directory_synced);
            #[cfg(any(test, agent_data_fixtures))]
            {
                let hook = participant.after_retry_read.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            // A timed-out read can finish after a move has published a newer
            // view. Never publish if a request took over since the read began.
            if let Ok(document) = loaded {
                if let Ok(guard) = participant.state.try_lock() {
                    if guard.generation == generation {
                        participant.publish_read_views(&marks, Some(&document));
                        participant.released.project(&document);
                    }
                }
            }
            drop(finish);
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
            #[cfg(windows)]
            Some(path) if self.directory_synced.load(Ordering::SeqCst) => read(path),
            #[cfg(windows)]
            Some(_) => Err(unavailable("checkpoint startup rewrite has not completed")),
            #[cfg(not(windows))]
            Some(path) => read_synced(path, &self.directory_synced),
        }
    }
}

/// Trust the checkpoint only after the startup durability check. Agent-data
/// calls own the checkpoint lock and can retry a failed startup check.
fn read_synced(path: &Path, synced: &AtomicBool) -> Result<Document, ErrorBody> {
    if !synced.load(Ordering::SeqCst) {
        sync_at_start(path, synced)?;
    }
    read(path)
}

/// Establish durability before trusting existing entries. Unix syncs the
/// directory; Windows validates and rewrites an existing checkpoint, since a
/// previous process may have stopped after an unconfirmed move. A fresh home
/// has no checkpoint entry to sync or rewrite.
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
    #[cfg(windows)]
    if path.try_exists().map_err(unavailable)? {
        replacement::rewrite_survivor(path)?;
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
    let unreadable = |error: std::io::Error| {
        unavailable(format!(
            "checkpoint format floor unreadable: {:?}",
            error.kind()
        ))
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(unreadable(e)),
    };
    let mut bytes = Vec::new();
    file.take(SIZE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() > SIZE_LIMIT {
        return Err(floor_refused("exceeds size limit"));
    }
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
    read_image(path).map(|(document, _)| document)
}

fn read_image(path: &Path) -> Result<(Document, Option<Vec<u8>>), ErrorBody> {
    let document = match File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(SIZE_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(unavailable)?;
            if bytes.len() > SIZE_LIMIT {
                return Err(unavailable("checkpoint file exceeds size limit"));
            }
            Some((schema::decode(&bytes)?, bytes))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(unavailable(e)),
    };
    let floor = read_floor(&floor_path(path))?;
    match document {
        None if floor >= VERSION_3 => Err(floor_refused(
            "names version 3 but the checkpoint is missing",
        )),
        None => Ok((Document::default(), None)),
        Some((document, _)) if document.is_version_3() && floor < VERSION_3 => {
            Err(floor_refused("does not name the version 3 checkpoint"))
        }
        Some((document, bytes)) => Ok((document, Some(bytes))),
    }
}
