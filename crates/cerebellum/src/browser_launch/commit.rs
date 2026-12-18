use super::*;

pub(crate) fn commit_barred_observing_intent<J: LaunchJournalPort, L: BarredProcessLauncher>(
    journal: &mut J,
    launcher: &mut L,
    request: &AttestedLaunchRequest,
    intent_recorded: impl FnOnce(&J::Handle),
) -> Result<(L::Process, LaunchAttestationRecord), AttestedLaunchError> {
    let intent = request.durable_intent();
    let mut handle =
        journal
            .record_intent(&intent)
            .map_err(|_| AttestedLaunchError::JournalRecordFailed {
                stage: LaunchRecordStage::Intent,
            })?;

    intent_recorded(&handle);
    let child = launcher
        .spawn_barred(request)
        .map_err(|error| match error {
            PlatformLaunchError::PtraceUnavailable
            | PlatformLaunchError::ExecChainUnresolved { .. }
            | PlatformLaunchError::GenerationUnreadable => {
                AttestedLaunchError::PlatformRefused { error }
            }
            #[cfg(all(windows, windows_agent_browser_reviewed))]
            PlatformLaunchError::WindowsImageMismatch => {
                AttestedLaunchError::ImageAttestationFailed {
                    expected_identity: request.verified_executable_identity.display_identity(),
                }
            }
            PlatformLaunchError::TerminationUnproven => {
                AttestedLaunchError::TerminationOrReapFailed
            }
            #[cfg(all(windows, windows_agent_browser_reviewed))]
            PlatformLaunchError::WindowsDrainUnproven => {
                AttestedLaunchError::TerminationOrReapFailed
            }
            _ => AttestedLaunchError::SpawnFailed,
        })?;
    let generation = LaunchGenerationRecord {
        intent,
        process_generation: child.generation(),
    };
    if journal.record_generation(&mut handle, &generation).is_err() {
        return match child.terminate_and_reap() {
            Ok(()) => Err(AttestedLaunchError::JournalRecordFailed {
                stage: LaunchRecordStage::Generation,
            }),
            Err(_) => Err(AttestedLaunchError::TerminationOrReapFailed),
        };
    }

    let observed_chain = match child.executed_image_identity() {
        Ok(chain) => chain,
        Err(
            error @ (PlatformLaunchError::PtraceUnavailable
            | PlatformLaunchError::ExecChainUnresolved { .. }
            | PlatformLaunchError::GenerationUnreadable),
        ) => {
            let _ = child.terminate_and_reap();
            return Err(AttestedLaunchError::PlatformRefused { error });
        }
        Err(_) => {
            let expected_identity = request.verified_executable_identity.display_identity();
            return match child.terminate_and_reap() {
                Ok(()) => Err(AttestedLaunchError::ImageAttestationFailed { expected_identity }),
                Err(_) => Err(AttestedLaunchError::TerminationOrReapFailed),
            };
        }
    };

    let Some(observed) = observed_chain.matched_claim().cloned() else {
        let expected_identity = request.verified_executable_identity.display_identity();
        return match child.terminate_and_reap() {
            Ok(()) => Err(AttestedLaunchError::ImageAttestationFailed { expected_identity }),
            Err(_) => Err(AttestedLaunchError::TerminationOrReapFailed),
        };
    };

    if !request.verified_executable_identity.admits(&observed) {
        let mismatch = LaunchIdentityMismatchRecord {
            generation,
            claim_kind: request
                .verified_executable_identity
                .claim_kind()
                .to_string(),
            expected_identity: request.verified_executable_identity.display_identity(),
            observed_identity: observed.display_identity(),
        };
        let record_result = journal.record_identity_mismatch(&mut handle, &mismatch);
        let terminate_result = child.terminate_and_reap();
        if terminate_result.is_err() {
            return Err(AttestedLaunchError::TerminationOrReapFailed);
        }
        if record_result.is_err() {
            return Err(AttestedLaunchError::JournalRecordFailed {
                stage: LaunchRecordStage::IdentityMismatch,
            });
        }
        return Err(AttestedLaunchError::ExecutableIdentityMismatch {
            claim_kind: mismatch.claim_kind,
            expected_identity: mismatch.expected_identity,
            observed_identity: mismatch.observed_identity,
        });
    }

    let attestation = LaunchAttestationRecord {
        generation,
        observed_executable_identity: observed,
        executable_identity_chain: observed_chain,
        executable_identity_checkpoints: request
            .pre_spawn_identity_verification
            .completed_by_after_exec(),
    };
    if journal
        .commit_attestation(&mut handle, &attestation)
        .is_err()
    {
        return match child.terminate_and_reap() {
            Ok(()) => Err(AttestedLaunchError::JournalRecordFailed {
                stage: LaunchRecordStage::Attestation,
            }),
            Err(_) => Err(AttestedLaunchError::TerminationOrReapFailed),
        };
    }

    Ok((child, attestation))
}
