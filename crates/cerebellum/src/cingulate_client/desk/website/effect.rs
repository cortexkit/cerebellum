//! What a settled website answer did to the grant store, kept with its card.
//!
//! A person choosing an allow option, the answer being consumed, the
//! permission rows being installed and an action being dispatched are four
//! separate facts. This record holds only the third: which rows the answer
//! installed, or that a settled answer installed none. It is a record, never a
//! grant. Nothing reads it to authorize an action or to order answers, and a
//! timed permission it describes can end earlier than its recorded expiry,
//! for example when Browser and Computer Use restarts.
//!
//! The record is absent while an answer is pending, for cards settled by
//! older builds, and whenever the outcome is not known for certain, such as a
//! crash between consuming an answer and recording what its write did. It is
//! never guessed.

use super::super::{lock, website_kind, ConsentDesk, RaisedCard};
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject};
use crate::authorization::HazardClass;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum WebsiteEffect {
    /// The grant store accepted every row of the answer.
    Applied(AppliedWebsite),
    /// The answer settled without installing a usable row: it was declined,
    /// its timed permission had expired or lost its deadline before it could
    /// be written or while it was being written, the store refused the write,
    /// or the write failed.
    NotApplied,
}

/// The terms of the rows the grant store accepted, read from those rows
/// rather than from the request or from the current approval rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AppliedWebsite {
    pub(crate) target: BrowserTarget,
    pub(crate) scopes: Vec<WebsiteScope>,
    /// The highest severity tier the rows allow.
    pub(crate) ceiling: u8,
    pub(crate) hazards: BTreeSet<HazardClass>,
    pub(crate) started_at_ms: u64,
    /// The rows' wall-clock expiry. A timed permission can end sooner, for
    /// example when the service restarts. Absent for a permission with no
    /// expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) expires_no_later_than_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum WebsiteScope {
    /// One exact origin, including its scheme and any port.
    Origin(String),
    /// A domain and its subdomains.
    Domain(String),
    /// Every eligible public site.
    AllPublicSites,
}

impl WebsiteEffect {
    /// The effect of one answer's rows as the grant store accepted them.
    /// Returns `None` when the rows aren't one consistent website answer, so
    /// the outcome stays unknown instead of being summarized wrongly.
    pub(crate) fn applied(rows: &[AgentGrant]) -> Option<Self> {
        let first = rows.first()?;
        let target = first.browser_target?;
        let hazards: BTreeSet<_> = first.hazards.iter().copied().collect();
        let mut scopes = Vec::with_capacity(rows.len());
        for row in rows {
            if row.browser_target != Some(target)
                || row.max_level != first.max_level
                || row.granted_at_ms != first.granted_at_ms
                || row.expires_at_ms != first.expires_at_ms
                || row.hazards.iter().copied().collect::<BTreeSet<_>>() != hazards
            {
                return None;
            }
            scopes.push(match &row.subject {
                GrantSubject::Origin(origin) => WebsiteScope::Origin(origin.clone()),
                GrantSubject::Domain(domain) => WebsiteScope::Domain(domain.clone()),
                GrantSubject::AllSites => WebsiteScope::AllPublicSites,
                GrantSubject::App(_) | GrantSubject::WholeComputer => return None,
            });
        }
        Some(Self::Applied(AppliedWebsite {
            target,
            scopes,
            ceiling: first.max_level,
            hazards,
            started_at_ms: first.granted_at_ms,
            expires_no_later_than_ms: first.expires_at_ms,
        }))
    }
}

/// A registry written by a later build may hold an effect this build can't
/// read. Treat it as unknown rather than refusing the whole registry.
pub(crate) fn tolerant<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<WebsiteEffect>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

impl ConsentDesk {
    /// Record what the signed permission of a settled answer did. A card keeps the first
    /// note, so only whoever settles the answer may make it.
    pub(crate) fn note_enclosed(&self, record: &crate::cingulate_client::wire::Record) {
        use crate::fleet_permissions::Enclosed;
        let effect = match &record.enclosed {
            Some(Enclosed::InForce(rows)) => WebsiteEffect::applied(rows),
            Some(Enclosed::Refused | Enclosed::RemovedSince) => Some(WebsiteEffect::NotApplied),
            // The rows for 30 minutes are noted where they are written. A permission that only
            // waits can come into force at any moment, so nothing is known of it here.
            Some(Enclosed::ThirtyMinutes(_) | Enclosed::Later) | None => None,
        };
        if let Some((effect, card)) = effect.zip(self.raised(&record.elicitation_id)) {
            self.note_website_effect(&card, effect);
        }
    }

    /// Set the effect on the card `expected` names, in memory only; the
    /// caller's next registry save stores it. Returns whether it was set. A
    /// card keeps the first effect recorded for it, so a replayed or duplicate
    /// settlement can never replace it. If that save fails the effect stays in
    /// memory for a later save, and until then the record on disk stays
    /// absent, which reads as unknown.
    pub(crate) fn note_website_effect(&self, expected: &RaisedCard, effect: WebsiteEffect) -> bool {
        let mut registry = lock(&self.registry);
        let Some(card) = registry.get_mut(&expected.elicitation_id).filter(|card| {
            website_kind(card.kind)
                && card.kind == expected.kind
                && card.session == expected.session
                && card.subject == expected.subject
                && card.grant_ids == expected.grant_ids
                && card.lifecycle.website_effect.is_none()
        }) else {
            return false;
        };
        card.lifecycle.website_effect = Some(effect);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::CardLifecycle;
    use super::*;
    use serde_json::json;

    #[test]
    fn other_builds_load_the_lifecycle_whether_or_not_they_read_the_effect() {
        let lifecycle = CardLifecycle {
            answered: true,
            website_effect: Some(WebsiteEffect::NotApplied),
            ..Default::default()
        };
        let mut value = serde_json::to_value(&lifecycle).unwrap();
        assert_eq!(value["website_effect"], json!({"outcome":"not_applied"}));
        assert_eq!(
            serde_json::from_value::<CardLifecycle>(value.clone()).unwrap(),
            lifecycle
        );

        // A build without the field sees a key it doesn't know and ignores
        // it, as this build ignores a key added after it.
        let effect = value
            .as_object_mut()
            .unwrap()
            .remove("website_effect")
            .unwrap();
        value["added_by_a_later_build"] = effect;
        let without = CardLifecycle {
            website_effect: None,
            ..lifecycle.clone()
        };
        assert_eq!(
            serde_json::from_value::<CardLifecycle>(value.clone()).unwrap(),
            without
        );
        // A card with no effect is written exactly as before the field existed.
        assert!(serde_json::to_value(&without)
            .unwrap()
            .get("website_effect")
            .is_none());

        // An effect written by a later build that this one can't read is
        // unknown, never a reason to refuse the whole registry.
        value["website_effect"] = json!({"outcome":"partly_applied","rows":3});
        assert_eq!(
            serde_json::from_value::<CardLifecycle>(value).unwrap(),
            without
        );
    }
}
