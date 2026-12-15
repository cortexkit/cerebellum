//! A worker may receive temporary rows, but a permanent choice is never offered.

use crate::agent_grants::GrantHolder;
use crate::authorization::{HazardClass, Severity};
use crate::management::{offered_browser_grant_choices, BrowserGrantChoice};
use std::collections::BTreeSet;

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

    pub(crate) fn remedy(&self) -> &'static str {
        match self {
            Self::NoGrantHolder => {
                "call from an admitted agent head or worker that can hold the permission"
            }
            Self::GrantStoreUnavailable => {
                "restore the grant store and machine identity before asking for permission"
            }
        }
    }

    pub(crate) fn apply_to_reply(&self, reply: &mut serde_json::Value) {
        reply["outcome"] = serde_json::json!("consent_unavailable");
        reply.as_object_mut().unwrap().remove("ask_id");
        reply["detail"]["reason"] = serde_json::json!(self.reason());
        reply["remedy"] = serde_json::json!(self.remedy());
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

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the browser card paths still use legacy subjects")
)]
pub(crate) mod website_subject {
    use super::*;
    use crate::website_access::{all_public_offer, InvalidFrozenWebsiteOffer};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    const OFFER: &str = ":website_access_v1=";
    const DEVICE_CHECK: &str = ":require_presence=true";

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
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum WebsiteAnswerTerms {
        Legacy(WebsiteGrantTerms),
        Frozen(WebsiteGrantTerms),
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
        if !subject_tail(base)?.is_empty() {
            return Err(InvalidFrozenWebsiteOffer);
        }
        all_public_offer(site.severity, &site.hazards, &grant_ids)?;
        let payload = serde_json::to_string(&FrozenOffer { grant_ids, site })
            .map_err(|_| InvalidFrozenWebsiteOffer)?;
        Ok(format!(
            "{base}{OFFER}{payload}{}",
            if device_check { DEVICE_CHECK } else { "" }
        ))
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
        if !grant_ids.iter().any(|id| id == choice.option_id()) {
            return Err(InvalidFrozenWebsiteOffer);
        }
        let tail = subject_tail(subject)?;
        let tail = tail.strip_suffix(DEVICE_CHECK).unwrap_or(tail);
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

        let frozen: FrozenOffer =
            serde_json::from_str(payload).map_err(|_| InvalidFrozenWebsiteOffer)?;
        if frozen.grant_ids != grant_ids
            || frozen.site != retained_site
            || serde_json::to_string(&frozen).as_deref().ok() != Some(payload)
        {
            return Err(InvalidFrozenWebsiteOffer);
        }
        let public = all_public_offer(frozen.site.severity, &frozen.site.hazards, grant_ids)?;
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

    fn subject_tail(subject: &str) -> Result<&str, InvalidFrozenWebsiteOffer> {
        // A delimiter inside a conversation key or origin is part of the JSON
        // string, not an offer suffix. Start at the end of the JSON value.
        let mut prefix = serde_json::Deserializer::from_str(subject).into_iter::<Vec<Value>>();
        let parts = prefix
            .next()
            .and_then(Result::ok)
            .ok_or(InvalidFrozenWebsiteOffer)?;
        match parts.as_slice() {
            [family, Value::String(_), Value::Array(origins)]
                if family == "website" && origins.iter().all(Value::is_string) => {}
            [family, Value::String(_)] if family == "user_browser_site" => {}
            _ => return Err(InvalidFrozenWebsiteOffer),
        }
        Ok(&subject[prefix.byte_offset()..])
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
                r#"{"grant_ids":["allow_all_sites_30m","allow_30m"],"site":{"severity":{"tier":2,"credential":false,"financial":false},"hazards":[]}}"#,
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
    }
}
