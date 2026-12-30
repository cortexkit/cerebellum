use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use cerebellum_core::format_floor::{read_floors, DurableFormat, FormatFloor};
use serde::{Deserialize, Serialize};

use super::{AddError, Effect, Error, Rule, State, FIRST_VERSION, FORMAT};
use cerebellum_core::file_replace::{replace_atomically, sync_directory, ReplaceError};

#[derive(Default)]
pub(super) enum Storage {
    #[default]
    Memory,
    Filesystem {
        path: PathBuf,
        floor: FormatFloor,
        /// Set when a rules file is found unreadable or invalid, or the last
        /// check before a Send finds an unfinished edit. That file can be
        /// deleted afterwards, and the one that remains then looks healthy
        /// although the other may have been stricter. Sends stay refused until
        /// a recovery has rewritten the rules durably and read them back.
        must_rewrite: AtomicBool,
        /// What the next save writes: the highest version that was found or asked
        /// for, so the file never goes back to a lower one.
        version: AtomicU64,
    },
    Unavailable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document<R> {
    version: u64,
    rules: R,
}

enum Snapshot {
    Primary(Vec<Rule>, bool),
    Pending { rows: Vec<Rule>, armed: bool },
}

/// A backup can restore the two files from different moments. Keep only
/// identical Allows in both, but honor a Block from either. An id names one
/// immutable rule; disagreement about its contents is not recoverable here.
fn stricter(mut rows: Vec<Rule>, other: &[Rule]) -> Result<Vec<Rule>, Error> {
    let mut remaining: HashMap<_, _> = other.iter().map(|r| (&r.rule_id, r)).collect();
    for row in &rows {
        if remaining.get(&row.rule_id).is_some_and(|r| *r != row) {
            return Err(Error::Unavailable);
        }
    }
    rows.retain(|row| remaining.remove(&row.rule_id).is_some() || row.effect == Effect::Block);
    rows.extend(
        other
            .iter()
            .filter(|row| row.effect == Effect::Block && remaining.contains_key(&row.rule_id))
            .cloned(),
    );
    Ok(rows)
}

impl Storage {
    pub(super) fn governing(path: PathBuf) -> Self {
        let floor = FormatFloor::governing(&path);
        if floor.path().is_none() {
            return Self::Unavailable;
        }
        Self::at(path, floor)
    }

    pub(super) fn at(path: PathBuf, floor: FormatFloor) -> Self {
        Self::Filesystem {
            path,
            floor,
            must_rewrite: AtomicBool::new(false),
            version: AtomicU64::new(FIRST_VERSION),
        }
    }

    pub(super) fn must_rewrite(&self) -> bool {
        matches!(self, Self::Filesystem { must_rewrite, .. } if must_rewrite.load(Ordering::Acquire))
    }

    /// Remember this in the store itself: a read before a Send can finish after
    /// its caller gave up, when nobody is left to act on its result.
    fn require_rewrite(&self) {
        if let Self::Filesystem { must_rewrite, .. } = self {
            must_rewrite.store(true, Ordering::Release);
        }
    }

    fn read_rules(&self, path: &Path) -> Result<Option<Vec<Rule>>, Error> {
        let found = read_document(path).inspect_err(|_| self.require_rewrite())?;
        let Some(document) = found else {
            return Ok(None);
        };
        if let Self::Filesystem { version, .. } = self {
            version.fetch_max(document.version, Ordering::AcqRel);
        }
        Ok(Some(document.rules))
    }

    /// Give the file the version that only builds with a "Don't allow" for several
    /// computers read. It's made if there is none. Later calls change nothing.
    ///
    /// A file that can't be read is left alone: no build sends an email then, an
    /// older one just as little as this one.
    pub(super) fn keep_older_versions_out(&self, state: &mut State) -> Result<(), Error> {
        let Self::Filesystem { path, version, .. } = self else {
            return Ok(());
        };
        let Ok((rows, present)) = self.load(state, || true) else {
            return Ok(());
        };
        if read_document(path)?.is_some_and(|saved| saved.version == FORMAT.version) {
            return Ok(());
        }
        version.fetch_max(FORMAT.version, Ordering::AcqRel);
        self.write(state, rows.clone(), rows, present)
            .map_err(AddError::ordinary)
    }

