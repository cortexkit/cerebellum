//! The notice's texts and its way to Agent Coordination.
//!
//! Each message gets a route of its own that ends with the answer. No
//! connection stays open, because a question comes a few times a month.

use std::path::PathBuf;
use std::time::Duration;

use cerebellum_core::principal::SESSION_CALLER_MODULE_ID as AGENT_COORDINATION;
use serde_json::{json, Value};

use crate::login_capture::vault::{BoxFuture, ClaustrumVault, CookieVault, VaultReachError};

/// The product owner hasn't approved these two texts yet.
const TITLE: &str = "Your Mac asks for a permission";
const WHAT_TO_DO: &str = " Answer it at the Mac. Work that needs it waits until then.";

/// Always the same key, because macOS shows one question at a time. A person
/// mutes these notices by the part before the colon.
///
/// A notice under a key that is still open only changes its text and alerts
/// nobody. So the notice of one window has to be taken back before the next
/// window gets one.
pub(super) const KEY: &str = "os-permission:window";

/// The answer for a key without a notice.
const NOT_FOUND: &str = "notice.not_found";

/// How long one message may take, from the connection to the answer. Agent
/// Coordination may have to be started for it.
const SEND_LIMIT: Duration = Duration::from_secs(15);

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(super) enum Message {
    Post {
        window: u64,
        /// Random and the same for a second try, so that a message that
        /// arrived although its answer was lost isn't shown twice.
        client_id: String,
        /// macOS's sentence, put together again from its table.
        sentence: String,
    },
    Resolve,
}

impl Message {
    pub(super) fn request(&self) -> Value {
        match self {
            Self::Post {
                client_id,
                sentence,
                window: _,
            } => json!({"method": "notice.post", "params": {
                "title": TITLE,
                "body": format!("{sentence}{WHAT_TO_DO}"),
                // Alerts at once. Agent Coordination allows three an hour and
                // makes the next ones quieter.
                "severity": "urgent",
                "key": KEY,
                "client_id": client_id,
            }}),
            Self::Resolve => json!({"method": "notice.resolve", "params": {"key": KEY}}),
        }
    }

    /// Whether `reply` says that this is done. A notice that is already
    /// resolved gets an ordinary result.
    pub(super) fn done(&self, reply: &[u8]) -> bool {
        let Ok(reply) = serde_json::from_slice::<Value>(reply) else {
            return false;
        };
        if reply["result"].is_object() {
            return true;
        }
        let code = reply["error"]["code"]
            .as_str()
            .or_else(|| reply["code"].as_str());
        self.done_by_refusal(code)
    }

    fn done_by_refusal(&self, code: Option<&str>) -> bool {
        *self == Self::Resolve && code == Some(NOT_FOUND)
    }
}

/// The way to the person's phone.
pub(super) trait Phone: Send + Sync {
    /// Whether the message was taken.
    fn send(&self, message: &Message) -> BoxFuture<'static, bool>;
}

/// Agent Coordination, reached through the daemon this module runs under.
pub(super) struct AgentCoordination {
    connection_file: PathBuf,
    module_id: String,
}

impl AgentCoordination {
    pub(super) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self {
            connection_file,
            module_id,
        }
    }
}

impl Phone for AgentCoordination {
    fn send(&self, message: &Message) -> BoxFuture<'static, bool> {
        let route = ClaustrumVault::management(
            self.connection_file.clone(),
            self.module_id.clone(),
            AGENT_COORDINATION,
        );
        let message = message.clone();
        Box::pin(async move { send_on(&route, &message).await })
    }
}

/// Open a route, send, and close the route.
pub(super) async fn send_on(route: &dyn CookieVault, message: &Message) -> bool {
    let request = message.request().to_string();
    tokio::time::timeout(SEND_LIMIT, async {
        let mut route = route.open().await.ok()?;
        Some(match route.call(request.as_bytes()).await {
            Ok(reply) => message.done(&reply),
            Err(VaultReachError::CallFailed { code }) => message.done_by_refusal(code.as_deref()),
            Err(_) => false,
        })
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}
