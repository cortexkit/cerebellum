use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cerebellum_core::format_floor::{DurableFormat, FormatFloor};

use super::{
    lock, store_version, AgentGrantStoreError, AgentGrantStoreState, AGENT_GRANT_STORE_FILE,
    AGENT_GRANT_STORE_FORMAT,
};

mod pending;
use pending::{PendingMarker, PendingStatus};

/// `None` means never migrated; a present empty state means migration completed.
pub trait AgentGrantStorage: Send + Sync {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError>;
    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError>;

    #[doc(hidden)]
    fn save_with_recovery(
        &self,
        state: &AgentGrantStoreState,
        _direction: GrantWriteDirection,
    ) -> Result<(), GrantWriteFailure> {
        self.save(state).map_err(GrantWriteFailure::NotReplaced)
    }

    #[doc(hidden)]
    fn retry_recovery(&self) -> Result<(), AgentGrantStoreError> {
        Ok(())
    }

    #[doc(hidden)]
    fn retry_cleanup(&self) -> Result<(), AgentGrantStoreError> {
        Ok(())
    }

    #[doc(hidden)]
    fn pending_health(&self) -> Option<PendingGrantHealth> {
        None
    }
}

#[doc(hidden)]
pub enum PendingGrantHealth {
    RecoveryRequired,
    ConfirmedWideningCleanup,
}

#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GrantWriteDirection {
    Narrowing,
    Widening,
}

#[doc(hidden)]
pub enum GrantWriteFailure {
    NotReplaced(AgentGrantStoreError),
    Reconciled(AgentGrantStoreError),
    Fenced {
        original: AgentGrantStoreError,
        recovery: AgentGrantStoreError,
    },
}

impl GrantWriteFailure {
    fn original(self) -> AgentGrantStoreError {
        match self {
            Self::NotReplaced(error)
            | Self::Reconciled(error)
            | Self::Fenced {
                original: error, ..
            } => error,
        }
    }
}

#[derive(Default, Clone)]
pub struct InMemoryAgentGrantStorage {
    state: Arc<Mutex<Option<AgentGrantStoreState>>>,
}

impl AgentGrantStorage for InMemoryAgentGrantStorage {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        Ok(lock(&self.state).clone())
    }
    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        state.check()?;
        *lock(&self.state) = Some(state.clone());
        Ok(())
    }
}

pub struct FilesystemAgentGrantStorage {
    path: PathBuf,
    floor: FormatFloor,
    pending: Mutex<PendingStatus>,
}
static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(1);

impl FilesystemAgentGrantStorage {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let floor = FormatFloor::governing(&path);
        Self {
            path,
            floor,
            pending: Mutex::default(),
        }
    }
    pub fn with_format_floor(mut self, floor: FormatFloor) -> Self {
        self.floor = floor;
        self
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn production() -> Result<Self, AgentGrantStoreError> {
        cerebellum_core::journal::journal_data_path(AGENT_GRANT_STORE_FILE)
            .map(Self::new)
            .map_err(|error| AgentGrantStoreError::Unreadable {
                detail: format!("{error:?}"),
            })
    }

    /// Decode an existing store snapshot without opening or changing its file.
    pub fn decode_snapshot(bytes: &[u8]) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
        decode_state(bytes)
    }
}

impl AgentGrantStorage for FilesystemAgentGrantStorage {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        let mut status = lock(&self.pending);
        match PendingMarker::load(&self.marker_path()) {
            Ok(Some(marker)) => self.reconcile(&marker, &mut status)?,
            Ok(None) => {}
            Err(error) => {
                *status = PendingStatus::NeedsRecovery;
                return Err(error);
            }
        }
        read_optional(&self.path)
            .map_err(unreadable)?
            .as_deref()
            .map(decode_state)
            .transpose()
    }

    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        self.save_with_recovery(state, GrantWriteDirection::Widening)
            .map_err(GrantWriteFailure::original)
    }

    fn save_with_recovery(
        &self,
        state: &AgentGrantStoreState,
        direction: GrantWriteDirection,
    ) -> Result<(), GrantWriteFailure> {
        let mut status = lock(&self.pending);
        crate::permission_files::check(&self.path)
            .map_err(write_failed)
            .and_then(|()| self.clear_pending(&mut status))
            .and_then(|()| self.prepare_write(state, direction))
            .map_err(GrantWriteFailure::NotReplaced)
            .and_then(|marker| self.replace_grants(&marker, &mut status))
    }

    fn retry_recovery(&self) -> Result<(), AgentGrantStoreError> {
        self.clear_pending(&mut lock(&self.pending))
    }

    fn retry_cleanup(&self) -> Result<(), AgentGrantStoreError> {
        self.clear_pending_cleanup(&mut lock(&self.pending))
    }

    fn pending_health(&self) -> Option<PendingGrantHealth> {
        match *lock(&self.pending) {
            PendingStatus::NeedsRecovery => Some(PendingGrantHealth::RecoveryRequired),
            PendingStatus::NeedsCleanup {
                confirmed_widening: true,
            } => Some(PendingGrantHealth::ConfirmedWideningCleanup),
            _ => None,
        }
    }
}

