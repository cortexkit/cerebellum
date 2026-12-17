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

use super::*;
use cerebellum_core::format_floor::{FormatFloor, FORMAT_FLOOR_FILE};
use std::{fs::File, io::Read};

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
            format_version: CHECKPOINT_FORMAT.version,
            cuts: BTreeMap::new(),
            last: BTreeMap::new(),
            activated: None,
        }
    }
}

impl Participant {
    pub(super) async fn load(&self, memory: &Document) -> Result<Document, ErrorBody> {
        let Some(path) = self.path.clone() else {
            return Ok(memory.clone());
        };
        tokio::task::spawn_blocking(move || {
            let file = match File::open(path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Document::default())
                }
                Err(e) => return Err(unavailable(e)),
            };
            let mut bytes = Vec::new();
            file.take(16 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(unavailable)?;
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(unavailable("checkpoint file exceeds size limit"));
            }
            let document = schema::decode(&bytes)?;
            // A valid version 3 file is still refused: this build cannot yet
            // answer label queries from its activated labels, and writing it
            // back as version 2 would drop them and any staged import.
            if CHECKPOINT_FORMAT
                .refuse_newer(document.format_version)
                .is_err()
            {
                return Err(unavailable("unsupported checkpoint version"));
            }
            Ok(document)
        })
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
        document.format_version = CHECKPOINT_FORMAT.version;
        let Some(path) = self.path.clone() else {
            *guard = document.clone();
            return Ok((guard, document));
        };
        tokio::task::spawn_blocking(move || {
            let bytes = serde_json::to_vec(&document).map_err(unavailable)?;
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(unavailable("checkpoint file exceeds size limit"));
            }
            // Keep the checkpoint lock held until the actual disk write ends,
            // even when the request waiting for this thread is cancelled.
            // The floor names version 2 before the first version 2 write, so
            // staging refuses a build that can't read it.
            let floor = FormatFloor::at(
                path.parent()
                    .expect("checkpoint directory")
                    .join(FORMAT_FLOOR_FILE),
            );
            floor.raise(CHECKPOINT_FORMAT).map_err(unavailable)?;
            crate::private_content::write_atomically(&path, &bytes).map_err(unavailable)?;
            Ok((guard, document))
        })
        .await
        .map_err(unavailable)?
    }
}
