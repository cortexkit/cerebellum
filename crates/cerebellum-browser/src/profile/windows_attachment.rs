//! Exact evidence linking a Windows registry attachment to launch custody.

use std::path::Path;

use super::{
    release_attachment, DispatchCommitmentToken, LaunchResult, PreparedOpen, ProcessIdentity,
    ProfileKind, ProfileLifecycle, ProfileRegistry, ProfileState, RegistryError,
};
use crate::profile_custody::SupervisorGeneration;

const TAG: &str = "windows-launch-v1";

#[cfg(windows_agent_browser_reviewed)]
impl super::HeldManagedRoot {
    pub(crate) fn open_windows_for_security_read(
        path: &Path,
        create_missing: bool,
    ) -> Result<Self, super::RootError> {
        let native = super::windows_fs::HeldRoot::open_for_security_read_with_alias_reading(
            path,
            create_missing,
            super::require_windows_root_path,
        )?;
        let identity = native.read_identity()?;
        Ok(Self {
            path: native.path().to_owned(),
            native,
            identity,
        })
    }

    pub(crate) fn windows_owner_and_dacl(&self) -> std::io::Result<String> {
        self.native.owner_and_dacl()
    }
}

pub(crate) struct WindowsAttachment {
    pub(crate) id: String,
    pub(crate) process: ProcessIdentity,
}

impl WindowsAttachment {
    pub(crate) fn new(
        holder: &str,
        attempt: &str,
        supervisor: SupervisorGeneration,
    ) -> Option<Self> {
        let ticks = supervisor.windows_filetime().filter(|&value| value != 0)?;
        (supervisor.pid != 0 && valid_id(holder) && valid_id(attempt)).then(|| Self {
            id: format!("{TAG}:{holder}:{attempt}"),
            process: ProcessIdentity {
                pid: supervisor.pid,
                start_token: format!("{TAG}:{ticks}"),
            },
        })
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse<'a>(id: &'a str, process: &ProcessIdentity) -> Option<(&'a str, &'a str, u32, u64)> {
    let mut parts = id.split(':');
    let (tag, holder, attempt) = (parts.next()?, parts.next()?, parts.next()?);
    if tag != TAG || parts.next().is_some() || !valid_id(holder) || !valid_id(attempt) {
        return None;
    }
    let (tag, ticks) = process.start_token.split_once(':')?;
    let value: u64 = ticks.parse().ok()?;
    if tag != TAG || value == 0 || value.to_string() != ticks || process.pid == 0 {
        return None;
    }
    Some((holder, attempt, process.pid, value))
}

impl ProfileLifecycle {
    #[cfg(windows_agent_browser_reviewed)]
    pub(crate) fn retain_capture_attachment_until_delete(mut self) -> Self {
        self.retain_capture_attachment = true;
        self
    }

    #[cfg(windows_agent_browser_reviewed)]
    pub(crate) fn prepare_windows_capture(
        &mut self,
        invocation: &super::InvocationToken,
        reservation: &super::JournalReservationHandle,
        context: &super::StampedBindContext,
        capture_id: &str,
    ) -> super::PrepareResult {
        if invocation.id != reservation.invocation_id {
            return super::PrepareResult::Closed(super::ProfileOutcome::InternalFailure {
                reason_code: "invocation_reservation_mismatch",
            });
        }
        if !self.registry.artifact_enabled() || !valid_id(capture_id) {
            return self.closed_storage(
                super::FailureOrigin::RegistryOrStorage,
                "profile_disposable_creation_failed",
            );
        }
        self.prepare_disposable(
            invocation,
            reservation,
            context,
            Some(format!("profiles/profile-{capture_id}")),
        )
    }

