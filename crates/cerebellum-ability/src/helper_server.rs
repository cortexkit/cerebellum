//! Wire contract and synchronous dispatcher for the out-of-process ability helpers.

mod choices;
mod dispatch;
mod framing;
pub mod pim_changes;
#[cfg(unix)]
mod unix;

pub use dispatch::{Clock, Server, Setup, Store, SystemClock, STORE_LIMIT};
pub use framing::{Transport, IDLE_LIMIT, REPLY_MAX, REQUEST_MAX};
#[cfg(unix)]
pub use unix::UnixTransport;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Token;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionStatus {
    Granted,
    Undecided,
    Denied,
    Restricted,
    WriteOnly,
    PermissionMissing,
    SourceMissing,
    FormatUnrecognized,
}

impl PermissionStatus {
    pub fn unavailable_reason(self) -> Option<&'static str> {
        match self {
            Self::Granted => None,
            Self::Undecided
            | Self::Denied
            | Self::Restricted
            | Self::WriteOnly
            | Self::PermissionMissing => Some("permission_missing"),
            Self::SourceMissing => Some("source_missing"),
            Self::FormatUnrecognized => Some("format_unrecognized"),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TokenStatus {
    pub token: Token,
    pub status: PermissionStatus,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status {
        tokens: Vec<Token>,
    },
    Setup {
        token: Token,
    },
    /// Result choices may include an `account` string for label disambiguation.
    Choices {
        token: Token,
        key: String,
        limit: Option<usize>,
        cursor: Option<String>,
        /// Ids already saved for this token when they are addresses. The
        /// listing always includes them, whatever it leaves out to stay
        /// within its size.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        saved: Vec<String>,
    },
    Call {
        token: Token,
        op: String,
        args: Value,
        scope: Value,
    },
    Proceed,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Hello { build_commit: String },
    Status { tokens: Vec<TokenStatus> },
    Prompting,
    Setup { status: PermissionStatus },
    Result { value: Value },
    Error { code: ErrorCode },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    AbilityScopeStale,
    AbilityItemNotFound,
    AbilitySourceTimeout,
    AbilitySourceFailed,
    HelperUnverified,
}
