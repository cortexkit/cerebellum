//! The macOS adapter's platform calls as unit tests see them.
//!
//! A launcher made by `MacOsProcessLauncher::new` passes every call through to
//! the test browser helper and `cerebellum_macos`, as before. A launcher made
//! by [`MacOsProcessLauncher::with_native_outcome`] still runs the adapter's
//! own `spawn_barred`, image reading and `release`, but the calls those make
//! into the platform answer with the typed results the test supplied, for a
//! synthetic child that is never a process. The adapter's conversions of those
//! results run unchanged, so a test sees exactly what the launch state machine
//! receives in production.

use std::sync::Arc;

use cerebellum_macos::{
    BarredChild, ExecutedImageIdentity, ImageIdentityError, ProcessControlError, ProcessGeneration,
    ReleasedChild, SpawnError,
};

use super::super::AttestedLaunchRequest;
use super::MacOsProcessLauncher;

/// What the platform reports for the one launch a test launcher makes.
#[derive(Clone, Debug)]
pub(crate) enum NativeOutcome {
    /// Spawning fails with this error, and no child exists.
    SpawnFails(SpawnError),
    /// Spawning yields a synthetic suspended child with this generation and
    /// executed image, whose start time still reads as the generation's, and
    /// releasing it fails with `release_error`.
    ReleaseFails {
        generation: ProcessGeneration,
        image: ExecutedImageIdentity,
        release_error: ProcessControlError,
    },
}

/// The platform call a synthetic launch made, reported as it is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeCall {
    Spawn,
    Release,
    Terminate,
}

/// Receives each platform call a synthetic launch makes, in order.
pub(crate) type NativeCalls = Arc<dyn Fn(NativeCall) + Send + Sync>;

pub(crate) struct NativeFixture {
    outcome: NativeOutcome,
    calls: NativeCalls,
}

impl MacOsProcessLauncher {
    /// A launcher whose platform calls answer with `outcome` instead of
    /// starting a process, reporting each call to `calls`. Its pipe
    /// descriptors are never used.
    pub(crate) fn with_native_outcome(outcome: NativeOutcome, calls: NativeCalls) -> Self {
        Self {
            cdp_command_read_fd: -1,
            cdp_response_write_fd: -1,
            native_outcome: Some(NativeFixture { outcome, calls }),
        }
    }

    pub(super) fn spawn_native(
        &self,
        request: &AttestedLaunchRequest,
    ) -> Result<NativeChild, SpawnError> {
        let Some(fixture) = &self.native_outcome else {
            return crate::test_browser::spawn_for_test(
                &request.executable,
                &request.arguments,
                &request.environment,
                self.cdp_command_read_fd,
                self.cdp_response_write_fd,
            )
            .map(NativeChild::Native);
        };
        (fixture.calls)(NativeCall::Spawn);
        match &fixture.outcome {
            NativeOutcome::SpawnFails(error) => Err(error.clone()),
            NativeOutcome::ReleaseFails {
                generation,
                image,
                release_error,
            } => Ok(NativeChild::Synthetic(SyntheticChild {
                generation: *generation,
                image: image.clone(),
                release_error: release_error.clone(),
                calls: fixture.calls.clone(),
            })),
        }
    }
}

/// The suspended child the adapter holds in unit tests: a real one from the
/// platform, or a synthetic one that only answers with fixture results.
pub(crate) enum NativeChild {
    Native(BarredChild),
    Synthetic(SyntheticChild),
}

pub(crate) struct SyntheticChild {
    generation: ProcessGeneration,
    image: ExecutedImageIdentity,
    release_error: ProcessControlError,
    calls: NativeCalls,
}

impl NativeChild {
    pub(super) fn generation(&self) -> ProcessGeneration {
        match self {
            Self::Native(child) => child.generation(),
            Self::Synthetic(child) => child.generation,
        }
    }

    pub(super) fn release(self) -> Result<ReleasedChild, ProcessControlError> {
        match self {
            Self::Native(child) => child.release(),
            Self::Synthetic(child) => {
                (child.calls)(NativeCall::Release);
                Err(child.release_error)
            }
        }
    }

    pub(super) fn terminate_and_reap(self) -> Result<(), ProcessControlError> {
        match self {
            Self::Native(child) => child.terminate_and_reap(),
            // No test supplies a termination result. Reporting the call lets
            // a test's call sequence show it. Failing reports cleanup as
            // unproven, the outcome that deletes nothing the launch used.
            Self::Synthetic(child) => {
                (child.calls)(NativeCall::Terminate);
                Err(ProcessControlError::GenerationChanged)
            }
        }
    }
}

pub(super) fn executed_image_identity(
    child: &NativeChild,
    pid: u32,
) -> Result<ExecutedImageIdentity, ImageIdentityError> {
    match child {
        NativeChild::Native(_) => cerebellum_macos::executed_image_identity(pid),
        NativeChild::Synthetic(child) => Ok(child.image.clone()),
    }
}

pub(super) fn process_start_time_micros(child: &NativeChild, pid: u32) -> Option<u64> {
    match child {
        NativeChild::Native(_) => cerebellum_macos::process_start_time_micros(pid),
        NativeChild::Synthetic(child) => Some(child.generation.start_time_micros),
    }
}
