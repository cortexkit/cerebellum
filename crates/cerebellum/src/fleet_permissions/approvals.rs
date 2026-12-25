//! What this program asks of Approvals: whether a mere tap may allow something here.
//!
//! A phone or an app can sign an everyday permission without checking who holds it.
//! The person decides for each computer whether that is enough, in the settings of
//! Approvals.

use std::path::PathBuf;
use std::time::Duration;

use cortexkit_fleet_guard::Tap;
use serde_json::Value;

use super::carrier::Later;
use super::Fleet;
use crate::login_capture::vault::{ClaustrumVault, CookieVault};

const REQUEST: &[u8] = br#"{"method":"consent.card_check","params":{}}"#;

/// A delivery waits for the answer. Without one the permission waits, and Connected
/// Devices delivers it again.
const LIMIT: Duration = Duration::from_millis(crate::budgets::SHARED_TAP_SETTING_MS);

pub(crate) trait Approvals: Send + Sync {
    /// The reply as it came. `None` when nobody answered or the call was refused, as
    /// by a version that has no such setting.
    fn card_check(&self) -> Later<'_, Option<Value>>;
}

pub(crate) struct RunningApprovals(ClaustrumVault);

impl RunningApprovals {
    pub(crate) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self(ClaustrumVault::management(
            connection_file,
            module_id,
            "cingulate",
        ))
    }
}

impl Approvals for RunningApprovals {
    fn card_check(&self) -> Later<'_, Option<Value>> {
        Box::pin(async move {
            let mut route = self.0.open().await.ok()?;
            serde_json::from_slice(&route.call(REQUEST).await.ok()?).ok()
        })
    }
}

impl Fleet {
    /// Ask now. The person can change the setting at any time and nobody says so, so
    /// an earlier answer must never let a permission count.
    pub(super) async fn ask_whether_a_tap_is_enough(&self) -> Tap {
        let Some(approvals) = self.approvals.get() else {
            return Tap::Unknown;
        };
        let reply = tokio::time::timeout(LIMIT, approvals.card_check()).await;
        let reply = reply.ok().flatten().unwrap_or_default();
        match reply["result"]["card_check"].as_str() {
            Some("tap") => Tap::Allowed,
            Some("tap_and_check") => Tap::NeedsCheck,
            _ => Tap::Unknown,
        }
    }
}
