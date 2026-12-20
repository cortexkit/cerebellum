use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cerebellum_core::format_floor::{read_floors, FormatFloor};
use serde::{Deserialize, Serialize};

use super::{AddError, Error, Rule, State, FORMAT};
use crate::private_content::{replace_atomically, sync_directory, ReplaceError};

pub(super) enum Storage {
    Memory,
    Filesystem { path: PathBuf, floor: FormatFloor },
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
    Pending { rows: Vec<Rule>, present: bool },
}

impl Storage {
    pub(super) fn governing(path: PathBuf) -> Self {
        let floor = FormatFloor::governing(&path);
        if floor.path().is_none() {
            return Self::Unavailable;
        }
        Self::Filesystem { path, floor }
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
            Snapshot::Pending { rows, present } => {
                let Self::Filesystem { path, .. } = self else {
                    unreachable!("pending rules are only stored on disk");
                };
                state.recovery = Some(rows);
                restore(path, present, &mut state.recovery).map(|rows| (rows, true))
            }
        }
    }

    fn snapshot(&self, state: &State) -> Result<Snapshot, Error> {
        if let Self::Filesystem { path, .. } = self {
            let pending = read_document(&pending_path(path))?;
            if let Some(rows) = &state.recovery {
                if pending.as_ref().is_some_and(|pending| pending != rows) {
                    return Err(Error::Unavailable);
                }
                return Ok(Snapshot::Pending {
                    rows: rows.clone(),
                    present: pending.is_some(),
                });
            }
            if let Some(rows) = pending {
                return Ok(Snapshot::Pending {
                    rows,
                    present: true,
                });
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
            if has_file(&pending_path(path))? {
                return Err(Error::Unavailable);
            }
        }
        self.read_primary(memory).map(|(rows, _)| rows)
    }

    fn read_primary(&self, memory: &[Rule]) -> Result<(Vec<Rule>, bool), Error> {
        let (path, floor) = match self {
            Self::Memory => return Ok((memory.to_vec(), true)),
            Self::Unavailable => return Err(Error::Unavailable),
            Self::Filesystem { path, floor } => (path, floor),
        };
        if let Some(rows) = read_document(path)? {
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
        let (path, floor) = match self {
            Self::Memory => {
                state.memory = rules;
                return Ok(());
            }
            Self::Unavailable => return Err(Error::Unavailable.into()),
            Self::Filesystem { path, floor } => (path, floor),
        };
        if !present {
            // Until the empty store is durable, a missing file still means
            // fresh state. After the floor is raised it means data was lost.
            publish(path, &[], Boundary::Initialize).map_err(|_| Error::Unavailable)?;
        }
        floor.raise(FORMAT).map_err(|_| Error::Unavailable)?;
        let pending = pending_path(path);
        let installed = publish(&pending, &safe, Boundary::Pending);
        if matches!(installed, Err(ReplaceError::BeforeRename(_))) {
            return Err(Error::Unavailable.into());
        }
        if installed.is_ok()
            && publish(path, &rules, Boundary::Final).is_ok()
            && clear_pending(&pending, Boundary::Cleanup).is_ok()
        {
            return Ok(());
        }

        state.recovery = Some(safe);
        // Keep the recovery rows in memory if anything prevents durable
        // recovery; a failed cleanup may have removed the pending file.
        if let Ok(Snapshot::Pending { present, .. }) = self.snapshot(state) {
            let _ = restore(path, present, &mut state.recovery);
        }
        Err(AddError::SaveUnconfirmed)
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

fn pending_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".pending");
    name.into()
}

fn has_file(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(Error::Unavailable),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Error::Unavailable),
    }
}

fn read_document(path: &Path) -> Result<Option<Vec<Rule>>, Error> {
    if !has_file(path)? {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|_| Error::Unavailable)?;
    let document: Document<Vec<Rule>> =
        serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
    let mut ids = HashSet::new();
    if document.version != FORMAT.version
        || !document
            .rules
            .iter()
            .all(|row| row.valid() && ids.insert(&row.rule_id))
    {
        return Err(Error::Unavailable);
    }
    Ok(Some(document.rules))
}

fn restore(
    path: &Path,
    pending_present: bool,
    fence: &mut Option<Vec<Rule>>,
) -> Result<Vec<Rule>, Error> {
    let safe = fence.as_deref().expect("fenced safe rules");
    let pending = pending_path(path);
    // An uncertain unlink can leave the pending name absent. Try to put it
    // back to protect another restart, but attempt to restore the primary
    // even if that write fails.
    let armed = if pending_present {
        Ok(())
    } else {
        publish(&pending, safe, Boundary::Rearm)
    };
    let restored = publish(path, safe, Boundary::Recovery);
    armed.and(restored).map_err(|_| Error::Unavailable)?;
    clear_pending(&pending, Boundary::RecoveryCleanup).map_err(|_| Error::Unavailable)?;
    Ok(fence.take().expect("restored safe rules"))
}

fn publish(path: &Path, rules: &[Rule], boundary: Boundary) -> Result<(), ReplaceError> {
    check_fault(path, boundary, Stage::Before).map_err(ReplaceError::BeforeRename)?;
    let bytes = serde_json::to_vec_pretty(&Document {
        version: FORMAT.version,
        rules,
    })
    .map_err(|error| ReplaceError::BeforeRename(error.into()))?;
    replace_atomically(path, &bytes, |_| sync_parent(path, boundary))
}

fn clear_pending(path: &Path, boundary: Boundary) -> io::Result<()> {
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
    #[cfg(all(test, unix))]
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
    #[cfg(test)]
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

#[cfg(test)]
thread_local! {
    static FAULTS: std::cell::RefCell<Vec<(PathBuf, Boundary, Stage)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(super) fn fail(path: &Path, boundary: Boundary, stage: Stage) {
    FAULTS.with_borrow_mut(|faults| faults.push((path.to_owned(), boundary, stage)));
}

#[cfg(all(test, unix))]
thread_local! {
    static FAIL_NEXT_DIRECTORY_SYNC: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, unix))]
pub(crate) fn fail_next_directory_sync(path: &Path) {
    FAIL_NEXT_DIRECTORY_SYNC.with(|target| target.replace(Some(path.to_owned())));
}
