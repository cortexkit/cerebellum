//! Outcome and dispatch evidence returned by a nested tool handler.

use cerebellum_core::private_content::ReplyPlane;
use cerebellum_permissions::ability_grants::GuardRefusal;
use serde_json::Value;
use subc_protocol::ErrorBody;

#[derive(Debug)]
pub(crate) enum SeamOutcome {
    Reply {
        value: Value,
        plane: Option<ReplyPlane>,
    },
    RouteError(ErrorBody),
    Suppressed,
    OutOfReach,
    #[allow(
        dead_code,
        reason = "the packaged bridge will forward the refusal reason"
    )]
    GuardRefused(GuardRefusal),
}

impl SeamOutcome {
    pub(crate) fn reply(value: Value, plane: Option<ReplyPlane>) -> Self {
        Self::Reply { value, plane }
    }

    pub(crate) fn error(code: &str, message: impl Into<String>) -> Self {
        Self::RouteError(ErrorBody {
            code: code.to_owned(),
            message: message.into(),
            detail: None,
        })
    }
}

pub(crate) struct SeamResult {
    #[allow(dead_code, reason = "the packaged bridge will count acting blocks")]
    pub(crate) dispatched: bool,
    pub(crate) outcome: SeamOutcome,
}
