//! The person's browser has its own target in the shared store. A granting
//! answer to a UserBrowserSite permission card must never upgrade the row for
//! the same site in the agent's browser profile.

use super::{refusal, Context, InvocationGrant, PeerScope};
use crate::agent_grants::{BrowserTarget, GrantDemand, GrantHolder};
use crate::cingulate_client::{desk::RaisedCard, wire::Record};
use serde_json::Value;

pub(super) fn revoke_access(
    store: &crate::agent_grants::AgentGrants,
    holder: Option<GrantHolder>,
    target: &crate::browser_standing_grants::RevokeTarget,
) -> Value {
    let Some(holder) = holder else {
        return serde_json::json!({"outcome":"nothing_to_revoke","revoked":0});
    };
    crate::management::retained_browser_ops::revoke_rows(
        store,
        BrowserTarget::UserBrowser,
        target,
        |row_holder| row_holder == &holder,
    )
}

impl Context<'_> {
    pub(super) fn record_agent_answer(
        &self,
        mut grant: InvocationGrant,
        expected: &RaisedCard,
        record: &Record,
        peer: PeerScope,
    ) -> Result<InvocationGrant, Value> {
        let holder = crate::permission_scope::minting_holder(self.facts)
            .ok_or_else(|| refusal("agent_not_attested"))?;
        let store = self.planes.management.agent_grants();
        if expected
            .lifecycle
            .user_browser_grant
            .as_ref()
            .is_none_or(|intent| intent.holder != holder || intent.origin != grant.origin)
        {
            return Err(refusal("unrecognized_answer"));
        }
        let desk = &self.planes.consent;
        if !desk
            .settle_website(expected, record, store, false)
            .map_err(|_| refusal("grant_storage_unavailable"))?
        {
            desk.note_website_answer(expected, record);
            let _ = desk.mark_applied(&expected.elicitation_id);
            return Err(refusal("grant_not_recorded"));
        }
        let used = crate::grant_revokes::IN_CALL_ANSWER
            .sync_scope(expected.elicitation_id.clone(), || {
                store.authorize_filtered(
                    &holder,
                    GrantDemand::Browser {
                        target: BrowserTarget::UserBrowser,
                        origin: grant.origin.clone(),
                        severity: grant.severity,
                        hazards: grant.hazards.clone(),
                    },
                    |row| {
                        peer.permits(row) && row.elicitation_ref() == Some(&expected.elicitation_id)
                    },
                )
            })
            .ok_or_else(|| refusal("grant_not_recorded"))?;
        crate::grant_enforcement::track(&used);
        grant.authorizing_row = Some(used);
        Ok(grant)
    }
}
