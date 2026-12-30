use serde_json::{json, Value};

use crate::{
    ability_catalog::wording::{refusal_text, TURN_ON_REMEDY},
    ability_grants::{GuardRefusal, StoreError},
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
        if matches!(reason, GuardRefusal::MailLimitUnknown { retryable: true }) {
            return Self::Reply(json!({"outcome": reason.code(), "retryable": true}));
        }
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

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Progress {
    pub(crate) host_calls: u32,
    pub(crate) acted: bool,
}

impl Progress {
    pub(crate) fn annotate_mail_failure(&self, reply: &mut Value) {
        if self.acted {
            let body = reply.as_object_mut().expect("typed refusal");
            body.remove("retryable");
            body.remove("remedy");
        }
        self.annotate_failure(reply);
    }

    pub(crate) fn annotate_failure(&self, reply: &mut Value) {
        if self.host_calls != 0 {
            reply["ability_progress"] = json!({"host_calls": self.host_calls, "acted": self.acted});
            if self.acted {
                reply["remedy"] = json!(match reply["remedy"].as_str() {
                    Some(remedy) => format!("{ACTED_REMEDY} {remedy}"),
                    None => ACTED_REMEDY.into(),
                });
            }
        }
    }
}

#[cfg(ability_package_host_reviewed)]
fn cap(text: &str) -> String {
    text.chars().take(256).collect()
}

pub(crate) fn guest_text(text: &str) -> String {
    text.chars()
        .take(256)
        .filter(|&c| !cerebellum_ability::label::is_invisible(c))
        .filter_map(|c| {
            if c.is_whitespace() {
                Some(' ')
            } else if c.is_control() {
                None
            } else {
                Some(c)
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(any(ability_package_host_reviewed, test))]
pub(crate) fn guest_failed(code: &str, message: &str) -> Failure {
    Failure::Reply(json!({"outcome": "ability_failed", "detail": {
        "code": guest_text(code), "message": guest_text(message),
    }}))
}

#[cfg(ability_package_host_reviewed)]
pub(super) mod packaged;