impl FilesystemAgentGrantStorage {
    fn prepare_write(
        &self,
        state: &AgentGrantStoreState,
        direction: GrantWriteDirection,
    ) -> Result<PendingMarker, AgentGrantStoreError> {
        state.check()?;
        let before = read_optional(&self.path).map_err(write_failed)?;
        let floor_directory = self
            .floor
            .path()
            .filter(|path| !path.is_file())
            .map(directory_of);
        if let Some(directory) = floor_directory {
            establish_directory(directory).map_err(write_failed)?;
        }
        // Staging must know this format is present before any grant bytes are
        // written; a failed floor raise must leave even the temp file absent.
        // Raise it to the version of this image, not the highest one this build
        // reads: a version 1 file must stay open to older builds. If the
        // process stops before a version 2 image is installed, the floor says 2
        // beside a version 1 file, which only keeps older builds out early. The
        // other order could let one stage over a file it can't read.
        self.floor
            .raise(DurableFormat::new(
                AGENT_GRANT_STORE_FORMAT.name,
                state.version,
            ))
            .map_err(write_failed)?;
        let directory = directory_of(&self.path);
        if before.is_none() && floor_directory != Some(directory) {
            establish_directory(directory).map_err(write_failed)?;
        }
        let after = serde_json::to_vec_pretty(state).map_err(write_failed)?;
        Ok(PendingMarker::new(direction, before, after))
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match crate::permission_files::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn unreadable(error: io::Error) -> AgentGrantStoreError {
    AgentGrantStoreError::Unreadable {
        detail: error.to_string(),
    }
}

fn write_failed(error: impl std::fmt::Display) -> AgentGrantStoreError {
    AgentGrantStoreError::WriteFailed {
        detail: error.to_string(),
    }
}

fn decode_state(bytes: &[u8]) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| AgentGrantStoreError::Corrupt {
            detail: error.to_string(),
        })?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| AgentGrantStoreError::Corrupt {
            detail: "missing unsigned version".into(),
        })?;
    if !store_version::readable(version) {
        return Err(AgentGrantStoreError::UnknownVersion { found: version });
    }
    let state: AgentGrantStoreState =
        serde_json::from_value(value).map_err(|error| AgentGrantStoreError::Corrupt {
            detail: error.to_string(),
        })?;
    state.check()?;
    Ok(state)
}

pub(crate) fn save_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    save_private_atomic_with(path, |_| Ok(bytes.to_vec()))
}

/// Like [`save_private_atomic`], for a content that depends on the file itself. `content`
/// gets the new file, which is still empty. It only gets another name afterwards.
pub(crate) fn save_private_atomic_with(
    path: &Path,
    content: impl FnOnce(&fs::File) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    crate::permission_files::check(path)?;
    cerebellum_core::private_fs::create_dir_all_durable(directory_of(path))?;
    atomic_replace_with(path, content, FaultPoint::Other).map_err(|failure| failure.error)
}

