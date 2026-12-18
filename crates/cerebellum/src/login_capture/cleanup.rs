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
//!   names exactly that directory for the attempt `capture-<id>` and carries,
//!   as its profile uuid, the stamp rederived from the root's and the
//!   directory's stable identities as they are now (see [`capture_stamp`]
//!   and [`ScratchEvidence::recorded_captures`]). That holds for a directory
//!   this same process created too: only the call that created a directory
//!   may remove it on the evidence of having created it (see
//!   [`CaptureModule::remove_created`]). When this process created a
//!   directory at that path and the one there now has a different identity,
//!   it is kept whatever the journal says. An intent without a stamp,
//!   written before stamps existed, vouches for nothing;
//! - positive evidence shows no browser uses it: every process of this user
//!   was read and none names the directory, and Chrome's lock inside it does
//!   not name a live browser. These are the readings launch recovery uses
//!   before it releases a profile
//!   ([`crate::launch_recovery::ProfileEvidence::permits_clear`]). They are
//!   read twice: before the removal starts, and again by its gate right
//!   before the first thing it destroys (see [`RemovalGate`]).
//!
//! The removal itself goes through descriptors held on the root and on the
//! directory, and checks both identities again after the first evidence was
//! read (see [`CaptureFs::remove_profile`]). Everything else is kept:
//! something that is not ours, a symbolic link, an entry that was swapped,
//! one that could not be read, one a browser uses, one with no record, and
//! one whose evidence is incomplete. Whatever is kept stops the next sign-in.

use std::ffi::OsString;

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
    /// Profile directories this process created, with their identities
    /// read from held descriptors right after creation. In a cleanup they
    /// only veto: a directory at one of these paths with another identity
    /// is kept.
    pub(super) created: Arc<Mutex<BTreeMap<PathBuf, ProfileIdentity>>>,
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
    name: OsString,
    attempt: String,
    /// Read from descriptors held on the root and on the entry.
    identity: ProfileIdentity,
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
        match shaped_like_ours(fs, root, &root_identity, &path) {
            Ok(candidate) => candidates.push(candidate),
            Err(kept) => report.kept.push((path, kept)),
        }
    }
    let created = inputs
        .created
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    // Every directory, whether or not this process created it, is vouched
    // for only by a retained intent whose profile uuid is the stamp
    // rederived from the directory as it is now. The lookup reads memory
    // only, and only when there is something to look up.
    let lookups: BTreeMap<String, CaptureCandidate> = candidates
        .iter()
        .filter_map(|candidate| {
            let (root, directory) = candidate.identity.stable?;
            Some((
                candidate.attempt.clone(),
                CaptureCandidate {
                    directory: candidate.path.clone(),
                    stamp: capture_stamp(&candidate.attempt, &candidate.path, &root, &directory),
                },
            ))
        })
        .collect();
    let recorded = match (&inputs.evidence, lookups.is_empty()) {
        (Some(evidence), false) => evidence.recorded_captures(&lookups),
        _ => BTreeSet::new(),
    };
    for candidate in candidates {
        let outcome = match created.get(&candidate.path) {
            // This process created a directory at this path and it is no
            // longer that one: a journal record naming the path cannot
            // vouch for whatever replaced it.
            Some(made) if !same_directory(made, &candidate.identity) => Err(Kept::Changed),
            // Having created it is not enough on its own: only the call
            // that created a directory may dispose of it on that evidence
            // alone (see `CaptureModule::remove_created`).
            _ if recorded.contains(&candidate.attempt) => {
                remove_if_unused(inputs, root, &candidate)
            }
            _ => Err(Kept::Unrecorded),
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

/// Whether the root and the directory are the ones this process created:
/// the complete identities read at creation, stable ones included. A stable
/// identity known at creation that cannot be read now is a mismatch.
fn same_directory(made: &ProfileIdentity, now: &ProfileIdentity) -> bool {
    made == now
}

/// The entry as a candidate, when it is a private directory of this user's
/// directly inside the root that was checked, with a profile directory
/// name. The name only says which record to look for.
fn shaped_like_ours(
    fs: &dyn CaptureFs,
    root: &Path,
    root_identity: &ScratchIdentity,
    path: &Path,
) -> Result<Candidate, Kept> {
    if path.parent() != Some(root) {
        return Err(Kept::NotOurs);
    }
    let name = path.file_name().ok_or(Kept::NotOurs)?;
    let id = name.to_str().and_then(capture_id_of).ok_or(Kept::NotOurs)?;
    let identity = fs.profile_identity(root, name).map_err(|_| Kept::NotOurs)?;
    if identity.root != *root_identity {
        return Err(Kept::Changed);
    }
    if !identity.directory.is_private_directory() {
        return Err(Kept::NotOurs);
    }
    Ok(Candidate {
        path: path.to_path_buf(),
        name: name.to_os_string(),
        attempt: format!("capture-{id}"),
        identity,
    })
}

/// Remove a recorded candidate when no browser uses it. The evidence is read
/// twice: once here, and again by the removal's gate right before the first
/// thing it destroys, after it has checked both identities and listed what
/// it removes first. Either reading short of proof keeps the whole tree.
fn remove_if_unused(inputs: &Inputs, root: &Path, candidate: &Candidate) -> Result<(), Kept> {
    let Some(evidence) = inputs.evidence.as_deref() else {
        return Err(Kept::MayBeInUse);
    };
    if !proves_unused(evidence, &candidate.path) {
        return Err(Kept::MayBeInUse);
    }
    let mut gate = RemovalGate::new(|| proves_unused(evidence, &candidate.path));
    // The evidence read the directory by path; the removal checks again,
    // through held descriptors, that the root and the directory are still
    // the ones identified before it.
    match inputs
        .fs
        .remove_profile(root, &candidate.name, &candidate.identity, &mut gate)
    {
        Ok(()) => Ok(()),
        Err(error) if profile_may_be_in_use(&error) => Err(Kept::MayBeInUse),
        Err(error) if identity_changed(&error) => Err(Kept::Changed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Kept::DeletionFailed(error.kind())),
    }
}

/// Whether every process and Chrome's lock were read and none uses
/// `directory`.
fn proves_unused(evidence: &dyn ScratchEvidence, directory: &Path) -> bool {
    evidence
        .profile_use(directory)
        .is_some_and(|evidence| evidence.permits_clear().is_ok())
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
