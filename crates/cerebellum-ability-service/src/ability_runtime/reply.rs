use serde_json::{json, Value};

use crate::{
    ability_catalog::wording::{refusal_text, TURN_ON_REMEDY},
    ability_grants::{GuardRefusal, StoreError},
};

const ACTED_REMEDY: &str = "Earlier steps may already have run; check before calling again.";
const MAIL_ACTED_CAUTION: &str = "Earlier steps may already have run.";

#[derive(Debug)]
pub enum Failure {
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
pub struct Progress {
    pub(crate) host_calls: u32,
    pub(crate) acted: bool,
}

impl Progress {
    #[cfg(any(test, ability_fixtures))]
    pub fn host_calls(&self) -> u32 {
        self.host_calls
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn acted(&self) -> bool {
        self.acted
    }

    /// Word a stopped guest's mail reply using the arbiter's recorded progress.
    pub fn annotate_stopped_mail(host_calls: u32, acted: bool, reply: &mut Value) {
        Self { host_calls, acted }.annotate_mail_failure(reply);
    }

    pub(crate) fn annotate_mail_failure(&self, reply: &mut Value) {
        self.annotate_progress(reply);
        if self.acted {
            let body = reply.as_object_mut().expect("typed refusal");
            body.remove("retryable");
            body.insert("remedy".into(), json!(MAIL_ACTED_CAUTION));
        }
    }

    fn annotate_progress(&self, reply: &mut Value) {
        if self.host_calls != 0 {
            reply["ability_progress"] = json!({"host_calls": self.host_calls, "acted": self.acted});
        }
    }

    pub fn annotate_failure(&self, reply: &mut Value) {
        self.annotate_progress(reply);
        if self.host_calls != 0 && self.acted {
            reply["remedy"] = json!(match reply["remedy"].as_str() {
                Some(remedy) => format!("{ACTED_REMEDY} {remedy}"),
                None => ACTED_REMEDY.into(),
            });
        }
    }
}

#[cfg(ability_package_host_reviewed)]
fn cap(text: &str) -> String {
    text.chars().take(256).collect()
}

pub fn guest_text(text: &str) -> String {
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

#[cfg(any(ability_package_host_reviewed, test, ability_fixtures))]
pub fn guest_failed(code: &str, message: &str) -> Failure {
    Failure::Reply(json!({"outcome": "ability_failed", "detail": {
        "code": guest_text(code), "message": guest_text(message),
    }}))
}

#[cfg(ability_package_host_reviewed)]
pub mod packaged;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_command_c8_and_c11_progress_cautions_without_advising_a_retry() {
        let progress = Progress {
            host_calls: 2,
            acted: true,
        };
        let unknown = GuardRefusal::MailLimitUnknown { retryable: true };
        for reason in [unknown, GuardRefusal::Deadline] {
            let Failure::Reply(mut mail) = reason.into() else {
                panic!("typed refusal")
            };
            progress.annotate_mail_failure(&mut mail);
            assert_eq!(mail["outcome"], reason.code());
            assert_eq!(
                mail["ability_progress"],
                json!({"host_calls":2,"acted":true})
            );
            assert_eq!(mail["remedy"], "Earlier steps may already have run.");
            assert!(mail.get("retryable").is_none());
        }

        let Failure::Reply(mut calendar) = GuardRefusal::Deadline.into() else {
            panic!("typed refusal")
        };
        let wording = calendar["remedy"].as_str().unwrap().to_owned();
        progress.annotate_failure(&mut calendar);
        assert_eq!(calendar["remedy"], format!("{ACTED_REMEDY} {wording}"));
    }
}
