//! Windows recovery proves individual generations, never an observed empty job.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsHandle;
use std::path::PathBuf;
use std::time::Duration;

use cerebellum_core::identity::ProfileDisposition;
use cerebellum_windows::identity::read_process_image_identity;
use cerebellum_windows::process::{
    observe_process_generation, retain_process_for_termination, ProcessGenerationLiveness,
};
use cerebellum_windows::{
    current_process_token_facts_with_privileges, ProcessHandleError, ProcessStartTime,
};

use crate::browser_launch::{
    AuthorizedLaunchIntent, BrowserProcessGeneration, LaunchProfile, OrphanProcessControlFailure,
    OrphanProfileCustodyFailure, VerifiedExecutableIdentity,
};
use crate::launch_recovery::{
    read_profile_evidence, ClearFailure, ClearPreview, ClearRefusal, LaunchRecoveryClearer,
    UnreadableWindowsProcessTable,
};
use crate::profile_custody::{
    FilesystemProfileCustodyJournal, GenerationObservation, KernelSupervisorLiveness,
    ProfileCustodyKey, ProfileCustodyLocks, StartTimeStability, SupervisorGeneration,
};

pub(crate) type CustodyLocks =
    ProfileCustodyLocks<FilesystemProfileCustodyJournal, KernelSupervisorLiveness>;

const RECOVERY_PRIVILEGES: [&str; 3] = [
    "SeDebugPrivilege",
    "SeRestorePrivilege",
    "SeTakeOwnershipPrivilege",
];

pub(crate) struct WindowsOrphanProcessControl {
    pub(crate) reap_deadline: Duration,
}

impl WindowsOrphanProcessControl {
    pub(crate) fn observe_generation(
        &self,
        generation: BrowserProcessGeneration,
    ) -> GenerationObservation {
        let Some(ticks) = generation.windows_filetime() else {
            return GenerationObservation::Unreadable;
        };
        match observe_process_generation(generation.pid, ticks) {
            ProcessGenerationLiveness::Gone => GenerationObservation::Absent,
            ProcessGenerationLiveness::Unknown => GenerationObservation::Unreadable,
            ProcessGenerationLiveness::Live => GenerationObservation::StartTime {
                start_time: ticks,
                stability: StartTimeStability::ClockStable,
            },
        }
    }

    pub(crate) fn terminate_and_reap(
        &self,
        expected: &VerifiedExecutableIdentity,
        generation: BrowserProcessGeneration,
    ) -> Result<(), OrphanProcessControlFailure> {
        let (elevated, enabled_privileges) =
            current_process_token_facts_with_privileges(RECOVERY_PRIVILEGES)
                .map(|(facts, enabled)| (facts.elevated, enabled))
                .unzip();
        self.terminate_and_reap_with_elevation(expected, generation, elevated, enabled_privileges)
    }

    pub(super) fn terminate_and_reap_with_elevation(
        &self,
        expected: &VerifiedExecutableIdentity,
        generation: BrowserProcessGeneration,
        elevated: Option<bool>,
        enabled_privileges: Option<[Option<bool>; RECOVERY_PRIVILEGES.len()]>,
    ) -> Result<(), OrphanProcessControlFailure> {
        let ticks = generation
            .windows_filetime()
            .filter(|ticks| *ticks != 0)
            .ok_or(OrphanProcessControlFailure)?;
        if generation.pid == 0 {
            return Err(OrphanProcessControlFailure);
        }
        // A journal writable by this user cannot authorize a privileged kill.
        // We can still settle an already-gone generation without opening it
        // for termination.
        if elevated != Some(false)
            || !enabled_privileges.is_some_and(|enabled| !enabled.contains(&Some(true)))
        {
            return match self.observe_generation(generation) {
                GenerationObservation::Absent => Ok(()),
                _ => Err(OrphanProcessControlFailure),
            };
        }
        let handle = match retain_process_for_termination(generation.pid) {
            Ok(handle) => handle,
            Err(ProcessHandleError::NoSuchProcess) => return Ok(()),
            Err(_) => return Err(OrphanProcessControlFailure),
        };
        if matches!(handle.exit_signaled(), Ok(true)) {
            return Ok(());
        }
        match handle.creation_time() {
            ProcessStartTime::Started(observed) if observed != ticks => return Ok(()),
            ProcessStartTime::Started(_) => {}
            _ => return Err(OrphanProcessControlFailure),
        }
        let VerifiedExecutableIdentity::WindowsImage(expected) = expected else {
            return Err(OrphanProcessControlFailure);
        };
        let image = read_process_image_identity(handle.as_handle())
            .map_err(|_| OrphanProcessControlFailure)?;
        if image.volume_serial_number() != expected.volume_serial_number
            || image.file_id() != expected.file_id
        {
            return Err(OrphanProcessControlFailure);
        }
        // The image and creation time were read from this same process handle.
        // On a failed signal, only a signaled wait on the handle proves exit.
        let wait_ms = if handle.terminate().is_ok() {
            self.reap_deadline
                .as_millis()
                .try_into()
                .unwrap_or(u32::MAX - 1)
        } else {
            0
        };
        match handle.wait_for_exit_signal(wait_ms) {
            Ok(true) => Ok(()),
            _ => Err(OrphanProcessControlFailure),
        }
    }
}

