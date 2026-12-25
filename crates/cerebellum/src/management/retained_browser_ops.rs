//! `browser.revoke_access` removes the `AgentGrants` rows that authorize browser
//! actions, with the reply fields it had when they lived in a store of their own.

use crate::agent_grants::{
    AgentGrant, AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder, GrantSubject,
};
use crate::browser_standing_grants::RevokeTarget;
use crate::fleet_permissions::Problem;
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

/// Added when some of the access also counts on the person's other computers.
const OTHER_COMPUTERS_REMAIN: &str = "This access is removed on this computer only. The person can remove it on their other computers under Permissions.";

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
    let matches = |row: &AgentGrant| {
        holder(&row.holder)
            && row.browser_target == Some(browser_target)
            && match target {
                RevokeTarget::Everything => true,
                RevokeTarget::Origin(origin) => row.subject == GrantSubject::Origin(origin.clone()),
                RevokeTarget::Domain(domain) => row.subject == GrantSubject::Domain(domain.clone()),
            }
    };
    let result = store
        .revoke_matching(store.now_ms(), matches)
        .and_then(|ids| {
            // The Fonso gives up what it may do here. What the person allowed on
            // their other computers stays.
            let shared = store
                .remove_shared_here(|row| matches(row.terms()))
                .map_err(|problem| match problem {
                    Problem::Unusable(_) => AgentGrantStoreError::Unreadable {
                        detail: problem.message().into(),
                    },
                    _ => AgentGrantStoreError::WriteFailed {
                        detail: problem.message().into(),
                    },
                })?;
            Ok((ids.len() + shared.count, shared.count))
        });
    match result {
        Ok((0, _)) => json!({"outcome":"nothing_to_revoke","revoked":0}),
        Ok((revoked, 0)) => json!({"outcome":"revoked","revoked":revoked}),
        Ok((revoked, _)) => json!({
            "outcome":"revoked",
            "revoked":revoked,
            "remedy": OTHER_COMPUTERS_REMAIN,
        }),
        Err(error) => {
            let remedy = store.pending_recovery_remedy().unwrap_or(
                "the access is still in force; check the data directory is writable and retry",
            );
            json!({"outcome":"revoke_failed","revoked":0,"reason":reason(&error),"remedy":remedy})
        }
    }
}
