use serde::Serialize;

use super::State;
use crate::mail_address::assigned::MissingPermission;
use crate::mail_address::batches::{NotNow, Refusal, Reply};

pub(super) fn result<T: Serialize>(value: T) -> Vec<u8> {
    #[derive(Serialize)]
    struct Envelope<T> {
        result: T,
    }
    encode(Envelope { result: value })
}

fn encode<T: Serialize>(value: T) -> Vec<u8> {
    serde_json::to_vec(&value).expect("fixed Mail reply serializes")
}

#[derive(Serialize)]
struct Error<D> {
    code: &'static str,
    message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<D>,
}

fn failure<D: Serialize>(error: Error<D>) -> Vec<u8> {
    #[derive(Serialize)]
    struct Envelope<D> {
        error: Error<D>,
    }
    encode(Envelope { error })
}

pub(crate) fn error(code: &'static str, message: &'static str) -> Vec<u8> {
    failure::<()>(Error {
        code,
        message,
        detail: None,
    })
}

pub(crate) fn source_unavailable(state: State) -> Vec<u8> {
    #[derive(Serialize)]
    struct Detail {
        retryable: bool,
        reason: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        permission: Option<&'static str>,
    }
    let Code {
        code, permission, ..
    } = state.into();
    failure(Error {
        code: "source_unavailable",
        message: "Apple Mail can't be read right now. Try again in a few minutes.",
        detail: Some(Detail {
            retryable: true,
            reason: code,
            permission,
        }),
    })
}

#[derive(Serialize)]
pub(super) struct Code {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    permission: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permission_state: Option<MissingPermission>,
}

impl Code {
    pub(super) fn page(state: State) -> Self {
        let mut code = Self::from(state);
        if let State::PermissionMissing(permission) = state {
            code.permission_state = permission;
        }
        code
    }
}

impl From<State> for Code {
    fn from(state: State) -> Self {
        let code = match state {
            State::Starting => "starting",
            State::Ok => "ok",
            State::MailClosed => "mail_closed",
            State::PermissionMissing(_) => "permission_missing",
            State::SignInNeeded => "sign_in_needed",
            State::FonsoElsewhere => "fonso_elsewhere",
            State::Pending => "pending",
            State::ClockWrong => "clock_wrong",
            State::Unknown => "unknown",
        };
        Self {
            code,
            permission: matches!(state, State::PermissionMissing(_)).then_some("automation"),
            permission_state: None,
        }
    }
}

pub(crate) fn avoided() -> Vec<u8> {
    not_now(State::Unknown)
}

pub(crate) fn not_now(state: State) -> Vec<u8> {
    result(NoticeResult::NotNow {
        outcome: "not_now",
        state: state.into(),
    })
}

pub(super) fn changed_since_review() -> Vec<u8> {
    error(
        "changed_since_review",
        "The warning changed. Read the current warning before confirming it.",
    )
}

#[derive(Serialize)]
#[serde(untagged)]
enum NoticeResult {
    Batch {
        outcome: &'static str,
        position: String,
        batch_ref: String,
        count: usize,
        checked_at_ms: u64,
    },
    Nothing {
        outcome: &'static str,
        position: Option<String>,
        more: bool,
    },
    NotNow {
        outcome: &'static str,
        state: Code,
    },
    Changed {
        outcome: &'static str,
        state: Changed,
        batch_ref: String,
        position: String,
    },
}

#[derive(Serialize)]
struct Changed {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

pub(in crate::mail_address) fn notice(reply: Result<Reply, Refusal>) -> Vec<u8> {
    result(match reply {
        Ok(Reply::Batch {
            position,
            batch_ref,
            count,
            checked_at_ms,
        }) => NoticeResult::Batch {
            outcome: "batch",
            position,
            batch_ref,
            count,
            checked_at_ms,
        },
        Ok(Reply::Nothing { position, more }) => NoticeResult::Nothing {
            outcome: "nothing",
            position,
            more,
        },
        Ok(Reply::NotNow(NotNow::BatchChanged {
            revision,
            position,
            batch_ref,
        })) => NoticeResult::Changed {
            outcome: "not_now",
            state: Changed {
                code: "batch_changed",
                revision: revision.map(|value| value.to_string()),
            },
            batch_ref,
            position,
        },
        Ok(Reply::NotNow(NotNow::PositionReset)) => NoticeResult::NotNow {
            outcome: "not_now",
            state: Code {
                code: "position_reset",
                permission: None,
                permission_state: None,
            },
        },
        Err(Refusal::SettlementRefused) => {
            return error(
                "settlement_refused",
                "The earlier notice could not be confirmed. Check this assignment again.",
            )
        }
        Err(Refusal::WrongBinding | Refusal::StaleRevision) => {
            return error(
                "assignment_not_current",
                "Read the current assignment before checking this address.",
            )
        }
        Err(Refusal::WrongRequest) => {
            return error("invalid_request", "Check the mail notice request.")
        }
        Ok(Reply::NotNow(NotNow::Unavailable)) | Err(_) => return avoided(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_envelopes_keep_recorded_wire_order() {
        assert_eq!(notice(Ok(Reply::Batch {
            position: "pos-7".into(), batch_ref: "batch-a".into(), count: 2, checked_at_ms: 1798586540000,
        })), br#"{"result":{"outcome":"batch","position":"pos-7","batch_ref":"batch-a","count":2,"checked_at_ms":1798586540000}}"#);
        assert_eq!(
            notice(Ok(Reply::Nothing {
                position: Some("pos-9".into()),
                more: true
            })),
            br#"{"result":{"outcome":"nothing","position":"pos-9","more":true}}"#
        );
        assert_eq!(notice(Ok(Reply::NotNow(NotNow::BatchChanged {
            revision: None, position: "pos-7".into(), batch_ref: "batch-a".into(),
        }))), br#"{"result":{"outcome":"not_now","state":{"code":"batch_changed"},"batch_ref":"batch-a","position":"pos-7"}}"#);
        assert_eq!(notice(Err(Refusal::StaleRevision)),
            br#"{"error":{"code":"assignment_not_current","message":"Read the current assignment before checking this address."}}"#);
    }
}
