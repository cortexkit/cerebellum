//! Windows recovery proves individual generations, never an observed empty job.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

use cerebellum_core::identity::ProfileDisposition;
use cerebellum_windows::process::{
    observe_process_generation, retain_process_for_termination, ProcessGenerationLiveness,
};
use cerebellum_windows::{process_start_time, ProcessHandleError, ProcessStartTime};

use crate::browser_launch::{
    AuthorizedLaunchIntent, BrowserProcessGeneration, LaunchProfile, OrphanBrowserProcessControl,
    OrphanProcessControlFailure, OrphanProfileCustodyFailure,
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

pub(crate) struct WindowsOrphanProcessControl {
    pub(crate) reap_deadline: Duration,
}

impl OrphanBrowserProcessControl for WindowsOrphanProcessControl {
    fn observed_start_time_micros(
        &mut self,
        pid: u32,
    ) -> Result<Option<u64>, OrphanProcessControlFailure> {
        match process_start_time(pid) {
            ProcessStartTime::Started(ticks) => Ok(Some(ticks)),
            ProcessStartTime::NoSuchProcess => Ok(None),
            _ => Err(OrphanProcessControlFailure),
        }
    }

    fn observe_generation(
        &mut self,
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

    fn terminate_and_reap(
        &mut self,
        generation: BrowserProcessGeneration,
    ) -> Result<(), OrphanProcessControlFailure> {
        let ticks = generation
            .windows_filetime()
            .filter(|ticks| *ticks != 0)
            .ok_or(OrphanProcessControlFailure)?;
        if generation.pid == 0 {
            return Err(OrphanProcessControlFailure);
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
        // Never reopen by PID after the creation-time comparison. On a failed
        // signal, only an already signaled wait on this handle proves exit.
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
    control: &mut impl OrphanBrowserProcessControl,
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
            || control.terminate_and_reap(generation).is_ok(),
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
