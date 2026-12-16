//! The one checked cleanup of the capture directory.
//!
//! It runs at module startup and again before each new sign-in, while the
//! caller holds the capture slot, so no capture of this module is using the
//! directory while it runs. It deletes an entry only when all of these hold:
//!
//! - the entry is a real directory, owned by this user and private, directly
//!   inside a capture root that is itself a private directory of this
//!   user's, and named `profile-<id>` as this module names its profiles. The
//!   name only selects which record to look for; it proves nothing alone;
//! - positive evidence shows this module made it: a retained launch intent
//!   names exactly that directory for the attempt `capture-<id>` (see
//!   [`ScratchEvidence::recorded_captures`]), or this same process created it
//!   and its identity is unchanged since. When this process created a
//!   directory at that path and the one there now has a different identity,
//!   it is kept whatever the journal says;
//! - positive evidence shows no browser uses it: every process of this user
//!   was read and none names the directory, and Chrome's lock inside it does
//!   not name a live browser. These are the readings launch recovery uses
//!   before it releases a profile
//!   ([`crate::launch_recovery::ProfileEvidence::permits_clear`]).
//!
//! Before deleting, it reads the root's and the entry's identity again and
//! keeps the entry if either changed. Everything else is kept: something
//! that is not ours, a symbolic link, an entry that was swapped, one that
//! could not be read, one a browser uses, one with no record, and one whose
//! evidence is incomplete. Whatever is kept stops the next sign-in.

use super::*;

/// The most entries one cleanup examines. The walk reads one entry more, as
/// the witness that more exist, and stops; that entry and anything after it
/// are kept.
pub(super) const MAX_CLEANUP_ENTRIES: usize = 16;

/// The remedy for every entry the checked cleanup keeps. A kept entry may
/// belong to a sign-in window that is still open, so the person is never
/// told to delete it.
pub(super) const PREVIOUS_SIGN_IN_MAY_BE_OPEN: &str =
    "The previous sign-in may still be open. Close its Chrome window before trying again.";

/// What one cleanup run reads and changes, owned so the run can go to the
/// blocking pool.
pub(super) struct Inputs {
    pub(super) fs: Arc<dyn CaptureFs>,
    /// `None` until the launch service published its evidence.
    pub(super) evidence: Option<Arc<dyn ScratchEvidence>>,
    /// Profile directories this process created, with their identity then.
    pub(super) created: Arc<Mutex<BTreeMap<PathBuf, ScratchIdentity>>>,
}

/// Why the checked cleanup left one entry in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Kept {
    /// The capture root could not be read, or is not a private directory
    /// of this user's, so nothing inside it can be checked.
    RootUnproven,
    /// The entry is not shaped like a profile of this module's, or its
    /// identity could not be read.
    NotOurs,
    /// Shaped like one, but no record shows this module made it.
    Unrecorded,
    /// A browser uses the entry, or the evidence that none does is
    /// incomplete.
    MayBeInUse,
    /// The root or the entry changed between the first look and deletion.
    Changed,
    DeletionFailed(io::ErrorKind),
    /// The witness past [`MAX_CLEANUP_ENTRIES`]; the walk stopped there.
    NotExamined,
}

/// What one cleanup kept, at most [`MAX_CLEANUP_ENTRIES`] plus one entries.
/// What it deleted is gone.
#[derive(Debug, Default)]
pub(super) struct CleanupReport {
    pub(super) kept: Vec<(PathBuf, Kept)>,
}

impl CleanupReport {
    /// The `capture_residue_present` detail naming the first kept entry, or
    /// `None` when nothing was kept.
    pub(super) fn refusal(&self) -> Option<Value> {
        let (path, kept) = self.kept.first()?;
        let mut refusal = json!({
            "path": path.display().to_string(),
            "remedy": PREVIOUS_SIGN_IN_MAY_BE_OPEN,
        });
        match kept {
            Kept::RootUnproven => refusal["reason"] = json!("capture_directory_unreadable"),
            Kept::DeletionFailed(kind) => {
                refusal["reason"] = json!(format!("deletion_failed:{kind:?}"));
            }
            Kept::NotOurs
            | Kept::Unrecorded
            | Kept::MayBeInUse
            | Kept::Changed
            | Kept::NotExamined => {}
        }
        Some(refusal)
    }
}

/// An entry that passed the shape checks, waiting for ownership evidence.
struct Candidate {
    path: PathBuf,
    identity: ScratchIdentity,
    attempt: String,
}