    /// Whether a "Don't allow" for several computers was ever saved on this computer, as the
    /// version of the file says. It stays when the "Don't allow" is gone.
    pub(super) fn a_shared_deny_was_there(&self) -> bool {
        let Self::Filesystem { path, .. } = self else {
            return false;
        };
        [path.clone(), pending_path(path)].iter().any(|path| {
            let saved = read_document(path).ok().flatten();
            saved.is_some_and(|saved| saved.version == FORMAT.version)
        })
    }

    /// Recover only while the caller owns the store lock. A stopped edit can
    /// inspect the files but must not write, even to repair an earlier edit.
    pub(super) fn load(
        &self,
        state: &mut State,
        request_live: impl FnOnce() -> bool,
    ) -> Result<(Vec<Rule>, bool), Error> {
        let snapshot = self.snapshot(state);
        if !request_live() {
            return Err(Error::Stopped);
        }
        match snapshot? {
            Snapshot::Primary(rows, present) => Ok((rows, present)),
            Snapshot::Pending { rows, armed } => {
                let Self::Filesystem {
                    path,
                    must_rewrite,
                    version,
                    ..
                } = self
                else {
                    unreachable!("pending rules are only stored on disk");
                };
                state.recovery = Some(rows);
                let rows = restore(
                    path,
                    version.load(Ordering::Acquire),
                    armed,
                    &mut state.recovery,
                )?;
                must_rewrite.store(false, Ordering::Release);
                Ok((rows, true))
            }
        }
    }

    fn snapshot(&self, state: &State) -> Result<Snapshot, Error> {
        if let Self::Filesystem { path, .. } = self {
            let pending = self.read_rules(&pending_path(path))?;
            if pending.is_some() || state.recovery.is_some() || self.must_rewrite() {
                let (primary, present) = self.read_primary(&state.memory)?;
                if !present {
                    return Err(Error::Unavailable);
                }
                let mut rows = match &pending {
                    Some(rows) => stricter(rows.clone(), &primary)?,
                    None => primary,
                };
                if let Some(fenced) = &state.recovery {
                    rows = stricter(rows, fenced)?;
                }
                let armed = pending.as_ref() == Some(&rows);
                return Ok(Snapshot::Pending { rows, armed });
            }
        }
        let (rows, present) = self.read_primary(&state.memory)?;
        Ok(Snapshot::Primary(rows, present))
    }

    /// Before starting this read, the caller checks the in-memory recovery
    /// state under the store lock. After a deadline this worker may outlive
    /// that lock, so it must never change either file.
    pub(super) fn read_for_issue(&self, memory: &[Rule]) -> Result<Vec<Rule>, Error> {
        if let Self::Filesystem { path, .. } = self {
            if !matches!(has_file(&pending_path(path)), Ok(false)) {
                self.require_rewrite();
                return Err(Error::Unavailable);
            }
        }
        self.read_primary(memory).map(|(rows, _)| rows)
    }

    fn read_primary(&self, memory: &[Rule]) -> Result<(Vec<Rule>, bool), Error> {
        let (path, floor) = match self {
            Self::Memory => return Ok((memory.to_vec(), true)),
            Self::Unavailable => return Err(Error::Unavailable),
            Self::Filesystem { path, floor, .. } => (path, floor),
        };
        if let Some(rows) = self.read_rules(path)? {
            return Ok((rows, true));
        }
        let floor = floor.path().ok_or(Error::Unavailable)?;
        let floors = read_floors(floor).map_err(|_| Error::Unavailable)?;
        if floors.contains_key(FORMAT.name) {
            return Err(Error::Unavailable);
        }
        Ok((Vec::new(), false))
    }

