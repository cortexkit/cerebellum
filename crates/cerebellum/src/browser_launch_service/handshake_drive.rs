use super::*;
use std::cmp;

pub fn complete_pipe_handshake<P, IO, C, R>(
    released: ReleasedAttestedBrowser<P>,
    pipe: IO,
    deadline_ms: NonZeroU64,
    clock: &mut C,
    rollback: &mut R,
) -> Result<ReadyAttestedBrowser<P, IO>, LaunchReadinessError>
where
    P: HandshakeProcess,
    IO: CdpPipeIo,
    C: HandshakeClock,
    R: FailedLaunchRollback,
{
    complete_pipe_handshake_using(
        released,
        pipe,
        clock,
        rollback,
        |released_at| PipeHandshake::new(released_at, deadline_ms),
        None,
    )
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
pub(crate) fn complete_pipe_handshake_until<P, IO, C, R>(
    released: ReleasedAttestedBrowser<P>,
    pipe: IO,
    deadline: Instant,
    clock: &mut C,
    rollback: &mut R,
    cancelled: &dyn Fn() -> bool,
) -> Result<ReadyAttestedBrowser<P, IO>, LaunchReadinessError>
where
    P: HandshakeProcess,
    IO: CdpPipeIo,
    C: HandshakeClock,
    R: FailedLaunchRollback,
{
    complete_pipe_handshake_using(
        released,
        pipe,
        clock,
        rollback,
        |released_at| PipeHandshake::until(released_at, deadline),
        Some(cancelled),
    )
}

fn complete_pipe_handshake_using<P, IO, C, R>(
    released: ReleasedAttestedBrowser<P>,
    mut pipe: IO,
    clock: &mut C,
    rollback: &mut R,
    build: impl FnOnce(Instant) -> Result<PipeHandshake, HandshakeBuildError>,
    cancelled: Option<&dyn Fn() -> bool>,
) -> Result<ReadyAttestedBrowser<P, IO>, LaunchReadinessError>
where
    P: HandshakeProcess,
    IO: CdpPipeIo,
    C: HandshakeClock,
    R: FailedLaunchRollback,
{
    let ReleasedAttestedBrowser {
        attestation,
        observed_executable_identity_chain: _,
        mut process,
        released_at,
    } = released;
    let mut handshake = match build(released_at) {
        Ok(handshake) => handshake,
        Err(_) => {
            return match process.terminate_and_reap() {
                Ok(()) => Err(LaunchReadinessError::HandshakeSetupFailed),
                Err(_) => Err(LaunchReadinessError::CleanupFailed {
                    primary: None,
                    stage: ReadinessCleanupStage::Reap,
                }),
            }
        }
    };

    if cancelled.is_some_and(|check| check()) {
        return Err(reap_cancelled_handshake(process));
    }
    let write = if cancelled.is_some() {
        if clock.now() >= handshake.deadline() {
            Err(io::Error::from(io::ErrorKind::TimedOut))
        } else {
            pipe.write_frame_until(handshake.request_bytes(), handshake.deadline())
        }
    } else {
        pipe.write_frame(handshake.request_bytes())
    };
    let initial_state = if let Err(error) = write {
        let now = clock.now();
        let expired = cancelled.is_some()
            && (now >= handshake.deadline() || error.kind() == io::ErrorKind::TimedOut);
        if expired {
            handshake.fail(ProfileStartupCause::DeadlineExpired)
        } else {
            handshake.observe(now, None, true, &[])
        }
    } else {
        PipeHandshakeState::Pending
    };
    if let PipeHandshakeState::Failed(failure) = initial_state {
        return Err(finish_failed_handshake(process, failure, rollback));
    }

    let mut read_buffer = vec![0; READ_CHUNK_BYTES];
    loop {
        if cancelled.is_some_and(|check| check()) {
            return Err(reap_cancelled_handshake(process));
        }
        let child_exit = process.observe_exit();
        let (pipe_closed, bytes) = if child_exit.is_some() {
            (false, &[][..])
        } else {
            match pipe.read(&mut read_buffer) {
                Ok(PipeRead::Bytes(bytes)) if bytes <= read_buffer.len() => {
                    (false, &read_buffer[..bytes])
                }
                Ok(PipeRead::Bytes(_)) => (true, &[][..]),
                Ok(PipeRead::WouldBlock) => (false, &[][..]),
                Ok(PipeRead::Closed) | Err(_) => (true, &[][..]),
            }
        };
        let state = handshake.observe(clock.now(), child_exit, pipe_closed, bytes);
        match state {
            PipeHandshakeState::Pending => {
                let remaining = handshake.deadline().saturating_duration_since(clock.now());
                clock.sleep(cmp::min(POLL_INTERVAL, remaining));
            }
            PipeHandshakeState::Ready(browser_version) => {
                if cancelled.is_some_and(|check| check()) {
                    return Err(reap_cancelled_handshake(process));
                }
                let (transport, decoder) = handshake.into_transport_parts();
                return Ok(ReadyAttestedBrowser {
                    attestation,
                    process,
                    pipe,
                    transport,
                    decoder,
                    browser_version,
                });
            }
            PipeHandshakeState::Failed(failure) => {
                return Err(finish_failed_handshake(process, failure, rollback));
            }
        }
    }
}

fn reap_cancelled_handshake<P: HandshakeProcess>(process: P) -> LaunchReadinessError {
    match process.terminate_and_reap() {
        Ok(()) => LaunchReadinessError::Cancelled,
        Err(_) => LaunchReadinessError::CleanupFailed {
            primary: None,
            stage: ReadinessCleanupStage::Reap,
        },
    }
}

fn finish_failed_handshake<P, R>(
    process: P,
    failure: ProfileStartupIndeterminate,
    rollback: &mut R,
) -> LaunchReadinessError
where
    P: HandshakeProcess,
    R: FailedLaunchRollback,
{
    let reap = match failure.cause {
        ProfileStartupCause::ChildExit => process.wait_and_reap(),
        ProfileStartupCause::PipeClosed | ProfileStartupCause::DeadlineExpired => {
            process.terminate_and_reap()
        }
    };
    if reap.is_err() {
        return LaunchReadinessError::CleanupFailed {
            primary: Some(failure),
            stage: ReadinessCleanupStage::Reap,
        };
    }
    if rollback.rollback(&failure).is_err() {
        return LaunchReadinessError::CleanupFailed {
            primary: Some(failure),
            stage: ReadinessCleanupStage::Rollback,
        };
    }
    LaunchReadinessError::ProfileStartupIndeterminate(failure)
}
