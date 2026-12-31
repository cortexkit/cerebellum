//! Durable notice progress for a single verified assignment.

mod directory;
#[cfg(test)]
mod tests;

use std::sync::Mutex;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use cerebellum_core::format_floor::{self, DurableFormat, FloorError, FORMAT_FLOOR_FILE};
use sha2::{Digest, Sha256};

use crate::mail_address::{
    assigned_fields::{is_token, MAX_ASSIGNMENT},
    batches::{self, Progress, Proposal, Refusal, Scope, MAX_IMAGE_BYTES},
};

use directory::Directory;

pub(crate) const TREE: &str = "mail-source";
pub(crate) const FORMAT: DurableFormat = DurableFormat::new(TREE, batches::VERSION as u64);
const MAX_FLOOR_BYTES: usize = 64 * 1024;
// Every assignment file shares one directory lock, which does not wait on a
// competing writer. Serialize this process's saves and removals first.
static WRITER: Mutex<()> = Mutex::new(());

// Store only the categories a caller can act on, not paths, decoder errors or input bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::mail_address) enum Fault {
    InvalidAssignment,
    Damaged,
    Newer,
    Foreign,
    Closed,
    Write,
    State(Refusal),
}

pub(in crate::mail_address) enum Loaded {
    Ready(Progress),
    LostPosition(Proposal<()>),
}

pub(in crate::mail_address) struct ProgressFile {
    tree: PathBuf,
    name: String,
    binding: [u8; 32],
}

impl ProgressFile {
    pub(in crate::mail_address) fn prune(
        data_home: &Path,
        current_ids: impl Iterator<Item = impl AsRef<str>>,
        current: impl Fn() -> bool,
    ) -> Result<(), Fault> {
        let kept = current_ids
            .map(|id| assignment_digest(id.as_ref()).map(|id| file_name(&id)))
            .collect::<Result<HashSet<_>, _>>()?;
        let _writer = WRITER.lock().map_err(|_| Fault::Write)?;
        let Some(tree) = Directory::open(&tree_path(data_home)).map_err(|_| Fault::Write)? else {
            return Ok(());
        };
        tree.prune(|name| canonical_name(name) && !kept.contains(name), current)
            .map_err(|_| Fault::Write)
    }

    /// `binding` is the live source's digest of the local evidence and owner.
    /// Bind it to the service's assignment id as well, so moving a file does
    /// not let a different assignment with the same local evidence resume it.
    pub(in crate::mail_address) fn new(
        data_home: &Path,
        assignment: &str,
        binding: [u8; 32],
    ) -> Result<Self, Fault> {
        let id = assignment_digest(assignment)?;
        let mut digest = Sha256::new();
        digest.update(b"cerebellum/mail-source/binding\0");
        digest.update(id);
        digest.update(binding);
        Ok(Self {
            tree: tree_path(data_home),
            name: file_name(&id),
            binding: digest.finalize().into(),
        })
    }

    pub(in crate::mail_address) fn scope(&self, revision: u64) -> Scope {
        Scope {
            binding: self.binding,
            revision,
        }
    }

    /// Observe without creating or changing files, including on first use.
    pub(in crate::mail_address) fn read(&self) -> Result<Option<Progress>, Fault> {
        let Some(tree) = Directory::open(&self.tree).map_err(|_| Fault::Damaged)? else {
            return Ok(None);
        };
        floor(&tree)?;
        self.read_image(&tree)
    }

    pub(in crate::mail_address) fn load(
        &self,
        revision: u64,
        has_position: bool,
        now_ms: u64,
    ) -> Result<Loaded, Fault> {
        let scope = self.scope(revision);
        Ok(match self.read()? {
            Some(progress) => Loaded::Ready(progress),
            None if has_position => {
                Loaded::LostPosition(Progress::missing(scope, now_ms).map_err(Fault::State)?)
            }
            None => Loaded::Ready(Progress::new(scope)),
        })
    }

    /// An earlier replacement whose directory flush failed can already be
    /// readable. Confirm it before reusing a result that needs no new write.
    pub(in crate::mail_address) fn confirm(&self) -> Result<(), Fault> {
        Directory::open(&self.tree)
            .map_err(|_| Fault::Write)?
            .ok_or(Fault::Write)?
            .sync()
            .map_err(|_| Fault::Write)
    }