struct RecordedHolder<'a> {
    key: ProfileCustodyKey,
    holder: &'a str,
    supervisor: SupervisorGeneration,
    profile: PathBuf,
}

pub(crate) fn canonical_profile_path(
    intent: &AuthorizedLaunchIntent,
) -> Result<PathBuf, OrphanProfileCustodyFailure> {
    let (pairs, remainder) = intent.profile.canonical_profile_path.as_chunks::<2>();
    if pairs.is_empty() || !remainder.is_empty() {
        return Err(OrphanProfileCustodyFailure);
    }
    let units = pairs
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    let path = PathBuf::from(OsString::from_wide(&units));
    let forms = cerebellum_windows::identity::checked_path_forms(path.as_os_str())
        .map_err(|_| OrphanProfileCustodyFailure)?;
    if OsStr::new(forms.stored()) != path.as_os_str() {
        return Err(OrphanProfileCustodyFailure);
    }
    Ok(path)
}

fn recorded_holder(
    intent: &AuthorizedLaunchIntent,
) -> Result<RecordedHolder<'_>, OrphanProfileCustodyFailure> {
    let key = match intent.profile.disposition {
        LaunchProfile::Registry(ProfileDisposition::Durable) => {
            ProfileCustodyKey::durable(&intent.route.agent_project_id)
        }
        LaunchProfile::Registry(ProfileDisposition::Disposable) => {
            ProfileCustodyKey::disposable_route(
                &intent.route.agent_project_id,
                &intent.route.conversation_key,
                &intent.launch_attempt_id,
            )
        }
        _ => return Err(OrphanProfileCustodyFailure),
    };
    Ok(RecordedHolder {
        key,
        holder: &intent.holder_id,
        supervisor: intent
            .supervisor_generation
            .ok_or(OrphanProfileCustodyFailure)?,
        profile: canonical_profile_path(intent)?,
    })
}

pub(crate) fn release_exact(
    locks: &mut CustodyLocks,
    intent: &AuthorizedLaunchIntent,
    lifecycle: &crate::profile::ProfileLifecycle,
) -> Result<(), OrphanProfileCustodyFailure> {
    let recorded = recorded_holder(intent)?;
    locks
        .release_recovered_windows_with(
            &recorded.key,
            recorded.holder,
            recorded.supervisor,
            &recorded.profile,
            |still_gone| {
                lifecycle
                    .registry()
                    .recover_windows_attachment(
                        &recorded.profile,
                        recorded.holder,
                        recorded.supervisor,
                        |attempt| attempt == intent.launch_attempt_id,
                        still_gone,
                    )
                    .is_ok()
            },
        )
        .map_err(|_| OrphanProfileCustodyFailure)
}

pub(crate) fn prove_orphan_gone(
    locks: &CustodyLocks,
    intent: &AuthorizedLaunchIntent,
    generation: BrowserProcessGeneration,
    control: &WindowsOrphanProcessControl,
) -> bool {
    match control.observe_generation(generation) {
        GenerationObservation::Absent => return true,
        GenerationObservation::StartTime { .. } => {}
        _ => return false,
    }
    let Ok(recorded) = recorded_holder(intent) else {
        return false;
    };
    locks
        .with_dead_windows_holder(
            &recorded.key,
            recorded.holder,
            recorded.supervisor,
            &recorded.profile,
            || {
                control
                    .terminate_and_reap(&intent.verified_executable_identity, generation)
                    .is_ok()
            },
        )
        .unwrap_or(false)
}

pub(crate) struct WindowsRecoveryClear {
    pub(crate) pending: Vec<AuthorizedLaunchIntent>,
    pub(crate) configured_executable: Option<PathBuf>,
}

impl WindowsRecoveryClear {
    fn refusal(&self, project: &str) -> ClearRefusal {
        for intent in self
            .pending
            .iter()
            .filter(|intent| intent.route.agent_project_id == project)
        {
            if let Ok(path) = canonical_profile_path(intent) {
                let evidence = read_profile_evidence(
                    &path,
                    self.configured_executable.as_deref(),
                    &UnreadableWindowsProcessTable,
                );
                if let Err(refusal) = evidence.permits_clear() {
                    return refusal;
                }
            }
        }
        // Neither a missing nor an unreadable profile is authority to clear.
        ClearRefusal::ProcessTableUnreadable
    }
}

impl LaunchRecoveryClearer for WindowsRecoveryClear {
    fn preview(
        &self,
        agent_project_id: &str,
        _sequence: Option<u64>,
    ) -> Result<ClearPreview, ClearRefusal> {
        Err(self.refusal(agent_project_id))
    }

    fn clear(&self, preview: &ClearPreview, _ask_id: &str) -> Result<(), ClearFailure> {
        Err(ClearFailure::Refused(
            self.refusal(&preview.agent_project_id),
        ))
    }
}
