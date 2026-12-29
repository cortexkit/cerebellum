//! A worker may receive temporary rows, but a permanent choice is never offered.

use crate::agent_grants::{AgentGrants, GrantHolder};
use crate::authorization::{HazardClass, Severity};
use crate::website_grants::{offered_browser_grant_choices, BrowserGrantChoice};
use std::collections::BTreeSet;

/// Older Chrome cards offered reversible changes even for a request to read a page.
pub(crate) fn site_grant_tier(tier: u8) -> u8 {
    tier.max(crate::authorization::MUTATE_REVERSIBLE)
}

/// Strip grant details from every reply while the store is fenced. Only replies
/// with structural grant or consent markers get the shared recovery remedy.
/// Returns whether the recovery remedy was applied.
pub(crate) fn apply_pending_grant_recovery_remedy(
    reply: &mut serde_json::Value,
    store: &AgentGrants,
) -> bool {
    finalize_fenced_reply(reply, store, GrantReply::Detect) != GrantRecovery::NotApplied
}

/// A producer may know that a reply advises requesting a grant even when its
/// wire shape does not make that explicit.
pub(crate) fn finalize_known_grant_reply(reply: &mut serde_json::Value, store: &AgentGrants) {
    finalize_fenced_reply(reply, store, GrantReply::Known);
}

pub(crate) enum GrantReply {
    Detect,
    Known,
    /// An operation asks for consent to something other than a grant. Its
    /// consent status alone must not replace the operation's remedy.
    OtherConsent,
}

#[derive(PartialEq, Eq)]
pub(crate) enum GrantRecovery {
    NotApplied,
    AlreadyApplied,
    Updated,
}

pub(crate) fn finalize_fenced_reply(
    reply: &mut serde_json::Value,
    store: &AgentGrants,
    kind: GrantReply,
) -> GrantRecovery {
    let Some(remedy) = store.pending_recovery_remedy() else {
        return GrantRecovery::NotApplied;
    };
    let mut had_grant_detail = false;
    if let Some(detail) = reply
        .get_mut("detail")
        .and_then(serde_json::Value::as_object_mut)
    {
        for field in ["grant_request", "grant", "grant_label"] {
            had_grant_detail |= detail.remove(field).is_some();
        }
    }
    let reason = reply["reason"].as_str().unwrap_or_default();
    let grant_reply = matches!(kind, GrantReply::Known)
        || had_grant_detail
        || (matches!(kind, GrantReply::Detect)
            && (reply["outcome"]
                .as_str()
                .unwrap_or_default()
                .starts_with("consent_")
                || reason.starts_with("consent_")))
        || reason.starts_with("grant_")
        || reason == "no_grant_holder";
    if !grant_reply {
        GrantRecovery::NotApplied
    } else if had_grant_detail || reply["remedy"].as_str() != Some(remedy) {
        reply["remedy"] = serde_json::json!(remedy);
        GrantRecovery::Updated
    } else {
        GrantRecovery::AlreadyApplied
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GrantCardRefusal {
    NoGrantHolder,
    GrantStoreUnavailable,
}

impl GrantCardRefusal {
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            Self::NoGrantHolder => "no_grant_holder",
            Self::GrantStoreUnavailable => "grant_store_unavailable",
        }
    }

    pub(crate) fn pending_recovery_remedy(
        &self,
        store: Option<&AgentGrants>,
    ) -> Option<&'static str> {
        match self {
            Self::NoGrantHolder => None,
            Self::GrantStoreUnavailable => store.and_then(AgentGrants::pending_recovery_remedy),
        }
    }

    pub(crate) fn remedy(&self, store: Option<&AgentGrants>) -> &'static str {
        if let Some(remedy) = self.pending_recovery_remedy(store) {
            return remedy;
        }
        match self {
            Self::NoGrantHolder => {
                "call from an admitted agent head or worker that can hold the permission"
            }
            Self::GrantStoreUnavailable => {
                "restore the grant store and machine identity before asking for permission"
            }
        }
    }

    pub(crate) fn apply_to_reply(
        &self,
        reply: &mut serde_json::Value,
        store: Option<&AgentGrants>,
    ) {
        reply["outcome"] = serde_json::json!("consent_unavailable");
        reply.as_object_mut().unwrap().remove("ask_id");
        reply["detail"]["reason"] = serde_json::json!(self.reason());
        reply["remedy"] = serde_json::json!(self.remedy(store));
        if let Some(store) = store {
            apply_pending_grant_recovery_remedy(reply, store);
        }
    }
}

