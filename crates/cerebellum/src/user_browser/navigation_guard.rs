use super::*;
use crate::agent_grants::{BrowserTarget, GrantDemand, GrantSubject};
use crate::browser_standing_grants::{StandingSubject, NON_PUBLIC_DNS_SUFFIXES};

const BLOCKED_REMEDY: &str = "Chrome blocked navigation to this site before sending the request. Ask the person to approve the site, then read the tab again before retrying.";
const PRIVATE_BLOCK_REMEDY: &str =
    "Chrome stopped a navigation. Read the tab again before retrying.";
const GRANTED_BLOCK_REMEDY: &str = "The navigation guard blocked this approved site, because Chrome can't match its approval exactly. Ask the person to open the page in Chrome and hand the tab over, then read the tab again.";

#[derive(serde::Serialize)]
pub(super) struct Policy {
    fail_closed_on_cancel: bool,
    guard_popups: bool,
    origins: BTreeSet<String>,
    domains: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    public_sites: Option<PublicSites>,
    settle: Settle,
}

#[derive(serde::Serialize)]
struct PublicSites {
    rules: &'static str,
    excluded_suffixes: &'static [&'static str],
}

#[derive(serde::Serialize)]
struct Settle {
    ms: u64,
    quiet_ms: u64,
}

impl Context<'_> {
    pub(super) fn navigation_policy<'a>(
        &self,
        severity: Severity,
        hazards: &BTreeSet<HazardClass>,
        invocation_grants: impl IntoIterator<Item = &'a InvocationGrant>,
    ) -> Policy {
        let hazards = site_demand_hazards(severity, hazards.clone());
        let mut policy = Policy {
            // Older extensions reject the new field before dispatching input.
            fail_closed_on_cancel: true,
            guard_popups: true,
            origins: invocation_grants
                .into_iter()
                .filter(|grant| grant.covers(&grant.origin, severity, &hazards))
                .map(|grant| grant.origin.clone())
                .collect(),
            domains: BTreeSet::new(),
            public_sites: None,
            settle: Settle {
                ms: self.planes.browser.navigation_settle_limit().min(30_000),
                quiet_ms: crate::browser::QUIET_MS,
            },
        };
        if let Some(store) = self.planes.management.unified_agent_grants() {
            let Some(holder) = crate::permission_scope::authorizing_holder(self.facts) else {
                return policy;
            };
            for row in store
                .live_rows(Some(holder.agent_id()), store.now_ms())
                .unwrap_or_default()
            {
                // Ask the store about each subject at a representative origin,
                // selecting that exact row so a narrower approval cannot stand
                // in for the wider matcher sent to Chrome.
                let origin = match &row.subject {
                    GrantSubject::Origin(origin) => origin.clone(),
                    GrantSubject::Domain(domain) => format!("https://{domain}"),
                    GrantSubject::AllSites => "https://example.com".into(),
                    _ => continue,
                };
                let demand = GrantDemand::Browser {
                    target: BrowserTarget::UserBrowser,
                    origin,
                    severity,
                    hazards: hazards.clone(),
                };
                let Some(used) = store.authorize_filtered(&holder, demand, |item| item == &row)
                else {
                    continue;
                };
                crate::grant_enforcement::track(&used);
                match &used.row().subject {
                    GrantSubject::Origin(origin) => {
                        policy.origins.insert(origin.clone());
                    }
                    GrantSubject::Domain(domain) => {
                        policy.domains.insert(domain.clone());
                    }
                    GrantSubject::AllSites => {
                        policy.public_sites = Some(PublicSites {
                            rules: crate::public_suffix::pinned_list(),
                            excluded_suffixes: NON_PUBLIC_DNS_SUFFIXES,
                        });
                    }
                    _ => {}
                }
            }
        } else if !crate::permission_scope::is_worker(self.facts) {
            for row in self.target().grants.live_rows(self.agent()) {
                let sample = match &row.subject {
                    StandingSubject::Origin(origin) => origin.clone(),
                    StandingSubject::Domain(domain) => format!("https://{domain}"),
                    StandingSubject::AllSites => continue,
                };
                if !self
                    .target()
                    .covers(self.agent(), &sample, severity, &hazards)
                    || !row.severity().covers(severity)
                    || !hazards.iter().all(|hazard| row.hazards.contains(hazard))
                {
                    continue;
                }
                crate::grant_enforcement::reply_release::untracked_permission();
                match row.subject {
                    StandingSubject::Origin(origin) => policy.origins.insert(origin),
                    StandingSubject::Domain(domain) => policy.domains.insert(domain),
                    StandingSubject::AllSites => false,
                };
            }
        }
        policy
    }
}

pub(super) fn blocked_reply(reply: &mut Value, detail: &Value) -> Result<(), Value> {
    let reason = reply["reason"].as_str().unwrap_or("navigation_blocked");
    if reason == "navigation_blocked" && detail.get("origin").is_none() {
        reply["remedy"] = json!(PRIVATE_BLOCK_REMEDY);
        mark_effect(reply, detail["navigation_dispatched"] == true);
        return Ok(());
    }
    let origin = detail["origin"]
        .as_str()
        .filter(|site| site.len() <= 512)
        .and_then(crate::classification::canonical_grant_origin)
        .ok_or_else(|| protocol_field_error(reason, "origin"))?;
    let remedy = if reason == "granted_navigation_blocked" {
        GRANTED_BLOCK_REMEDY
    } else {
        BLOCKED_REMEDY
    };
    reply["detail"] = json!({"attempted_origin":origin});
    reply["remedy"] = json!(remedy);
    mark_effect(reply, detail["navigation_dispatched"] == true);
    Ok(())
}

pub(super) fn is_blocked(reply: &Value) -> bool {
    matches!(
        reply["reason"].as_str(),
        Some("navigation_blocked" | "granted_navigation_blocked")
    )
}

pub(super) fn mark_effect(reply: &mut Value, navigation_dispatched: bool) {
    if is_blocked(reply) {
        reply["effect_status"] = json!(
            if navigation_dispatched || reply["input_dispatched"] == true {
                "effect_indeterminate"
            } else {
                "not_dispatched"
            }
        );
    }
}
