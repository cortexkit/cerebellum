//! `browser.revoke_access` removes the `AgentGrants` rows that authorize browser
//! actions, with the reply fields it had when they lived in a store of their own.

use crate::agent_grants::{
    AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder, GrantSubject,
};
use crate::browser_standing_grants::RevokeTarget;
use serde_json::{json, Value};

fn reason(error: &AgentGrantStoreError) -> &'static str {
    match error {
        AgentGrantStoreError::Unreadable { .. } | AgentGrantStoreError::Legacy { .. } => {
            "standing_grant_store_unreadable"
        }
        AgentGrantStoreError::Corrupt { .. } => "standing_grant_store_corrupt",
        AgentGrantStoreError::UnknownVersion { .. } => "standing_grant_store_version_unknown",
        AgentGrantStoreError::WriteFailed { .. } => "standing_grant_store_write_failed",
        AgentGrantStoreError::NoMachineIdentity => "machine_identity_unavailable",
    }
}

pub(crate) fn revoke_rows(
    store: &AgentGrants,
    browser_target: BrowserTarget,
    target: &RevokeTarget,
    holder: impl Fn(&GrantHolder) -> bool,
) -> Value {
    if let Some(error) = store.store_error() {
        let remedy = store.pending_recovery_remedy().unwrap_or(
            "repair or remove the standing browser grant store file, then restart the module",
        );
        return json!({"outcome":"store_unavailable","revoked":0,"reason":reason(&error),"remedy":remedy});
    }
    let result = store.revoke_matching(store.now_ms(), |row| {
        holder(&row.holder)
            && row.browser_target == Some(browser_target)
            && match target {
                RevokeTarget::Everything => true,
                RevokeTarget::Origin(origin) => row.subject == GrantSubject::Origin(origin.clone()),
                RevokeTarget::Domain(domain) => row.subject == GrantSubject::Domain(domain.clone()),
            }
    });
    match result {
        Ok(ids) => {
            json!({"outcome":if ids.is_empty() {"nothing_to_revoke"} else {"revoked"},"revoked":ids.len()})
        }
        Err(error) => {
            let remedy = store.pending_recovery_remedy().unwrap_or(
                "the access is still in force; check the data directory is writable and retry",
            );
            json!({"outcome":"revoke_failed","revoked":0,"reason":reason(&error),"remedy":remedy})
        }
    }
}
