use serde_json::{json, Value};

use crate::ability_grants::{GuardRefusal, StoreError};

const GRANT_REMEDY: &str = "Turn on this ability for this Alfonso on the Alfonso's settings page.";
const ACTED_REMEDY: &str = "Earlier steps may already have run; check before calling again.";

#[derive(Debug)]
pub(crate) enum Failure {
    Reply(Value),
    Stopped,
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        refusal(error.code())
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
    Failure::Reply(json!({"outcome": outcome}))
}

pub(crate) fn grant_required() -> Failure {
    Failure::Reply(json!({"outcome": "ability_grant_required", "remedy": GRANT_REMEDY}))
}

#[derive(Default)]
pub(crate) struct Progress {
    pub(crate) host_calls: u32,
    pub(crate) acted: bool,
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

#[cfg(any(feature = "test-support", test))]
fn cap(text: &str) -> String {
    text.chars().take(256).collect()
}

#[cfg(any(feature = "test-support", test))]
pub(crate) fn guest_failed(code: &str, message: &str) -> Failure {
    Failure::Reply(json!({"outcome": "ability_failed", "detail": {
        "code": cap(code), "message": cap(message),
    }}))
}

#[cfg(feature = "test-support")]
pub(super) mod packaged;