/// Run the checked cleanup over `root`. Blocking: it reads the directory and
/// the process table. No lock is held while it reads either.
pub(super) fn checked_cleanup(inputs: &Inputs, root: &Path) -> CleanupReport {
    let fs = inputs.fs.as_ref();
    let mut report = CleanupReport::default();
    let root_identity = match fs.scratch_identity(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return report,
        Ok(identity) if identity.is_private_directory() => identity,
        Ok(_) | Err(_) => {
            report.kept.push((root.to_path_buf(), Kept::RootUnproven));
            return report;
        }
    };
    let Ok(mut entries) = fs.scratch_entries(root, MAX_CLEANUP_ENTRIES + 1) else {
        report.kept.push((root.to_path_buf(), Kept::RootUnproven));
        return report;
    };
    let witness =
        (entries.len() > MAX_CLEANUP_ENTRIES).then(|| entries.remove(MAX_CLEANUP_ENTRIES));

    let mut candidates = Vec::new();
    for path in entries {
        match shaped_like_ours(fs, root, &path) {
            Some((identity, attempt)) => candidates.push(Candidate {
                path,
                identity,
                attempt,
            }),
            None => report.kept.push((path, Kept::NotOurs)),
        }
    }
    // The journal lookup reads memory only, and only when something could
    // be a leftover profile.
    let recorded = match (&inputs.evidence, candidates.is_empty()) {
        (Some(evidence), false) => evidence.recorded_captures(
            &candidates
                .iter()
                .map(|candidate| (candidate.attempt.clone(), candidate.path.clone()))
                .collect(),
        ),
        _ => BTreeSet::new(),
    };
    for candidate in candidates {
        let created_as = inputs
            .created
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&candidate.path)
            .copied();
        let outcome = match created_as {
            // This process created a directory at this path and it is no
            // longer that one: a journal record naming the path cannot
            // vouch for whatever replaced it.
            Some(identity) if identity != candidate.identity => Err(Kept::Changed),
            Some(_) => remove_if_unused(inputs, root, &root_identity, &candidate),
            None if recorded.contains(&candidate.attempt) => {
                remove_if_unused(inputs, root, &root_identity, &candidate)
            }
            None => Err(Kept::Unrecorded),
        };
        match outcome {
            Ok(()) => {
                inputs
                    .created
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&candidate.path);
            }
            Err(kept) => report.kept.push((candidate.path, kept)),
        }
    }
    if let Some(witness) = witness {
        report.kept.push((witness, Kept::NotExamined));
    }
    report
}

/// The entry's identity and the launch attempt id its name points to, when
/// it is a private directory of this user's directly inside `root` with a
/// profile directory name. The name only says which record to look for.
fn shaped_like_ours(
    fs: &dyn CaptureFs,
    root: &Path,
    path: &Path,
) -> Option<(ScratchIdentity, String)> {
    if path.parent() != Some(root) {
        return None;
    }
    let id = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(capture_id_of)?;
    let identity = fs
        .scratch_identity(path)
        .ok()
        .filter(ScratchIdentity::is_private_directory)?;
    Some((identity, format!("capture-{id}")))
}

fn remove_if_unused(
    inputs: &Inputs,
    root: &Path,
    root_identity: &ScratchIdentity,
    candidate: &Candidate,
) -> Result<(), Kept> {
    let fs = inputs.fs.as_ref();
    let path = candidate.path.as_path();
    match inputs
        .evidence
        .as_ref()
        .and_then(|evidence| evidence.profile_use(path))
    {
        Some(evidence) if evidence.permits_clear().is_ok() => {}
        Some(_) | None => return Err(Kept::MayBeInUse),
    }
    // The evidence read the directory by path. Delete only if the root and
    // the entry are still the ones that were checked.
    let unchanged = |checked: &Path, expected: &ScratchIdentity| {
        fs.scratch_identity(checked)
            .is_ok_and(|now| now == *expected)
    };
    if !unchanged(root, root_identity) || !unchanged(path, &candidate.identity) {
        return Err(Kept::Changed);
    }
    match fs.remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Kept::DeletionFailed(error.kind())),
    }
}

/// The capture id in a name spelled as this module names a throwaway
/// profile: `profile-` and three lowercase hexadecimal fields joined by `-`
/// (see [`new_capture_id`]). A matching name proves nothing by itself.
pub(super) fn capture_id_of(name: &str) -> Option<&str> {
    let id = name.strip_prefix("profile-")?;
    let fields: Vec<&str> = id.split('-').collect();
    let shaped = fields.len() == 3
        && fields.iter().all(|field| {
            (1..=32).contains(&field.len())
                && field
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        });
    shaped.then_some(id)
}