/// A decline-only card gives the person no way to approve the call. Check the
/// rendered options so filtering cannot silently remove the last grant choice.
/// One-call choices remain useful even without a holder or a recording store.
pub(crate) fn require_grant_choice(
    body: &serde_json::Value,
    holder: Option<&GrantHolder>,
) -> Result<(), GrantCardRefusal> {
    if body["params"]["options"]
        .as_array()
        .is_some_and(|options| options.iter().any(|option| option["effect"] == "grant"))
    {
        return Ok(());
    }
    if holder.is_none() {
        return Err(GrantCardRefusal::NoGrantHolder);
    }
    Err(GrantCardRefusal::GrantStoreUnavailable)
}

pub(crate) fn browser_choices(
    origins: &[String],
    hazards: &BTreeSet<HazardClass>,
    severity: Severity,
    holder: Option<&GrantHolder>,
    can_record: bool,
) -> Vec<BrowserGrantChoice> {
    let mut choices =
        offered_browser_grant_choices(origins, hazards, severity, holder.is_some() && can_record);
    if !matches!(holder, Some(GrantHolder::Head { .. })) {
        choices.retain(|choice| {
            !matches!(
                choice,
                BrowserGrantChoice::OriginAlways | BrowserGrantChoice::AllSitesAlways
            )
        });
    }
    choices
}

pub(crate) fn prioritize_all_sites(choices: &mut [BrowserGrantChoice]) {
    choices.sort_by_key(|choice| !choice.all_sites());
}

pub(crate) fn user_browser_choices(
    origins: &[String],
    hazards: &BTreeSet<HazardClass>,
    severity: Severity,
    holder: Option<&GrantHolder>,
    can_record: bool,
    all_sites: bool,
) -> Vec<BrowserGrantChoice> {
    let mut choices = browser_choices(origins, hazards, severity, holder, can_record);
    if all_sites {
        prioritize_all_sites(&mut choices);
    } else {
        choices.retain(|choice| !choice.all_sites());
    }
    choices
}

pub(crate) mod website_subject {
    use super::*;
    use crate::website_access::{all_public_offer, InvalidFrozenWebsiteOffer};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use sha2::{Digest, Sha256};