    pub(super) fn write(
        &self,
        state: &mut State,
        safe: Vec<Rule>,
        rules: Vec<Rule>,
        present: bool,
    ) -> Result<(), AddError> {
        let (path, floor, version) = match self {
            Self::Memory => {
                state.memory = rules;
                return Ok(());
            }
            Self::Unavailable => return Err(Error::Unavailable.into()),
            Self::Filesystem {
                path,
                floor,
                version,
                ..
            } => (path, floor, version.load(Ordering::Acquire)),
        };
        crate::permission_files::check(path).map_err(|_| Error::Unavailable)?;
        crate::permission_files::check(&pending_path(path)).map_err(|_| Error::Unavailable)?;
        if !present {
            // Until the empty store is durable, a missing file still means
            // fresh state. After the floor is raised it means data was lost.
            publish(path, version, &[], Boundary::Initialize).map_err(|_| Error::Unavailable)?;
        }
        // To the version of this save, not to the highest one that this build reads:
        // a version 1 file must stay open to older builds.
        floor
            .raise(DurableFormat::new(FORMAT.name, version))
            .map_err(|_| Error::Unavailable)?;
        let pending = pending_path(path);
        let installed = publish(&pending, version, &safe, Boundary::Pending);
        if matches!(installed, Err(ReplaceError::BeforeRename(_))) {
            return Err(Error::Unavailable.into());
        }
        if installed.is_ok()
            && publish(path, version, &rules, Boundary::Final).is_ok()
            && clear_pending(&pending, Boundary::Cleanup).is_ok()
        {
            return Ok(());
        }

        state.recovery = Some(safe);
        // Keep the recovery rows in memory if anything prevents durable
        // recovery; a failed cleanup may have removed the pending file.
        let _ = self.load(state, || true);
        Err(AddError::SaveUnconfirmed)
    }

    /// Whether a save can be expected to work, without writing anything. Used
    /// before the person is offered to save a rule; a save can still fail.
    pub(super) fn writable(&self) -> bool {
        match self {
            Self::Memory => true,
            Self::Unavailable => false,
            Self::Filesystem { path, floor, .. } => {
                crate::permission_files::check(path).is_ok()
                    && crate::permission_files::check(&pending_path(path)).is_ok()
                    && floor.path().is_some_and(|floor| read_floors(floor).is_ok())
                    // The first save creates the folder.
                    && path
                        .ancestors()
                        .skip(1)
                        .find(|folder| folder.exists())
                        .is_some_and(may_create_files)
            }
        }
    }

    pub(super) fn sync_present_store(&self) -> Result<(), Error> {
        match self {
            Self::Filesystem { path, .. } if cfg!(unix) => {
                sync_parent(path, Boundary::ConfirmAbsent).map_err(|_| Error::Unavailable)
            }
            Self::Memory | Self::Filesystem { .. } => Ok(()),
            Self::Unavailable => Err(Error::Unavailable),
        }
    }
}

#[cfg(unix)]
fn may_create_files(directory: &Path) -> bool {
    use rustix::fs::{access, Access};
    access(directory, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

/// Mail runs only on macOS. Elsewhere a save finds out.
#[cfg(not(unix))]
fn may_create_files(directory: &Path) -> bool {
    directory.is_dir()
}

fn pending_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".pending");
    name.into()
}

fn has_file(path: &Path) -> Result<bool, Error> {
    match crate::permission_files::open(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Error::Unavailable),
    }
}

fn read_document(path: &Path) -> Result<Option<Document<Vec<Rule>>>, Error> {
    let bytes = match crate::permission_files::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Unavailable),
    };
    let document: Document<Vec<Rule>> =
        serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
    let mut ids = HashSet::new();
    if !(FIRST_VERSION..=FORMAT.version).contains(&document.version)
        || !document
            .rules
            .iter()
            .all(|row| row.valid() && ids.insert(&row.rule_id))
    {
        return Err(Error::Unavailable);
    }
    Ok(Some(document))
}

