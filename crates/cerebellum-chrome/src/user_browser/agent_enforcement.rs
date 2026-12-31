//! The person's browser has its own target in the shared store. A granting
//! answer to a UserBrowserSite permission card must never upgrade the row for
//! the same site in the agent's browser profile.

use super::{refusal, Context, InvocationGrant, PeerScope};
use cerebellum_permissions::agent_grants::{
    BrowserTarget, ClassificationUpgrade, ClassificationUse, GrantDemand, GrantHolder, GrantUse,
};
use cerebellum_permissions::authorization::{HazardClass, Severity};
use cerebellum_permissions::cingulate_client::{desk::RaisedCard, wire::Record};
use serde_json::Value;
use std::{collections::BTreeSet, sync::Arc};

pub enum SiteUse<'a> {
    Ordinary,
    Classification,
    Upgrade(Option<&'a Arc<ClassificationUse>>),
}

impl SiteUse<'_> {
    pub(super) fn track(&self, grant: &mut InvocationGrant, used: GrantUse) {
        if matches!(self, Self::Classification) {
            grant.classification =
                cerebellum_permissions::grant_enforcement::track_classification(&used);
        } else {
            cerebellum_permissions::grant_enforcement::track(&used);
        }
        grant.authorizing_row = Some(used);
    }

    pub(super) fn hold(
        &self,
        context: &Context<'_>,
        grant: &InvocationGrant,
        expected: &RaisedCard,
    ) -> Option<Arc<ClassificationUpgrade>> {
        let Self::Upgrade(Some(read)) = self else {
            return None;
        };
        context.planes.consent.hold_website_classification(
            expected,
            context.planes.agent_grants,
            read,
            GrantDemand::Browser {
                target: BrowserTarget::UserBrowser,
                origin: grant.origin.clone(),
                severity: grant.severity,
                hazards: grant.hazards.clone(),
            },
            context.cancel.clone(),
        )
    }
}

pub(super) async fn revoke_access(
    store: &cerebellum_permissions::agent_grants::AgentGrants,
    holder: Option<GrantHolder>,
    target: &cerebellum_permissions::browser_standing_grants::RevokeTarget,
) -> Value {
    let Some(holder) = holder else {
        return serde_json::json!({"outcome":"nothing_to_revoke","revoked":0});
    };
    cerebellum_permissions::retained_browser_ops::revoke_rows(
        store,
        BrowserTarget::UserBrowser,
        target,
        |row_holder| row_holder == &holder,
    )
    .await
}

impl Context<'_> {
    pub(super) fn grant_answer_refusal(&self, reason: &str, remedy: &str) -> Value {
        let mut reply = refusal(reason);
        reply["remedy"] = serde_json::json!(remedy);
        if let Some(store) = self.planes.websites.unified_agent_grants() {
            cerebellum_permissions::permission_cards::finalize_known_grant_reply(&mut reply, store);
        }
        reply
    }

    pub(super) async fn authorize_with_peer(
        &self,
        origin: &str,
        severity: Severity,
        hazards: BTreeSet<HazardClass>,
        peer: PeerScope,
    ) -> Result<InvocationGrant, Value> {
        self.authorize_site(origin, severity, hazards, peer, SiteUse::Ordinary)
            .await
    }

    pub(super) fn record_agent_answer(
        &self,
        mut grant: InvocationGrant,
        expected: &RaisedCard,
        record: &Record,
        peer: PeerScope,
        usage: SiteUse<'_>,
    ) -> Result<InvocationGrant, Value> {
        let holder = cerebellum_permissions::permission_scope::minting_holder(self.facts)
            .ok_or_else(|| refusal("agent_not_attested"))?;
        let store = self.planes.agent_grants;
        if expected
            .lifecycle
            .user_browser_grant
            .as_ref()
            .is_none_or(|intent| intent.holder != holder || intent.origin != grant.origin)
        {
            return Err(refusal("unrecognized_answer"));
        }
        let desk = self.planes.consent;
        if !desk
            .settle_website(expected, record, store, false)
            .map_err(|_| {
                if !store.revoke_drain.ready() {
                    // The answer stays for the next call.
                    return self.grant_answer_refusal(
                        "grant_not_recorded",
                        cerebellum_permissions::computer_grants::ANSWER_NOT_SAVED,
                    );
                }
                let mut reply = refusal("grant_storage_unavailable");
                cerebellum_permissions::permission_cards::apply_pending_grant_recovery_remedy(
                    &mut reply, store,
                );
                reply
            })?
        {
            desk.note_website_answer(expected, record);
            let _ = desk.mark_applied(&expected.elicitation_id);
            return Err(refusal("grant_not_recorded"));
        }
        let used = cerebellum_permissions::grant_revokes::IN_CALL_ANSWER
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
        usage.track(&mut grant, used);
        Ok(grant)
    }
}