    const OFFER: &str = ":website_access_v1=";
    const CHROME_DEMAND: &str = ":chrome_demand_v1=";
    const DEVICE_CHECK: &str = ":require_presence=true";
    const LOCAL_PAGE: &str = ":embedded_local_page=true";
    /// Separates the per-choice scope digests from every other SHA-256 use.
    const CHOICE_SCOPE_CONTEXT: &[u8] = b"cerebellum website_access_v1 choice_scope\0";

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct WebsiteGrantTerms {
        pub(crate) severity: Severity,
        pub(crate) hazards: BTreeSet<HazardClass>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FrozenOffer {
        grant_ids: Vec<String>,
        site: WebsiteGrantTerms,
        /// One digest per entry of `grant_ids`, in the same order, binding
        /// that choice to the subjects it grants for each named origin. It is
        /// required, so a reader that predates it refuses the whole offer, and
        /// a reader whose domain rules have since changed cannot save a named
        /// Always scope other than the one the card showed.
        scopes: Vec<String>,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum WebsiteAnswerTerms {
        Legacy(WebsiteGrantTerms),
        Frozen(WebsiteGrantTerms),
    }

    /// Reproduce the earlier Chrome card format, which disclosed individual
    /// form permissions and kept the requested tier in its join key.
    #[cfg(test)]
    pub(crate) fn chrome_demand(
        origin: &str,
        severity: Severity,
        hazards: &BTreeSet<HazardClass>,
        grant_ids: &[String],
        device_check: bool,
    ) -> Result<String, InvalidFrozenWebsiteOffer> {
        let base = crate::cingulate_client::subject::user_browser_site(origin);
        let scopes = choice_scopes(grant_ids, &[origin.to_owned()])?;
        let demand = serde_json::to_string(&(severity, hazards, scopes))
            .map_err(|_| InvalidFrozenWebsiteOffer)?;
        Ok(crate::cingulate_client::subject::with_device_check(
            format!("{base}{CHROME_DEMAND}{demand}"),
            device_check,
        ))
    }

    fn choice_scopes(
        grant_ids: &[String],
        origins: &[String],
    ) -> Result<Vec<String>, InvalidFrozenWebsiteOffer> {
        if grant_ids.is_empty()
            || grant_ids.iter().collect::<BTreeSet<_>>().len() != grant_ids.len()
        {
            return Err(InvalidFrozenWebsiteOffer);
        }
        grant_ids
            .iter()
            .map(|id| {
                let choice = choice_of(id).ok_or(InvalidFrozenWebsiteOffer)?;
                Ok(choice_scope(
                    choice,
                    origins,
                    &crate::browser_standing_grants::domain_scope,
                ))
            })
            .collect()
    }

    /// Append the immutable offer to a base website subject, before the device
    /// suffix. The base is the JSON key for the conversation and sites (or for
    /// one Your Chrome site), without legacy demand or breadth suffixes.
    pub(crate) fn encode(
        base: &str,
        grant_ids: Vec<String>,
        site: WebsiteGrantTerms,
        device_check: bool,
    ) -> Result<String, InvalidFrozenWebsiteOffer> {
        let (origins, tail) = subject_tail(base)?;
        if !tail.is_empty() {
            return Err(InvalidFrozenWebsiteOffer);
        }
        all_public_offer(site.severity, &site.hazards, &grant_ids)?;
        let scopes = choice_scopes(&grant_ids, &origins)?;
        let payload = serde_json::to_string(&FrozenOffer {
            grant_ids,
            site,
            scopes,
        })
        .map_err(|_| InvalidFrozenWebsiteOffer)?;
        Ok(format!(
            "{base}{OFFER}{payload}{}",
            if device_check { DEVICE_CHECK } else { "" }
        ))
    }

    /// Mark a frozen subject whose card says that the page shows one of the person's own
    /// network. A yes to a card that doesn't say so must not answer a request that
    /// needs it said, so the two never share a card. The suffix for a check comes after it.
    pub(crate) fn with_local_page(mut subject: String, shown: bool) -> String {
        if shown {
            subject.push_str(LOCAL_PAGE);
        }
        subject
    }

    /// Read terms for a selected option. `retained_site` is the frozen site
    /// terms from the raised card or the agent browser's pending record, not
    /// the waiting call's demand. The caller still binds the card to its holder
    /// and origins, and applies the legacy path's original choice rules.
    pub(crate) fn answer_terms(
        subject: &str,
        grant_ids: &[String],
        choice: BrowserGrantChoice,
        retained_site: WebsiteGrantTerms,
    ) -> Result<WebsiteAnswerTerms, InvalidFrozenWebsiteOffer> {
        answer_terms_under(
            subject,
            grant_ids,
            choice,
            retained_site,
            &crate::browser_standing_grants::domain_scope,
        )
    }

    /// [`answer_terms`] with the rule that scopes a named Always answer: the
    /// registrable domain it returns for an origin, or `None` for the exact
    /// origin. Selecting an answer uses today's rule. To ask whether an answer
    /// that was already consumed proved one particular scope, pass a rule that
    /// returns that scope; the bound digest decides, so a legacy subject,
    /// which binds nothing, is never evidence for an alternative rule.
    pub(crate) fn answer_terms_under(
        subject: &str,
        grant_ids: &[String],
        choice: BrowserGrantChoice,
        retained_site: WebsiteGrantTerms,
        always_rule: &dyn Fn(&str) -> Option<String>,
    ) -> Result<WebsiteAnswerTerms, InvalidFrozenWebsiteOffer> {
        if !grant_ids.iter().any(|id| id == choice.option_id()) {
            return Err(InvalidFrozenWebsiteOffer);
        }
        let (origins, tail) = subject_tail(subject)?;
        let tail = tail.strip_suffix(DEVICE_CHECK).unwrap_or(tail);
        if let Some(payload) = tail.strip_prefix(CHROME_DEMAND) {
            let [origin] = origins.as_slice() else {
                return Err(InvalidFrozenWebsiteOffer);
            };
            let (mut severity, hazards, scopes): (Severity, BTreeSet<HazardClass>, Vec<String>) =
                serde_json::from_str(payload).map_err(|_| InvalidFrozenWebsiteOffer)?;
            if !subject.starts_with(&crate::cingulate_client::subject::user_browser_site(origin))
                || !(crate::authorization::OBSERVE..=crate::authorization::MAX_GRANTABLE_TIER)
                    .contains(&severity.tier)
                || serde_json::to_string(&(severity, &hazards, &scopes))
                    .as_deref()
                    .ok()
                    != Some(payload)
            {
                return Err(InvalidFrozenWebsiteOffer);
            }
            severity.tier = site_grant_tier(severity.tier);
            if severity != retained_site.severity || hazards != retained_site.hazards {
                return Err(InvalidFrozenWebsiteOffer);
            }
            check_scopes(&scopes, grant_ids, choice, &origins, always_rule)?;
            return Ok(WebsiteAnswerTerms::Frozen(retained_site));
        }
        let Some(payload) = tail.strip_prefix(OFFER) else {
            if let Some(demand) = tail.strip_prefix(":demand=") {
                let mut demand = serde_json::Deserializer::from_str(demand)
                    .into_iter::<(u8, BTreeSet<HazardClass>)>();
                demand
                    .next()
                    .and_then(Result::ok)
                    .ok_or(InvalidFrozenWebsiteOffer)?;
                let after_demand = &tail[":demand=".len() + demand.byte_offset()..];
                if matches!(after_demand, "" | ":all_sites=true") {
                    return Ok(WebsiteAnswerTerms::Legacy(retained_site));
                }
            } else if tail.is_empty() {
                return Ok(WebsiteAnswerTerms::Legacy(retained_site));
            }
            return Err(InvalidFrozenWebsiteOffer);
        };
        let payload = payload.strip_suffix(LOCAL_PAGE).unwrap_or(payload);
        let frozen: FrozenOffer =
            serde_json::from_str(payload).map_err(|_| InvalidFrozenWebsiteOffer)?;
        if frozen.grant_ids != grant_ids
            || frozen.site != retained_site
            || serde_json::to_string(&frozen).as_deref().ok() != Some(payload)
        {
            return Err(InvalidFrozenWebsiteOffer);
        }
        let public = all_public_offer(frozen.site.severity, &frozen.site.hazards, grant_ids)?;
        check_scopes(&frozen.scopes, grant_ids, choice, &origins, always_rule)?;
        let terms = if choice.all_sites() {
            let public = public.ok_or(InvalidFrozenWebsiteOffer)?;
            WebsiteGrantTerms {
                severity: public.severity(),
                hazards: BTreeSet::new(),
            }
        } else {
            frozen.site
        };
        Ok(WebsiteAnswerTerms::Frozen(terms))
    }

    /// The sites that a card asked about and the terms of one of its choices, from
    /// nothing but the subject that the card is recorded under. That outlives a restart.
    pub(crate) fn frozen_terms(
        subject: &str,
        grant_ids: &[String],
        choice: BrowserGrantChoice,
    ) -> Result<(Vec<String>, WebsiteGrantTerms), InvalidFrozenWebsiteOffer> {
        let (origins, tail) = subject_tail(subject)?;
        let tail = tail.strip_suffix(DEVICE_CHECK).unwrap_or(tail);
        let frozen = tail.strip_prefix(OFFER).ok_or(InvalidFrozenWebsiteOffer)?;
        let frozen = frozen.strip_suffix(LOCAL_PAGE).unwrap_or(frozen);
        let frozen: FrozenOffer =
            serde_json::from_str(frozen).map_err(|_| InvalidFrozenWebsiteOffer)?;
        match answer_terms(subject, grant_ids, choice, frozen.site)? {
            WebsiteAnswerTerms::Frozen(terms) => Ok((origins, terms)),
            WebsiteAnswerTerms::Legacy(_) => Err(InvalidFrozenWebsiteOffer),
        }
    }

    /// The websites and the conversation that a card for the agents' own browser is
    /// about. `None` for any other subject.
    pub(crate) fn website_parts(subject: &str) -> Option<(Vec<String>, String)> {
        let (origins, tail) = subject_tail(subject).ok()?;
        let base = &subject[..subject.len() - tail.len()];
        match serde_json::from_str::<Vec<Value>>(base).ok()?.as_slice() {
            [family, Value::String(conversation), _] if family == "website" => {
                Some((origins, conversation.clone()))
            }
            _ => None,
        }
    }

    pub(crate) fn without_device_check(subject: &str) -> &str {
        subject.strip_suffix(DEVICE_CHECK).unwrap_or(subject)
    }

    fn check_scopes(
        scopes: &[String],
        grant_ids: &[String],
        choice: BrowserGrantChoice,
        origins: &[String],
        always_rule: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(), InvalidFrozenWebsiteOffer> {
        if scopes.len() != grant_ids.len()
            || grant_ids.iter().collect::<BTreeSet<_>>().len() != grant_ids.len()
        {
            return Err(InvalidFrozenWebsiteOffer);
        }
        for (id, bound) in grant_ids.iter().zip(scopes) {
            let offered = choice_of(id).ok_or(InvalidFrozenWebsiteOffer)?;
            let well_formed = bound.len() == 64
                && bound
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
            // Timed and public scopes never depend on domain rules, so they
            // must always match. Only the named Always scope does: check it
            // when it is the answer being read, so a changed domain rule
            // refuses that answer (a fresh request asks again) and leaves the
            // card's other choices usable.
            let checked = offered != BrowserGrantChoice::OriginAlways || offered == choice;
            if !well_formed || (checked && *bound != choice_scope(offered, origins, always_rule)) {
                return Err(InvalidFrozenWebsiteOffer);
            }
        }
        Ok(())
    }

    fn choice_of(id: &str) -> Option<BrowserGrantChoice> {
        use BrowserGrantChoice::*;
        [
            SiteThirtyMinutes,
            OriginAlways,
            AllSitesThirtyMinutes,
            AllSitesAlways,
        ]
        .into_iter()
        .find(|choice| choice.option_id() == id)
    }

    /// The digest binding one choice to what it grants each named origin:
    /// the exact origin for the timed site choice, all public sites for the
    /// public choices, and for the named Always choice the domain
    /// `always_rule` returns or else the exact origin. Both browsers' writers
    /// save those subjects with the same rule.
    fn choice_scope(
        choice: BrowserGrantChoice,
        origins: &[String],
        always_rule: &dyn Fn(&str) -> Option<String>,
    ) -> String {
        scope_digest(
            choice,
            origins.iter().map(|origin| {
                let origin = origin.as_str();
                match choice {
                    BrowserGrantChoice::SiteThirtyMinutes => (origin, "origin", origin.to_owned()),
                    BrowserGrantChoice::OriginAlways => match always_rule(origin) {
                        Some(domain) => (origin, "domain", domain),
                        None => (origin, "origin", origin.to_owned()),
                    },
                    BrowserGrantChoice::AllSitesThirtyMinutes
                    | BrowserGrantChoice::AllSitesAlways => (origin, "all_sites", String::new()),
                }
            }),
        )
    }

    /// SHA-256 over the choice id and the sorted, deduplicated (origin, scope
    /// kind, scope value) triples. Every field is length-prefixed so no two
    /// distinct bindings share an input.
    fn scope_digest<'a>(
        choice: BrowserGrantChoice,
        triples: impl Iterator<Item = (&'a str, &'static str, String)>,
    ) -> String {
        let triples: BTreeSet<_> = triples.collect();
        let mut hasher = Sha256::new();
        let mut field = |bytes: &[u8]| {
            hasher.update((bytes.len() as u64).to_be_bytes());
            hasher.update(bytes);
        };
        field(CHOICE_SCOPE_CONTEXT);
        field(choice.option_id().as_bytes());
        field(&(triples.len() as u64).to_be_bytes());
        for (origin, kind, value) in &triples {
            field(origin.as_bytes());
            field(kind.as_bytes());
            field(value.as_bytes());
        }
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The digest a service would bind for `choice` if its rules gave each
    /// origin's named Always answer the listed domain (`None`: the exact
    /// origin). The domain is ignored for the other choices.
    #[cfg(test)]
    pub(crate) fn choice_scope_for(
        choice: BrowserGrantChoice,
        mapping: &[(&str, Option<&str>)],
    ) -> String {
        let origins: Vec<String> = mapping.iter().map(|(origin, _)| (*origin).into()).collect();
        choice_scope(choice, &origins, &|origin| {
            mapping
                .iter()
                .find(|(named, _)| *named == origin)
                .and_then(|(_, domain)| domain.map(str::to_owned))
        })
    }

    /// Split a subject into the origins named by its JSON prefix and the text
    /// after that prefix.
    fn subject_tail(subject: &str) -> Result<(Vec<String>, &str), InvalidFrozenWebsiteOffer> {
        // A delimiter inside a conversation key or origin is part of the JSON
        // string, not an offer suffix. Start at the end of the JSON value.
        let mut prefix = serde_json::Deserializer::from_str(subject).into_iter::<Vec<Value>>();
        let parts = prefix
            .next()
            .and_then(Result::ok)
            .ok_or(InvalidFrozenWebsiteOffer)?;
        let origins = match parts.as_slice() {
            [family, Value::String(_), Value::Array(origins)] if family == "website" => origins
                .iter()
                .map(|origin| origin.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or(InvalidFrozenWebsiteOffer)?,
            [family, Value::String(origin)] if family == "user_browser_site" => {
                vec![origin.clone()]
            }
            _ => return Err(InvalidFrozenWebsiteOffer),
        };
        Ok((origins, &subject[prefix.byte_offset()..]))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::website_access::WebsiteAccessOffer;

        const CHROME: &str = r#"["user_browser_site","https://example.com"]"#;
        const AGENT: &str =
            r#"["website","key:website_access_v1=inside JSON",["https://example.com"]]"#;
        const SITE: BrowserGrantChoice = BrowserGrantChoice::SiteThirtyMinutes;
        const PUBLIC: BrowserGrantChoice = BrowserGrantChoice::AllSitesThirtyMinutes;

        fn terms(offer: WebsiteAccessOffer) -> WebsiteGrantTerms {
            WebsiteGrantTerms {
                severity: offer.severity(),
                hazards: offer.hazards().iter().copied().collect(),
            }
        }

        fn ids(choices: &[BrowserGrantChoice]) -> Vec<String> {
            choices
                .iter()
                .map(|choice| choice.option_id().into())
                .collect()
        }

        #[test]
        fn browse_fixture_uses_the_same_ceiling_for_site_and_public() {
            let fixture = concat!(
                r#"["user_browser_site","https://example.com"]:website_access_v1="#,
                r#"{"grant_ids":["allow_all_sites_30m","allow_30m"],"site":{"severity":{"tier":2,"credential":false,"financial":false},"hazards":[]},"#,
                r#""scopes":["32796cdd47e743c481045e870fab1297e155977aa19fc2265f2c4df67bfb5453","#,
                r#""398bfbd3721251bcbb98b58d39bf25c8382858add445bd4877b0ce5eb010e285"]}"#,
                ":require_presence=true",
            );
            let offered = ids(&[PUBLIC, SITE]);
            let browse = terms(WebsiteAccessOffer::Browse);
            assert_eq!(
                encode(CHROME, offered.clone(), browse.clone(), true),
                Ok(fixture.into())
            );
            for choice in [SITE, PUBLIC] {
                assert_eq!(
                    answer_terms(fixture, &offered, choice, browse.clone()),
                    Ok(WebsiteAnswerTerms::Frozen(browse.clone())),
                );
            }
            // The same offer without its scope binding, the shape a reader
            // that predates the binding accepts: no choice is readable here,
            // temporary ones included.
            let unbound = concat!(
                r#"["user_browser_site","https://example.com"]:website_access_v1="#,
                r#"{"grant_ids":["allow_all_sites_30m","allow_30m"],"site":{"severity":{"tier":2,"credential":false,"financial":false},"hazards":[]}}"#,
                ":require_presence=true",
            );
            for choice in [SITE, PUBLIC] {
                assert!(answer_terms(unbound, &offered, choice, browse.clone()).is_err());
            }
        }

        #[test]
        fn full_is_site_only_even_on_a_mixed_card() {
            let full = terms(WebsiteAccessOffer::Full);
            let offered = ids(&[PUBLIC, SITE]);
            let subject = encode(AGENT, offered.clone(), full.clone(), false).unwrap();
            assert_eq!(
                answer_terms(&subject, &offered, SITE, full.clone()),
                Ok(WebsiteAnswerTerms::Frozen(full.clone())),
            );
            assert_eq!(
                answer_terms(&subject, &offered, PUBLIC, full),
                Ok(WebsiteAnswerTerms::Frozen(terms(WebsiteAccessOffer::Edit))),
            );
        }

        #[test]
        fn legacy_site_terms_keep_partial_forms_without_promoting_level_four() {
            let legacy = WebsiteGrantTerms {
                severity: Severity::new(4, true, false),
                hazards: BTreeSet::from([HazardClass::CredentialFormSubmit]),
            };
            let chrome = format!("{CHROME}:demand=[4,[\"credential_form_submit\"]]{DEVICE_CHECK}");
            for subject in [CHROME, chrome.as_str(), AGENT] {
                assert_eq!(
                    answer_terms(subject, &ids(&[SITE]), SITE, legacy.clone()),
                    Ok(WebsiteAnswerTerms::Legacy(legacy.clone())),
                );
            }
            assert!(encode(CHROME, ids(&[SITE]), legacy, false).is_err());
        }

        #[test]
        fn malformed_or_mismatched_frozen_terms_are_not_legacy() {
            let browse = terms(WebsiteAccessOffer::Browse);
            let offered = ids(&[SITE, PUBLIC]);
            let subject = encode(CHROME, offered.clone(), browse.clone(), false).unwrap();
            for malformed in [
                format!("{CHROME}{OFFER}"),
                subject.replace(OFFER, ":website_access_v2="),
                format!("{subject}{OFFER}{{}}"),
                format!("{subject}{DEVICE_CHECK}{DEVICE_CHECK}"),
                subject.replace("\"hazards\":[]", "\"hazards\":[],\"extra\":true"),
                subject.replace("allow_all_sites_30m", "allow_30m"),
                subject.replace("allow_all_sites_30m", "deny"),
                format!("{CHROME}:demand=[2,[]]{OFFER}{{}}"),
            ] {
                assert!(
                    answer_terms(&malformed, &offered, SITE, browse.clone()).is_err(),
                    "{malformed}"
                );
            }
            for mismatched in [ids(&[PUBLIC, SITE]), ids(&[SITE])] {
                assert!(answer_terms(&subject, &mismatched, SITE, browse.clone()).is_err());
            }
            assert!(
                answer_terms(&subject, &offered, BrowserGrantChoice::OriginAlways, browse).is_err()
            );
            assert!(
                answer_terms(&subject, &offered, SITE, terms(WebsiteAccessOffer::Full)).is_err()
            );
        }

        const ALWAYS: BrowserGrantChoice = BrowserGrantChoice::OriginAlways;
        const PUBLIC_ALWAYS: BrowserGrantChoice = BrowserGrantChoice::AllSitesAlways;
        const EXAMPLE: &str = "https://example.com";

        #[test]
        fn chrome_demands_keep_individual_form_permissions_and_the_delivered_choice_order() {
            let options = ids(&[SITE, ALWAYS]);
            let site = WebsiteGrantTerms {
                severity: Severity::new(3, true, false),
                hazards: BTreeSet::from([HazardClass::CredentialFormSubmit]),
            };
            let request =
                chrome_demand(EXAMPLE, site.severity, &site.hazards, &options, true).unwrap();
            assert!(request.ends_with(DEVICE_CHECK));
            assert_eq!(
                answer_terms(&request, &options, ALWAYS, site.clone()),
                Ok(WebsiteAnswerTerms::Frozen(site.clone()))
            );
            for other in [
                terms(WebsiteAccessOffer::Edit),
                terms(WebsiteAccessOffer::Full),
            ] {
                assert!(answer_terms(&request, &options, ALWAYS, other).is_err());
            }
            for wrong in [ids(&[ALWAYS, SITE]), ids(&[SITE, SITE]), ids(&[SITE])] {
                assert!(answer_terms(&request, &wrong, SITE, site.clone()).is_err());
            }
            let changed = request.replace("example.com", "example.net");
            assert_ne!(changed, request);
            assert!(answer_terms(&changed, &options, ALWAYS, site).is_err());
        }

        #[test]
        fn changed_domain_rule_only_blocks_the_affected_chrome_choice() {
            let options = ids(&[PUBLIC, PUBLIC_ALWAYS, SITE, ALWAYS]);
            let request = chrome_demand(
                EXAMPLE,
                Severity::new(1, false, false),
                &BTreeSet::new(),
                &options,
                false,
            )
            .unwrap();
            let site = terms(WebsiteAccessOffer::Edit);
            for choice in [PUBLIC, PUBLIC_ALWAYS, SITE, ALWAYS] {
                let result =
                    answer_terms_under(&request, &options, choice, site.clone(), &|_| None);
                if choice == ALWAYS {
                    assert_eq!(result, Err(InvalidFrozenWebsiteOffer));
                } else {
                    assert_eq!(result, Ok(WebsiteAnswerTerms::Frozen(site.clone())));
                }
            }
        }

        fn scopes(subject: &str) -> Vec<String> {
            let (_, tail) = subject_tail(subject).unwrap();
            let payload = tail.strip_prefix(OFFER).unwrap();
            let payload = payload.strip_suffix(DEVICE_CHECK).unwrap_or(payload);
            serde_json::from_str::<FrozenOffer>(payload).unwrap().scopes
        }

        #[test]
        fn every_choice_binds_its_subjects_in_card_order() {
            let browse = terms(WebsiteAccessOffer::Browse);
            let offered = ids(&[PUBLIC, SITE, ALWAYS, PUBLIC_ALWAYS]);
            for base in [CHROME, AGENT] {
                let subject = encode(base, offered.clone(), browse.clone(), false).unwrap();
                assert_eq!(
                    scopes(&subject),
                    [
                        choice_scope_for(PUBLIC, &[(EXAMPLE, None)]),
                        choice_scope_for(SITE, &[(EXAMPLE, None)]),
                        choice_scope_for(ALWAYS, &[(EXAMPLE, Some("example.com"))]),
                        choice_scope_for(PUBLIC_ALWAYS, &[(EXAMPLE, None)]),
                    ],
                    "{base}"
                );
                // A swapped, repeated, missing, extra or re-cased digest is
                // refused for every choice, even when the selected choice's
                // own digest is still in its place.
                let bound = scopes(&subject);
                let swapped = subject
                    .replace(&bound[0], "swap")
                    .replace(&bound[1], &bound[0])
                    .replace("swap", &bound[1]);
                let repeated = subject.replace(&bound[3], &bound[1]);
                let missing = subject.replace(&format!(",\"{}\"", bound[3]), "");
                let extra = subject.replace(&bound[3], &format!("{}\",\"{}", bound[3], bound[3]));
                let upper = subject.replace(&bound[1], &bound[1].to_uppercase());
                for broken in [swapped, repeated, missing, extra, upper] {
                    assert_ne!(broken, subject);
                    for choice in [PUBLIC, SITE, ALWAYS, PUBLIC_ALWAYS] {
                        assert!(
                            answer_terms(&broken, &offered, choice, browse.clone()).is_err(),
                            "{broken} {choice:?}"
                        );
                    }
                }
            }
        }

        #[test]
        fn a_changed_named_scope_refuses_only_the_named_always_answer() {
            let browse = terms(WebsiteAccessOffer::Browse);
            let offered = ids(&[SITE, ALWAYS, PUBLIC_ALWAYS]);
            for base in [CHROME, AGENT] {
                let subject = encode(base, offered.clone(), browse.clone(), true).unwrap();
                for choice in [SITE, ALWAYS, PUBLIC_ALWAYS] {
                    assert_eq!(
                        answer_terms(&subject, &offered, choice, browse.clone()),
                        Ok(WebsiteAnswerTerms::Frozen(browse.clone())),
                        "{base} {choice:?}"
                    );
                }
                let bound = choice_scope_for(ALWAYS, &[(EXAMPLE, Some("example.com"))]);
                let com = choice_scope_for(ALWAYS, &[(EXAMPLE, Some("com"))]);
                // An earlier service whose rules gave the origin another
                // scope: the named Always answer is refused, while the timed
                // and the explicit public alternatives keep working.
                for earlier in [com.clone(), choice_scope_for(ALWAYS, &[(EXAMPLE, None)])] {
                    let changed = subject.replace(&bound, &earlier);
                    assert_ne!(changed, subject);
                    assert!(answer_terms(&changed, &offered, ALWAYS, browse.clone()).is_err());
                    for choice in [SITE, PUBLIC_ALWAYS] {
                        assert_eq!(
                            answer_terms(&changed, &offered, choice, browse.clone()),
                            Ok(WebsiteAnswerTerms::Frozen(browse.clone())),
                        );
                    }
                    // The bound digest, not the caller's rule, decides which
                    // earlier scope a consumed answer proves.
                    let rule = |_: &str| Some("com".to_owned());
                    assert_eq!(
                        answer_terms_under(&changed, &offered, ALWAYS, browse.clone(), &rule)
                            .is_ok(),
                        earlier == com,
                    );
                }
                // A legacy subject binds nothing. Callers must not treat its
                // answer under another rule as evidence for that rule's scope.
                let other = |_: &str| Some("other.example".to_owned());
                assert_eq!(
                    answer_terms_under(base, &offered, ALWAYS, browse.clone(), &other),
                    Ok(WebsiteAnswerTerms::Legacy(browse.clone())),
                );
            }
        }

        #[test]
        fn a_trailing_dot_origin_binds_its_exact_origin() {
            let dotted = r#"["user_browser_site","https://shop.example.com."]"#;
            let edit = terms(WebsiteAccessOffer::Edit);
            let offered = ids(&[ALWAYS]);
            let subject = encode(dotted, offered.clone(), edit.clone(), false).unwrap();
            let exact = choice_scope_for(ALWAYS, &[("https://shop.example.com.", None)]);
            assert_eq!(scopes(&subject), std::slice::from_ref(&exact));
            assert!(answer_terms(&subject, &offered, ALWAYS, edit.clone()).is_ok());
            // What a service that still derived the dotless domain would bind.
            let dotless = choice_scope_for(
                ALWAYS,
                &[("https://shop.example.com.", Some("example.com"))],
            );
            let earlier = subject.replace(&exact, &dotless);
            assert!(answer_terms(&earlier, &offered, ALWAYS, edit).is_err());
        }

        #[test]
        fn the_scope_digest_is_ordered_and_separates_its_fields() {
            let a = ("https://a.example.com", Some("example.com"));
            let b = ("https://b.example.net", None);
            assert_eq!(
                choice_scope_for(ALWAYS, &[a, b]),
                choice_scope_for(ALWAYS, &[b, a, b])
            );
            assert_ne!(
                choice_scope_for(ALWAYS, &[a, b]),
                choice_scope_for(SITE, &[a, b])
            );
            assert_ne!(
                choice_scope_for(ALWAYS, &[("https://a.example.com", Some("example.com"))]),
                choice_scope_for(ALWAYS, &[("https://a.example.co", Some("mexample.com"))]),
            );
            assert_ne!(
                choice_scope_for(ALWAYS, &[(EXAMPLE, Some(EXAMPLE))]),
                choice_scope_for(ALWAYS, &[(EXAMPLE, None)]),
            );
            assert_ne!(
                choice_scope_for(PUBLIC, &[(EXAMPLE, None)]),
                choice_scope_for(PUBLIC_ALWAYS, &[(EXAMPLE, None)]),
            );
        }
    }
}