fn restore(
    path: &Path,
    version: u64,
    pending_matches: bool,
    fence: &mut Option<Vec<Rule>>,
) -> Result<Vec<Rule>, Error> {
    let safe = fence.as_deref().expect("fenced safe rules");
    let pending = pending_path(path);
    // An uncertain unlink can leave the pending name absent. Try to put it
    // back to protect another restart, but attempt to restore the primary
    // even if that write fails.
    let armed = if pending_matches {
        Ok(())
    } else {
        publish(&pending, version, safe, Boundary::Rearm)
    };
    let restored = publish(path, version, safe, Boundary::Recovery);
    armed.and(restored).map_err(|_| Error::Unavailable)?;
    if read_document(path)?.is_none_or(|saved| saved.rules != safe) {
        return Err(Error::Unavailable);
    }
    clear_pending(&pending, Boundary::RecoveryCleanup).map_err(|_| Error::Unavailable)?;
    Ok(fence.take().expect("restored safe rules"))
}

fn publish(
    path: &Path,
    version: u64,
    rules: &[Rule],
    boundary: Boundary,
) -> Result<(), ReplaceError> {
    crate::permission_files::check(path).map_err(ReplaceError::BeforeRename)?;
    check_fault(path, boundary, Stage::Before).map_err(ReplaceError::BeforeRename)?;
    let bytes = serde_json::to_vec_pretty(&Document { version, rules })
        .map_err(|error| ReplaceError::BeforeRename(error.into()))?;
    replace_atomically(path, &bytes, |_| sync_parent(path, boundary))
}

fn clear_pending(path: &Path, boundary: Boundary) -> io::Result<()> {
    crate::permission_files::check(path)?;
    check_fault(path, boundary, Stage::Before)?;
    #[cfg(not(windows))]
    fs::remove_file(path)?;
    #[cfg(windows)]
    {
        // Windows cannot flush the directory. Move the live name away with
        // write-through; deleting the retired private file is only tidying up.
        let name = super::random_id(".email-rules-retired-")
            .map_err(|_| io::Error::other("no retirement name"))?;
        let retired = path.with_file_name(name);
        cerebellum_windows::profile_fs::rename_write_through(path, &retired, false)?;
        let _ = fs::remove_file(retired);
    }
    sync_parent(path, boundary)
}

fn sync_parent(path: &Path, boundary: Boundary) -> io::Result<()> {
    check_fault(path, boundary, Stage::Sync)?;
    #[cfg(all(any(test, permission_fixtures), unix))]
    if FAIL_NEXT_DIRECTORY_SYNC.with(|target| {
        let mut target = target.borrow_mut();
        target.as_deref() == Some(path) && target.take().is_some()
    }) {
        return Err(io::Error::other("injected Mail directory sync failure"));
    }
    sync_directory(path.parent().expect("Mail rules directory"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Boundary {
    Initialize,
    Pending,
    Final,
    Cleanup,
    Rearm,
    Recovery,
    RecoveryCleanup,
    ConfirmAbsent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Before,
    Sync,
}

fn check_fault(_path: &Path, _boundary: Boundary, _stage: Stage) -> io::Result<()> {
    #[cfg(any(test, permission_fixtures))]
    if FAULTS.with_borrow_mut(|faults| {
        let Some(index) = faults.iter().position(|(path, boundary, stage)| {
            path == _path && *boundary == _boundary && *stage == _stage
        }) else {
            return false;
        };
        faults.swap_remove(index);
        true
    }) {
        return Err(io::Error::other("injected Mail storage fault"));
    }
    Ok(())
}

#[cfg(any(test, permission_fixtures))]
thread_local! {
    static FAULTS: std::cell::RefCell<Vec<(PathBuf, Boundary, Stage)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(super) fn fail(path: &Path, boundary: Boundary, stage: Stage) {
    FAULTS.with_borrow_mut(|faults| faults.push((path.to_owned(), boundary, stage)));
}

#[cfg(all(any(test, permission_fixtures), unix))]
thread_local! {
    static FAIL_NEXT_DIRECTORY_SYNC: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(any(test, permission_fixtures), unix))]
pub fn fail_next_directory_sync(path: &Path) {
    FAIL_NEXT_DIRECTORY_SYNC.with(|target| target.replace(Some(path.to_owned())));
}