    /// The caller has checked the journal and holds the lock for the exact dead
    /// holder. The recorded file identity must still match the directory before
    /// removal; a different directory at the same path is not ours.
    #[cfg(windows_agent_browser_reviewed)]
    pub(crate) fn delete_recovered_windows_capture(
        &mut self,
        directory: &Path,
        uuid: &str,
        holder: &str,
        attempt: &str,
        supervisor: SupervisorGeneration,
        still_gone: &dyn Fn() -> bool,
    ) -> Result<(), RegistryError> {
        let _slot = self.registry.acquire_slot_lock()?;
        let record = self.registry.read_document()?.and_then(|document| {
            document
                .records
                .into_values()
                .find(|record| record.profile_uuid == uuid)
        });
        let Some(record) = record else {
            return match std::fs::symlink_metadata(directory) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(RegistryError::Conflict),
            };
        };
        let (stored_holder, stored_attempt, pid, ticks) = record
            .attachment_id
            .as_deref()
            .zip(record.process.as_ref())
            .and_then(|(id, process)| parse(id, process))
            .ok_or(RegistryError::Conflict)?;
        if record.kind != ProfileKind::Disposable
            || !matches!(
                record.state,
                ProfileState::Attached | ProfileState::DeletionFailed
            )
            || stored_holder != holder
            || stored_attempt != attempt
            || pid != supervisor.pid
            || supervisor.windows_filetime() != Some(ticks)
        {
            return Err(RegistryError::Conflict);
        }
        self.registry.root.revalidate()?;
        let target = Path::new(&record.target);
        let held = self
            .registry
            .root
            .native
            .inspect_profile_if_present(target)
            .map_err(super::RootError::from)?;
        let Some(held) = held else {
            let pinned_path_matches = record
                .windows_pin
                .as_ref()
                .zip(directory.to_str())
                .and_then(|(pin, path)| super::windows_fs::path_order(&pin.path, path))
                == Some(std::cmp::Ordering::Equal);
            if self.registry.root.canonical_path().join(target) != directory
                || !pinned_path_matches
                || !still_gone()
            {
                return Err(RegistryError::Conflict);
            }
            // A previous cleanup can remove the directory but leave its registry row.
            return self.registry.remove_record_locked(&record.transaction_id);
        };
        self.registry.check_profile_pin(&record, &held)?;
        if held.path() != directory || !still_gone() {
            return Err(RegistryError::Conflict);
        }
        drop(held);
        self.remove_windows_disposable_locked(&record)
            .map_err(|_| RegistryError::Conflict)
    }

    pub(crate) fn launch_windows_context(
        &mut self,
        prepared: PreparedOpen,
        token: &DispatchCommitmentToken,
        attachment: WindowsAttachment,
    ) -> LaunchResult {
        self.launch_prepared_context_with_identity(
            prepared,
            token,
            Some((attachment.id, attachment.process)),
        )
    }
}

impl ProfileRegistry {
    /// The caller holds journal and exact-holder coordination. `proven` must
    /// decide this attempt from that journal; an empty process read is not proof.
    pub(crate) fn recover_windows_attachment(
        &self,
        directory: &Path,
        holder: &str,
        supervisor: SupervisorGeneration,
        proven: impl FnOnce(&str) -> bool,
        still_gone: &dyn Fn() -> bool,
    ) -> Result<(), RegistryError> {
        let slot = self.acquire_slot_lock()?;
        let Some(document) = self.read_document()? else {
            return Ok(());
        };
        let root = self.root().canonical_path();
        let Some((key, record)) = document.records.iter().find(|(_, record)| {
            root.join(&record.target) == directory && record.state == ProfileState::Attached
        }) else {
            return Ok(());
        };
        let attachment = record
            .attachment_id
            .as_deref()
            .ok_or(RegistryError::Conflict)?;
        let process = record.process.as_ref().ok_or(RegistryError::Conflict)?;
        let (stored_holder, attempt, pid, ticks) =
            parse(attachment, process).ok_or(RegistryError::Conflict)?;
        if stored_holder != holder
            || pid != supervisor.pid
            || supervisor.windows_filetime() != Some(ticks)
            || !proven(attempt)
        {
            return Err(RegistryError::Conflict);
        }
        let held = self.open_pinned_profile(record, false)?;
        if held.path() != directory {
            return Err(RegistryError::Conflict);
        }
        self.update_record_by_key_locked(key, |current| {
            if current != record || !still_gone() {
                return Err(RegistryError::Conflict);
            }
            release_attachment(current);
            current.deletion_pending = current.kind == ProfileKind::Disposable;
            Ok(())
        })?;
        drop(slot);
        Ok(())
    }

    /// The record as a launch leaves it that was stopped after it attached its
    /// browser and before anything else.
    #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
    pub(crate) fn attach_for_test(
        &self,
        project: &str,
        holder: &str,
        attempt: &str,
        supervisor: SupervisorGeneration,
    ) -> std::path::PathBuf {
        let attachment = WindowsAttachment::new(holder, attempt, supervisor).unwrap();
        let record = self
            .update_record(project, |record| {
                record.state = ProfileState::Attached;
                record.attachment_id = Some(attachment.id.clone());
                record.process = Some(attachment.process.clone());
                Ok(())
            })
            .unwrap();
        self.root().canonical_path().join(&record.target)
    }
}

#[cfg(test)]
mod tests;
