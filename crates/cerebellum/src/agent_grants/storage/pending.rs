use super::{
    atomic_replace, check_fault, decode_state, read_optional, remove_durable, unreadable,
    write_failed, AgentGrantStoreError, FaultPoint, FilesystemAgentGrantStorage,
    GrantWriteDirection, GrantWriteFailure,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) enum PendingStatus {
    #[default]
    Clean,
    NeedsRecovery,
    NeedsCleanup {
        confirmed_widening: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingMarker {
    direction: GrantWriteDirection,
    before: Option<CheckedBytes>,
    after: CheckedBytes,
    checksum: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckedBytes {
    bytes: Vec<u8>,
    sha256: [u8; 32],
}

impl CheckedBytes {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            sha256: Sha256::digest(&bytes).into(),
            bytes,
        }
    }

    fn verify(&self) -> Result<(), AgentGrantStoreError> {
        if self.sha256 != <[u8; 32]>::from(Sha256::digest(&self.bytes)) {
            return Err(corrupt_marker("grant bytes do not match their checksum"));
        }
        decode_state(&self.bytes)?;
        Ok(())
    }
}

impl PendingMarker {
    pub(super) fn new(
        direction: GrantWriteDirection,
        before: Option<Vec<u8>>,
        after: Vec<u8>,
    ) -> Self {
        let mut marker = Self {
            direction,
            before: before.map(CheckedBytes::new),
            after: CheckedBytes::new(after),
            checksum: [0; 32],
        };
        marker.checksum = marker.checksum();
        marker
    }

    fn checksum(&self) -> [u8; 32] {
        // Protect the direction and absence of an old file as well as both
        // image digests. A flipped direction could otherwise restore authority.
        let mut hash = Sha256::new();
        hash.update(match self.direction {
            GrantWriteDirection::Narrowing => [0],
            GrantWriteDirection::Widening => [1],
        });
        if let Some(before) = &self.before {
            hash.update(before.sha256);
        }
        hash.update(self.after.sha256);
        hash.finalize().into()
    }

    pub(super) fn load(path: &Path) -> Result<Option<Self>, AgentGrantStoreError> {
        // Builds that predate this marker ignore it and read only the live
        // file. If that file is version 1 they may load a write that was never
        // confirmed; they refuse version 2 outright. Builds that know the
        // marker but only version 1 refuse the store if either image is
        // version 2, and leave both files as they are.
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(corrupt_marker("marker is not a regular file")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(unreadable(error)),
        }
        let bytes = std::fs::read(path).map_err(unreadable)?;
        let marker: Self = serde_json::from_slice(&bytes).map_err(corrupt_marker)?;
        if marker.checksum != marker.checksum() {
            return Err(corrupt_marker("marker does not match its checksum"));
        }
        if let Some(before) = &marker.before {
            before.verify()?;
        }
        marker.after.verify()?;
        Ok(Some(marker))
    }

    fn before_bytes(&self) -> Option<&[u8]> {
        self.before.as_ref().map(|before| before.bytes.as_slice())
    }

    fn recovery_bytes(&self) -> Option<&[u8]> {
        match self.direction {
            GrantWriteDirection::Narrowing => Some(&self.after.bytes),
            GrantWriteDirection::Widening => self.before_bytes(),
        }
    }
}

fn corrupt_marker(detail: impl std::fmt::Display) -> AgentGrantStoreError {
    AgentGrantStoreError::Corrupt {
        detail: format!("pending grant write: {detail}"),
    }
}

impl FilesystemAgentGrantStorage {
    pub(in crate::agent_grants) fn marker_path(&self) -> PathBuf {
        let mut path = self.path.clone().into_os_string();
        path.push(".pending");
        PathBuf::from(path)
    }

    pub(super) fn replace_grants(
        &self,
        marker: &PendingMarker,
        status: &mut PendingStatus,
    ) -> Result<(), GrantWriteFailure> {
        let marker_bytes = serde_json::to_vec(marker)
            .map_err(|error| GrantWriteFailure::NotReplaced(write_failed(error)))?;
        // Do not touch the live name until the marker's file and directory
        // entries are durable (write-through replacement on Windows).
        if let Err(failure) = atomic_replace(&self.marker_path(), &marker_bytes, FaultPoint::Marker)
        {
            if failure.replaced {
                self.cleanup_after_result(status, false);
            }
            return Err(GrantWriteFailure::NotReplaced(write_failed(failure.error)));
        }
        match atomic_replace(&self.path, &marker.after.bytes, FaultPoint::Grant) {
            Ok(()) => {
                // The live file is confirmed. Cleanup is retried on later
                // writes and at shutdown. If the marker survives, startup can
                // discard a confirmed widening, but cannot undo a withdrawal.
                self.cleanup_after_result(
                    status,
                    marker.direction == GrantWriteDirection::Widening,
                );
                Ok(())
            }
            Err(failure) if !failure.replaced => {
                self.cleanup_after_result(status, false);
                Err(GrantWriteFailure::NotReplaced(write_failed(failure.error)))
            }
            Err(failure) => {
                let original = write_failed(failure.error);
                match self.reconcile(marker, status) {
                    Ok(()) => Err(GrantWriteFailure::Reconciled(original)),
                    Err(recovery) => Err(GrantWriteFailure::Fenced { original, recovery }),
                }
            }
        }
    }

    pub(super) fn reconcile(
        &self,
        marker: &PendingMarker,
        status: &mut PendingStatus,
    ) -> Result<(), AgentGrantStoreError> {
        *status = PendingStatus::NeedsRecovery;
        let current = read_optional(&self.path).map_err(unreadable)?;
        if current.as_deref() != marker.before_bytes()
            && current.as_deref() != Some(&marker.after.bytes)
        {
            return Err(corrupt_marker("live file matches neither grant image"));
        }
        check_fault(FaultPoint::RecoveryBefore).map_err(write_failed)?;
        // Even when the visible bytes already match, replacing them again
        // establishes durability after an earlier failed directory sync.
        match marker.recovery_bytes() {
            Some(bytes) => atomic_replace(&self.path, bytes, FaultPoint::Recovery)
                .map_err(|failure| write_failed(failure.error))?,
            None => remove_durable(&self.path, FaultPoint::Recovery).map_err(write_failed)?,
        }
        self.cleanup_after_result(status, false);
        Ok(())
    }

    pub(super) fn clear_pending(
        &self,
        status: &mut PendingStatus,
    ) -> Result<(), AgentGrantStoreError> {
        match status {
            PendingStatus::NeedsRecovery => {
                let marker = PendingMarker::load(&self.marker_path())?
                    .ok_or_else(|| corrupt_marker("recovery marker is missing"))?;
                self.reconcile(&marker, status)?;
            }
            PendingStatus::Clean => {
                // A direct storage caller need not have loaded first.
                if let Some(marker) = PendingMarker::load(&self.marker_path())? {
                    self.reconcile(&marker, status)?;
                }
            }
            PendingStatus::NeedsCleanup { .. } => {}
        }
        self.clear_pending_cleanup(status)
    }

    pub(super) fn clear_pending_cleanup(
        &self,
        status: &mut PendingStatus,
    ) -> Result<(), AgentGrantStoreError> {
        if matches!(status, PendingStatus::NeedsCleanup { .. }) {
            self.remove_marker()?;
            *status = PendingStatus::Clean;
        }
        Ok(())
    }

    fn remove_marker(&self) -> Result<(), AgentGrantStoreError> {
        check_fault(FaultPoint::Cleanup).map_err(write_failed)?;
        remove_durable(&self.marker_path(), FaultPoint::CleanupSync).map_err(write_failed)
    }

    fn cleanup_after_result(&self, status: &mut PendingStatus, confirmed_widening: bool) {
        *status = if self.remove_marker().is_ok() {
            PendingStatus::Clean
        } else {
            PendingStatus::NeedsCleanup { confirmed_widening }
        };
    }
}