fn directory_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn temporary_path(directory: &Path) -> PathBuf {
    directory.join(format!(
        ".agent-grants.{}.{}.tmp",
        std::process::id(),
        TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(not(windows))]
fn establish_directory(directory: &Path) -> io::Result<()> {
    check_fault(FaultPoint::FirstDirectory)?;
    cerebellum_core::private_fs::create_dir_all_durable(directory)
}

#[cfg(windows)]
fn establish_directory(directory: &Path) -> io::Result<()> {
    if directory.is_dir() {
        return Ok(());
    }
    let parent = directory_of(directory);
    establish_directory(parent)?;
    let temporary = temporary_path(parent);
    cerebellum_core::private_fs::create_dir(&temporary)?;
    let moved = cerebellum_windows::profile_fs::rename_write_through(&temporary, directory, false);
    if moved.is_err() {
        let _ = fs::remove_dir(&temporary);
    }
    moved
}

struct AtomicWriteFailure {
    error: io::Error,
    replaced: bool,
}

fn atomic_replace(path: &Path, bytes: &[u8], point: FaultPoint) -> Result<(), AtomicWriteFailure> {
    atomic_replace_with(path, |_| Ok(bytes.to_vec()), point)
}

fn atomic_replace_with(
    path: &Path,
    content: impl FnOnce(&fs::File) -> io::Result<Vec<u8>>,
    point: FaultPoint,
) -> Result<(), AtomicWriteFailure> {
    crate::permission_files::check(path).map_err(|error| AtomicWriteFailure {
        error,
        replaced: false,
    })?;
    let directory = directory_of(path);
    let temporary = temporary_path(directory);
    let mut replaced = false;
    let written = (|| {
        let mut file = cerebellum_core::private_fs::create_new_file(&temporary)?;
        let bytes = content(&file)?;
        file.write_all(&bytes)?;
        if point == FaultPoint::Marker {
            check_fault(FaultPoint::MarkerFileSync)?;
        }
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        {
            // Write-through has no separate directory sync. If the combined
            // operation fails, conservatively let recovery inspect the result.
            replaced = true;
            cerebellum_windows::profile_fs::rename_write_through(&temporary, path, true)?;
        }
        #[cfg(not(windows))]
        {
            fs::rename(&temporary, path)?;
            replaced = true;
        }
        sync_directory(directory, point)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written.map_err(|error| AtomicWriteFailure { error, replaced })
}

fn sync_directory(_directory: &Path, point: FaultPoint) -> io::Result<()> {
    check_fault(point)?;
    #[cfg(not(windows))]
    return cerebellum_core::private_fs::sync_directory(_directory);
    #[cfg(windows)]
    Ok(())
}

fn remove_durable(path: &Path, sync_point: FaultPoint) -> io::Result<()> {
    crate::permission_files::check(path)?;
    let directory = directory_of(path);
    #[cfg(not(windows))]
    let removed = fs::remove_file(path);
    #[cfg(windows)]
    let removed = {
        // Move the live name away with write-through. Recovery depends on
        // that name disappearing, not on deletion of the private scratch file.
        let retired = temporary_path(directory);
        let moved = cerebellum_windows::profile_fs::rename_write_through(path, &retired, true);
        if moved.is_ok() {
            let _ = fs::remove_file(retired);
        }
        moved
    };
    match removed {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    sync_directory(directory, sync_point)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    Marker,
    MarkerFileSync,
    Grant,
    Recovery,
    RecoveryBefore,
    Cleanup,
    CleanupSync,
    #[cfg(not(windows))]
    FirstDirectory,
    Other,
}

fn check_fault(_point: FaultPoint) -> io::Result<()> {
    #[cfg(all(any(test, permission_fixtures), unix))]
    if FAILURES.with_borrow_mut(|faults| {
        let Some(index) = faults.iter().position(|(point, _)| *point == _point) else {
            return false;
        };
        if faults[index].1 != 0 {
            faults[index].1 -= 1;
            return false;
        }
        faults.remove(index);
        true
    }) {
        return Err(io::Error::other("injected grant filesystem failure"));
    }
    Ok(())
}

#[cfg(all(any(test, permission_fixtures), unix))]
thread_local! {
    static FAILURES: std::cell::RefCell<Vec<(FaultPoint, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(all(any(test, permission_fixtures), unix))]
pub fn fail_next_grant_directory_sync() {
    fail_grant_write_at(&[FaultPoint::Grant]);
}

#[cfg(all(any(test, permission_fixtures), unix))]
pub fn fail_grant_write_at(points: &[FaultPoint]) {
    FAILURES.with_borrow_mut(|faults| faults.extend(points.iter().map(|point| (*point, 0))));
}

#[cfg(all(any(test, permission_fixtures), unix))]
pub(super) fn fail_grant_write_after(point: FaultPoint, skip: usize) {
    FAILURES.with_borrow_mut(|faults| faults.push((point, skip)));
}

#[cfg(all(any(test, permission_fixtures), unix))]
pub fn clear_grant_write_faults() {
    FAILURES.with_borrow_mut(Vec::clear);
}
