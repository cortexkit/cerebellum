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
        // Only an answer meets this one.
        AgentGrantStoreError::RemovalsUnread => "standing_grant_store_unreadable",
    }
}

/// Added when some of the access also counts on the person's other computers.
const OTHER_COMPUTERS_REMAIN: &str = "This access is revoked on this computer only. The person can revoke it on their other computers under Permissions.";

/// What `own` gives up in the browser that agents have for themselves. The holder is known by
/// name, so a site can be closed for it also while nobody can say what is shared for the site.
pub(crate) async fn revoke_own_rows(
    store: &AgentGrants,
    target: &RevokeTarget,
    own: &GrantHolder,
) -> Value {
    let mine = |holder: &GrantHolder| holder == own;
    revoke(store, BrowserTarget::AgentProfile, target, mine, Some(own)).await
}

pub(crate) async fn revoke_rows(
    store: &AgentGrants,
    browser_target: BrowserTarget,
    target: &RevokeTarget,
    holder: impl Fn(&GrantHolder) -> bool,
) -> Value {
    revoke(store, browser_target, target, holder, None).await
}

/// `own` is the holder, if it's one that can be named.
async fn revoke(
    store: &AgentGrants,
    browser_target: BrowserTarget,
    target: &RevokeTarget,
    holder: impl Fn(&GrantHolder) -> bool,
    own: Option<&GrantHolder>,
) -> Value {
    if let Some(error) = store.store_error() {
        let remedy = store.pending_recovery_remedy().unwrap_or(
            "The file with the saved website permissions can't be read. Tell the person to repair or remove it, then to restart Browser and Computer Use with `ck module restart cerebellum`.",
        );
        return json!({"outcome":"store_unavailable","revoked":0,"reason":reason(&error),"remedy":remedy});
    }
    let given_up = |of: &GrantHolder, subject: &GrantSubject| {
        holder(of)
            && match target {
                RevokeTarget::Everything => true,
                RevokeTarget::Origin(origin) => *subject == GrantSubject::Origin(origin.clone()),
                RevokeTarget::Domain(domain) => *subject == GrantSubject::Domain(domain.clone()),
            }
    };
    let matches = |row: &AgentGrant| {
        row.browser_target == Some(browser_target) && given_up(&row.holder, &row.subject)
    };
    let ids = match store.revoke_matching(store.now_ms(), matches) {
        Ok(ids) => ids,
        Err(error) => {
            let remedy = store.pending_recovery_remedy().unwrap_or(
                "the access is still in force; check the data directory is writable and retry",
            );
            return json!({"outcome":"revoke_failed","revoked":0,"reason":reason(&error),"remedy":remedy});
        }
    };
    // The rows of this computer alone are gone. Each refusal has its own way out, so it
    // isn't reported as a failed write.
    let not_removed = |local: usize, problem: Problem| {
        json!({
            "outcome":"revoke_failed",
            "revoked":local,
            "reason":problem.code(),
            "remedy":problem.message(),
        })
    };
    // A row for 30 minutes in the place of a signed permission goes only together with that
    // one.
    let stand_ins = match store.remove_stand_ins(matches).await {
        Ok(removed) => removed.count,
        Err(problem) => return not_removed(ids.len(), problem),
    };
    let local = ids.len() + stand_ins;
    let of_this_computer = || match local {
        0 => json!({"outcome":"nothing_to_revoke","revoked":0}),
        _ => json!({"outcome":"revoked","revoked":local}),
    };
    let of_a_worker = matches!(own, Some(GrantHolder::Worker { .. }));
    if browser_target == BrowserTarget::UserBrowser || of_a_worker {
        // No shared permission is about the person's own browser or for a worker.
        return of_this_computer();
    }
    let site = match target {
        RevokeTarget::Everything => None,
        RevokeTarget::Origin(origin) => Some(GrantSubject::Origin(origin.clone())),
        RevokeTarget::Domain(domain) => Some(GrantSubject::Domain(domain.clone())),
    };
    let only = own.map(GrantHolder::agent_id).zip(site.as_ref());
    // The Fonso gives up what it may do here. What the person allowed on their other
    // computers stays.
    match store.remove_shared_here(given_up, only).await {
        Ok(shared) if shared.count + stand_ins > 0 => json!({
            "outcome":"revoked",
            "revoked":local + shared.count,
            "remedy": OTHER_COMPUTERS_REMAIN,
        }),
        Ok(_) => of_this_computer(),
        Err(problem) => not_removed(local, problem),
    }
}
