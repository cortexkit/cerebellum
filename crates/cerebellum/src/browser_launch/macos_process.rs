//! The macOS adapter between the launch state machine and
//! `cerebellum_macos`'s suspended spawn.

use std::path::PathBuf;

use cerebellum_macos::{ProcessControlError, SpawnError};

use super::{
    AttestedLaunchRequest, BarredLaunchProcess, BarredProcessLauncher, BrowserProcessGeneration,
    ChildExitStatus, ExecutableIdentityChain, ExecutableIdentityClaim, ExecutableIdentityRecord,
    HandshakeProcess, PlatformLaunchError,
};

/// The platform calls this adapter makes on a suspended child. Unit tests use
/// `native_fixture` instead, which passes these calls through unless a test
/// launcher carries typed results for a synthetic child.
#[cfg(not(test))]
mod native {
    pub(super) use cerebellum_macos::BarredChild as NativeChild;
    use cerebellum_macos::{ExecutedImageIdentity, ImageIdentityError};

    pub(super) fn executed_image_identity(
        _: &NativeChild,
        pid: u32,
    ) -> Result<ExecutedImageIdentity, ImageIdentityError> {
        cerebellum_macos::executed_image_identity(pid)
    }

    pub(super) fn process_start_time_micros(_: &NativeChild, pid: u32) -> Option<u64> {
        cerebellum_macos::process_start_time_micros(pid)
    }
}
#[cfg(test)]
pub(crate) mod native_fixture;
#[cfg(test)]
use native_fixture as native;

use native::NativeChild;

pub struct MacOsProcessLauncher {
    cdp_command_read_fd: std::os::fd::RawFd,
    cdp_response_write_fd: std::os::fd::RawFd,
    #[cfg(test)]
    native_outcome: Option<native_fixture::NativeFixture>,
}

impl MacOsProcessLauncher {
    pub fn new(
        cdp_command_read_fd: std::os::fd::RawFd,
        cdp_response_write_fd: std::os::fd::RawFd,
    ) -> Self {
        Self {
            cdp_command_read_fd,
            cdp_response_write_fd,
            #[cfg(test)]
            native_outcome: None,
        }
    }

    #[cfg(not(test))]
    fn spawn_native(&self, request: &AttestedLaunchRequest) -> Result<NativeChild, SpawnError> {
        cerebellum_macos::spawn_barred(
            &request.executable,
            &request.arguments,
            &request.environment,
            self.cdp_command_read_fd,
            self.cdp_response_write_fd,
        )
    }
}

pub struct MacOsBarredProcess(NativeChild, PathBuf);

impl BarredLaunchProcess for MacOsBarredProcess {
    type Released = cerebellum_macos::ReleasedChild;

    fn generation(&self) -> BrowserProcessGeneration {
        BrowserProcessGeneration::from(self.0.generation())
    }

    fn executed_image_identity(&self) -> Result<ExecutableIdentityChain, PlatformLaunchError> {
        let generation = self.0.generation();
        let observed = native::executed_image_identity(&self.0, generation.pid)
            .map_err(|_| PlatformLaunchError::ImageIdentity)?;
        if native::process_start_time_micros(&self.0, generation.pid)
            != Some(generation.start_time_micros)
        {
            return Err(PlatformLaunchError::ImageIdentity);
        }
        Ok(ExecutableIdentityChain::NoWalkPerformed {
            attestation: ExecutableIdentityRecord {
                claim: ExecutableIdentityClaim::CodeSigned {
                    signing_identifier: observed.signing_identifier,
                    unique_code_hash: observed.unique_code_hash,
                },
                path: Some(self.1.clone()),
            },
        })
    }

    fn terminate_and_reap(self) -> Result<(), PlatformLaunchError> {
        self.0
            .terminate_and_reap()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }

    fn release(self) -> Result<Self::Released, PlatformLaunchError> {
        self.0.release().map_err(map_release_error)
    }
}

/// A failed release never proves the browser is gone. The launcher waits for
/// the process that controls the suspended child; if that wait times out,
/// the child may be killed but unreaped. Report every failure as unproven
/// termination so callers keep the profile.
fn map_release_error(_: ProcessControlError) -> PlatformLaunchError {
    PlatformLaunchError::TerminationUnproven
}

impl HandshakeProcess for cerebellum_macos::ReleasedChild {
    fn observe_exit(&mut self) -> Option<ChildExitStatus> {
        let generation = self.generation();
        let start = cerebellum_macos::process_start_time_micros(generation.pid);
        if start == Some(generation.start_time_micros) {
            None
        } else {
            Some(ChildExitStatus::Unknown)
        }
    }

    fn wait_and_reap(self) -> Result<(), PlatformLaunchError> {
        self.reap_exited()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }

    fn terminate_and_reap(self) -> Result<(), PlatformLaunchError> {
        self.terminate_and_reap()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }
}

impl BarredProcessLauncher for MacOsProcessLauncher {
    type Process = MacOsBarredProcess;

    fn spawn_barred(
        &mut self,
        request: &AttestedLaunchRequest,
    ) -> Result<Self::Process, PlatformLaunchError> {
        self.spawn_native(request)
            .map(|child| MacOsBarredProcess(child, request.executable.clone()))
            .map_err(map_spawn_error)
    }
}

fn map_spawn_error(error: SpawnError) -> PlatformLaunchError {
    match error {
        SpawnError::ResponsibilityDisclaimUnavailable => {
            PlatformLaunchError::ResponsibilityDisclaimUnavailable
        }
        // The spawn started a process and then could not prove it was killed
        // and reaped, so it must not read as a spawn that failed before anything ran.
        SpawnError::TerminationUnproven => PlatformLaunchError::TerminationUnproven,
        _ => PlatformLaunchError::Spawn,
    }
}
