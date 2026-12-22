//! Bounded launch diagnostics; none of these words are written to the journal.

use super::{AttestedLaunchError, DurableLaunchJournal, LaunchRecordStage};
use cerebellum_core::journal::{JournalStorage, RecoveryAction};
use serde_json::{Map, Value};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stage(&'static str);

// Keep zero-count stages visible, and use only these fixed words as metric keys.
macro_rules! stages {
    ($($name:ident => $word:literal),+ $(,)?) => {
        impl Stage { $(pub(crate) const $name: Self = Self($word);)+ }
        const STAGES: &[Stage] = &[$(Stage::$name),+];
    };
}

stages! {
    RECORD_INTENT => "record_intent",
    VERIFY_INSTALL => "verify_install",
    BEFORE_SPAWN => "before_spawn",
    SPAWN => "spawn",
    RECORD_GENERATION => "record_generation",
    VERIFY_IMAGE => "verify_image",
    RECORD_MISMATCH => "record_mismatch",
    RECORD_ATTESTATION => "record_attestation",
    BEFORE_RELEASE => "before_release",
    RELEASE => "release",
    REAP => "reap",
    HANDSHAKE_SETUP => "handshake_setup",
    HANDSHAKE_CANCELLED => "handshake_cancelled",
    HANDSHAKE_CHILD_EXIT => "handshake_child_exit",
    HANDSHAKE_PIPE_CLOSED => "handshake_pipe_closed",
    HANDSHAKE_DEADLINE => "handshake_deadline",
    ROLLBACK => "rollback",
    RECORD_TERMINALIZATION => "record_terminalization",
    RECOVERY_INVALID_INTENT => "recovery_invalid_intent",
    RECOVERY_BEFORE_GENERATION => "recovery_before_generation",
    RECOVERY_BEFORE_ATTESTATION => "recovery_before_attestation",
}

static COUNTS: [AtomicU64; STAGES.len()] = [const { AtomicU64::new(0) }; STAGES.len()];

pub(crate) fn add_health_metrics(metrics: &mut Map<String, Value>) {
    let counts = STAGES
        .iter()
        .zip(&COUNTS)
        .map(|(stage, count)| (stage.0.into(), count.load(Relaxed).into()))
        .collect::<Map<_, _>>();
    metrics.insert("browserLaunchFailureStages".into(), counts.into());
}

impl Stage {
    pub(crate) fn record(self) {
        let index = STAGES
            .iter()
            .position(|stage| *stage == self)
            .expect("fixed stage has a counter");
        COUNTS[index].fetch_add(1, Relaxed);
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        all(windows, windows_agent_browser_reviewed)
    ))]
    pub(crate) fn refusal(self, mut reply: Value) -> Value {
        self.record();
        // The direct launch reply already declares both fields. Keep an
        // existing stage (such as a cleanup failure) when adding the cause.
        if reply["stage"].is_null() || reply["stage"] == "readiness_error_mapping" {
            reply["stage"] = self.0.into();
        } else if reply["stage"] != self.0 && reply["reason_code"].is_null() {
            reply["reason_code"] = self.0.into();
        }
        reply
    }

    #[cfg(ability_package_host_reviewed)]
    pub(crate) fn from_reply(reply: &Value) -> Option<&str> {
        ["reason_code", "stage"].into_iter().find_map(|key| {
            reply[key]
                .as_str()
                .filter(|word| STAGES.iter().any(|stage| stage.0 == *word))
        })
    }
}

impl From<&AttestedLaunchError> for Stage {
    fn from(error: &AttestedLaunchError) -> Self {
        match error {
            AttestedLaunchError::JournalRecordFailed { stage } => match stage {
                LaunchRecordStage::Intent => Self::RECORD_INTENT,
                LaunchRecordStage::Generation => Self::RECORD_GENERATION,
                LaunchRecordStage::IdentityMismatch => Self::RECORD_MISMATCH,
                LaunchRecordStage::Attestation => Self::RECORD_ATTESTATION,
            },
            AttestedLaunchError::SpawnFailed => Self::SPAWN,
            AttestedLaunchError::PlatformRefused { .. }
            | AttestedLaunchError::ImageAttestationFailed { .. }
            | AttestedLaunchError::ExecutableIdentityMismatch { .. } => Self::VERIFY_IMAGE,
            AttestedLaunchError::TerminationOrReapFailed => Self::REAP,
            AttestedLaunchError::ReleaseFailed => Self::RELEASE,
        }
    }
}

impl From<&crate::browser_launch_readiness::LaunchReadinessError> for Stage {
    fn from(error: &crate::browser_launch_readiness::LaunchReadinessError) -> Self {
        use crate::browser_launch_readiness::{
            LaunchReadinessError, ProfileStartupCause, ReadinessCleanupStage,
        };
        match error {
            LaunchReadinessError::Cancelled => Self::HANDSHAKE_CANCELLED,
            LaunchReadinessError::HandshakeSetupFailed => Self::HANDSHAKE_SETUP,
            LaunchReadinessError::ProfileStartupIndeterminate(failure)
            | LaunchReadinessError::CleanupFailed {
                primary: Some(failure),
                ..
            } => match failure.cause {
                ProfileStartupCause::ChildExit => Self::HANDSHAKE_CHILD_EXIT,
                ProfileStartupCause::PipeClosed => Self::HANDSHAKE_PIPE_CLOSED,
                ProfileStartupCause::DeadlineExpired => Self::HANDSHAKE_DEADLINE,
            },
            LaunchReadinessError::CleanupFailed {
                primary: None,
                stage,
            } => match stage {
                ReadinessCleanupStage::Reap => Self::REAP,
                ReadinessCleanupStage::Rollback => Self::ROLLBACK,
                ReadinessCleanupStage::JournalFinalization => Self::RECORD_TERMINALIZATION,
            },
        }
    }
}

impl From<&crate::browser_launch_readiness::AttestedReadinessError> for Stage {
    fn from(error: &crate::browser_launch_readiness::AttestedReadinessError) -> Self {
        use crate::browser_launch_readiness::AttestedReadinessError;
        match error {
            AttestedReadinessError::Readiness(error) => Self::from(error),
            AttestedReadinessError::AttestedLaunch(error)
            | AttestedReadinessError::CleanupFailed { primary: error, .. } => Self::from(error),
        }
    }
}

impl<S: JournalStorage> DurableLaunchJournal<S> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn settle_unreleased_attempt(&mut self, intent: super::LaunchIntentHandle) -> bool {
        let sequence = intent.sequence();
        // A recorded image mismatch has already terminalized the attempt.
        self.core.classify(sequence).is_none() || self.terminalize_recovered(sequence).is_some()
    }

    /// Consume one active record the way startup recovery consumes a record
    /// whose browser is proven gone. `None` when it was not active or the
    /// terminal record could not be written.
    pub fn terminalize_recovered(&mut self, sequence: u64) -> Option<RecoveryAction> {
        self.core
            .recover_record(sequence)
            .map(|recovered| recovered.recovery_action)
    }

    pub(super) fn recover_with_stage(
        &mut self,
        sequence: u64,
        stage: Stage,
    ) -> Option<RecoveryAction> {
        let action = self.terminalize_recovered(sequence)?;
        if action == RecoveryAction::Cancelled {
            stage.record();
        }
        Some(action)
    }
}
