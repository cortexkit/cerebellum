use serde_json::{json, Value};

use crate::{
    ability_catalog::wording::{refusal_text, TURN_ON_REMEDY},
    ability_grants::{GuardRefusal, StoreError},
    private_content::Source,
};

const ACTED_REMEDY: &str = "Earlier steps may already have run; check before calling again.";

#[derive(Debug)]
pub(crate) enum Failure {
    Reply(Value),
    CommitInProgress,
    Stopped,
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::CatalogCommitting => Self::CommitInProgress,
            _ => refusal(error.code()),
        }
    }
}

impl From<GuardRefusal> for Failure {
    fn from(reason: GuardRefusal) -> Self {
        match reason.code() {
            "ability_grant_required" => grant_required(),
            "cancelled" => Self::Stopped,
            code => refusal(code),
        }
    }
}

pub(crate) fn refusal(outcome: &str) -> Failure {
    Failure::Reply(match refusal_text(outcome) {
        Some(text) => json!({"outcome": outcome, "message": text.message, "remedy": text.remedy}),
        None => json!({"outcome": outcome}),
    })
}

pub(crate) fn grant_required() -> Failure {
    Failure::Reply(json!({"outcome": "ability_grant_required", "remedy": TURN_ON_REMEDY}))
}

#[derive(Default)]
pub(crate) struct Progress {
    pub(crate) host_calls: u32,
    pub(crate) acted: bool,
    /// Sources of the private content this call delivered, to the caller or to
    /// a guest whose reply can repeat it. Kept with the recorded reply so a
    /// repeated delivery marks its receiver too.
    pub(crate) private_sources: Vec<Source>,
}

impl Progress {
    pub(crate) fn annotate_failure(&self, reply: &mut Value) {
        if self.host_calls != 0 {
            reply["ability_progress"] = json!({"host_calls": self.host_calls, "acted": self.acted});
            if self.acted {
                reply["remedy"] = json!(ACTED_REMEDY);
            }
        }
    }
}

#[cfg(any(ability_package_host_reviewed, test))]
fn cap(text: &str) -> String {
    text.chars().take(256).collect()
}

#[cfg(any(ability_package_host_reviewed, test))]
pub(crate) fn guest_failed(code: &str, message: &str) -> Failure {
    Failure::Reply(json!({"outcome": "ability_failed", "detail": {
        "code": cap(code), "message": cap(message),
    }}))
}

#[cfg(ability_package_host_reviewed)]
pub(super) mod packaged;