    fn read_image(&self, tree: &Directory) -> Result<Option<Progress>, Fault> {
        let bytes = tree
            .read(&self.name, MAX_IMAGE_BYTES)
            .map_err(|_| Fault::Damaged)?;
        bytes
            .map(|bytes| {
                #[derive(serde::Deserialize)]
                struct Version {
                    version: u64,
                }

                let Version { version } =
                    serde_json::from_slice(&bytes).map_err(|_| Fault::Damaged)?;
                FORMAT.refuse_newer(version).map_err(|_| Fault::Newer)?;
                Progress::decode(&bytes, self.binding).map_err(|error| match error {
                    Refusal::WrongBinding => Fault::Foreign,
                    _ => Fault::Damaged,
                })
            })
            .transpose()
    }

    // Called by Proposal::commit, after checking the proposal belongs to this file.
    pub(in crate::mail_address) fn save_if(
        &self,
        next: &Progress,
        mut open: impl FnMut() -> bool,
    ) -> Result<(), Fault> {
        let bytes = next.encode().map_err(Fault::State)?;
        let _writer = WRITER.lock().map_err(|_| Fault::Write)?;
        if !open() {
            return Err(Fault::Closed);
        }
        let tree = Directory::ensure(&self.tree).map_err(|_| Fault::Write)?;
        let _lock = tree.lock().map_err(|_| Fault::Write)?;
        let new_floor = floor(&tree)?;
        let current = self.read_image(&tree)?;
        if current
            .as_ref()
            .is_some_and(|current| current.revision() > next.revision())
        {
            return Err(Fault::State(Refusal::StaleRevision));
        }
        if !open() {
            return Err(Fault::Closed);
        }
        if let Some(new_floor) = new_floor {
            tree.replace(FORMAT_FLOOR_FILE, &new_floor)
                .map_err(|_| Fault::Write)?;
        }
        if current.as_ref() == Some(next) {
            // A retry can find the complete bytes from a previous write whose
            // directory flush failed. Confirm them before handing out a reply.
            return tree.sync().map_err(|_| Fault::Write);
        }
        tree.replace(&self.name, &bytes).map_err(|_| Fault::Write)
    }

    /// Unassignment removes only the named file, even if its contents or
    /// the floor can't be read. An inactive source need not create any files.
    pub(in crate::mail_address) fn remove(data_home: &Path, assignment: &str) -> Result<(), Fault> {
        let name = file_name(&assignment_digest(assignment)?);
        let _writer = WRITER.lock().map_err(|_| Fault::Write)?;
        let Some(tree) = Directory::open(&tree_path(data_home)).map_err(|_| Fault::Write)? else {
            return Ok(());
        };
        tree.remove(&name).map_err(|_| Fault::Write)
    }
}

fn canonical_name(name: &str) -> bool {
    name.strip_suffix(".json").is_some_and(|stem| {
        stem.len() == 64
            && stem
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn tree_path(data_home: &Path) -> PathBuf {
    format_floor::module_directory(data_home).join(TREE)
}

fn assignment_digest(assignment: &str) -> Result<[u8; 32], Fault> {
    if !is_token(assignment, MAX_ASSIGNMENT) {
        return Err(Fault::InvalidAssignment);
    }
    Ok(Sha256::digest(assignment.as_bytes()).into())
}

fn file_name(digest: &[u8; 32]) -> String {
    use std::fmt::Write as _;

    let mut name = String::with_capacity(digest.len() * 2 + 5);
    for byte in digest {
        write!(&mut name, "{byte:02x}").expect("writing to a String does not fail");
    }
    name.push_str(".json");
    name
}

fn floor(tree: &Directory) -> Result<Option<Vec<u8>>, Fault> {
    let existing = tree
        .read(FORMAT_FLOOR_FILE, MAX_FLOOR_BYTES)
        .map_err(|_| Fault::Damaged)?;
    // The path is diagnostic only. Never pass an assignment name or a path
    // from the operator's data home to the decoder.
    let prepared = format_floor::prepare_floor_bytes(
        Path::new(FORMAT_FLOOR_FILE),
        existing.as_deref(),
        FORMAT,
    )
    .map_err(|error| match error {
        FloorError::NewerWriter { .. } => Fault::Newer,
        _ => Fault::Damaged,
    })?;
    Ok((existing.as_deref() != Some(prepared.as_slice())).then_some(prepared))
}
