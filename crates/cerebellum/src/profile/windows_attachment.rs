//! Exact evidence linking a Windows registry attachment to launch custody.

use std::path::Path;

use super::{
    release_attachment, DispatchCommitmentToken, LaunchResult, PreparedOpen, ProcessIdentity,
    ProfileKind, ProfileLifecycle, ProfileState, RegistryError,
};
use crate::profile_custody::SupervisorGeneration;

const TAG: &str = "windows-launch-v1";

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
        let slot = self.registry.acquire_slot_lock()?;
        let Some(document) = self.registry.read_document()? else {
            return Ok(());
        };
        let root = self.registry.root().canonical_path();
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
        let held = self.registry.open_pinned_profile(record, false)?;
        if held.path() != directory {
            return Err(RegistryError::Conflict);
        }
        self.registry.update_record_by_key_locked(key, |current| {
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
}

#[cfg(test)]
mod tests;
