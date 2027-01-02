use super::*;
use cerebellum_permissions::agent_grants::{BrowserTarget, GrantDemand, GrantSubject};
use cerebellum_permissions::browser_standing_grants::{StandingSubject, NON_PUBLIC_DNS_SUFFIXES};

const PRIVATE_BLOCK_REMEDY: &str =
    "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent.";
const GRANTED_BLOCK_REMEDY: &str = "Chrome blocked this site although it's approved, because Chrome can't match its approval exactly. Ask the person to open the page in Chrome and hand the tab over, then take a snapshot.";

/// Where the extension lets a plan's document requests go. It picks a level by
/// each request's method, redirect hops included.
#[derive(serde::Serialize)]
pub(super) struct Policy {
    fail_closed_on_cancel: bool,
    guard_popups: bool,
    /// GET and HEAD: opening a page there needs only what `navigate` to it
    /// would need on its own.
    load: Level,
    /// Any other or unknown method, such as a cross-site form POST: it can
    /// carry out the action itself there, so it needs the action's approval.
    action: Level,
    /// The public suffix list both levels refer to. It is too large to send twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    public_sites: Option<PublicSites>,
    settle: Settle,
    /// What an `action` request needs at its destination, to name in a refusal.
    #[serde(skip)]
    demand: Demand,
}

#[derive(serde::Serialize)]
struct Level {
    origins: BTreeSet<String>,
    domains: BTreeSet<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    public_sites: bool,
}

struct Demand {
    severity: Severity,
    hazards: BTreeSet<HazardClass>,
}

impl Demand {
    fn load() -> Self {
        Self {
            severity: authorization::Action::Navigate.floor(),
            hazards: BTreeSet::new(),
        }
    }

    /// The refusal detail that lets the agent ask for exactly this at `site`.
    fn detail(&self, site: &str) -> Value {
        let Severity {
            tier,
            credential,
            financial,
        } = self.severity;
        json!({
            "attempted_origin":site,
            "required":{"tier":tier,"credential":credential,"financial":financial},
            "grant_request":{
                "origins":[site],
                "severity_tier":tier,
                "hazards":self.hazards.iter().map(|hazard| hazard.as_str()).collect::<Vec<_>>(),
            },
        })
    }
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
        let action = Demand {
            severity,
            hazards: site_demand_hazards(severity, hazards.clone()),
        };
        let grants: Vec<_> = invocation_grants.into_iter().collect();
        let (load, action_level) = (
            self.policy_level(&Demand::load(), &grants),
            self.policy_level(&action, &grants),
        );
        Policy {
            // An extension that doesn't know one of the policy's fields refuses
            // the plan before any input.
            fail_closed_on_cancel: true,
            guard_popups: true,
            public_sites: (load.public_sites || action_level.public_sites).then(|| PublicSites {
                rules: cerebellum_permissions::public_suffix::pinned_list(),
                excluded_suffixes: NON_PUBLIC_DNS_SUFFIXES,
            }),
            load,
            action: action_level,
            settle: Settle {
                ms: self.planes.navigation_settle_limit.min(30_000),
                quiet_ms: cerebellum_browser::browser::QUIET_MS,
            },
            demand: action,
        }
    }

    /// Every destination that a live approval covers for `demand`.
    fn policy_level(&self, demand: &Demand, invocation_grants: &[&InvocationGrant]) -> Level {
        // The public navigation matcher includes chat sites on purpose: it
        // governs where a request can land, not input on that page. Clicks,
        // keys and typing must pass the origin check on the live page or frame.
        let Demand { severity, hazards } = demand;
        let severity = *severity;
        let mut level = Level {
            origins: invocation_grants
                .iter()
                .filter(|grant| grant.covers(&grant.origin, severity, hazards))
                .map(|grant| grant.origin.clone())
                .collect(),
            domains: BTreeSet::new(),
            public_sites: false,
        };
        if let Some(store) = self.planes.websites.unified_agent_grants() {
            let Some(holder) =
                cerebellum_permissions::permission_scope::authorizing_holder(self.facts)
            else {
                return level;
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
                cerebellum_permissions::grant_enforcement::track(&used);
                match &used.row().subject {
                    GrantSubject::Origin(origin) => {
                        level.origins.insert(origin.clone());
                    }
                    GrantSubject::Domain(domain) => {
                        level.domains.insert(domain.clone());
                    }
                    GrantSubject::AllSites => {
                        level.public_sites = true;
                    }
                    _ => {}
                }
            }
        } else if !cerebellum_permissions::permission_scope::is_worker(self.facts) {
            for row in self.target().grants.live_rows(self.agent()) {
                let sample = match &row.subject {
                    StandingSubject::Origin(origin) => origin.clone(),
                    StandingSubject::Domain(domain) => format!("https://{domain}"),
                    StandingSubject::AllSites => continue,
                };
                if !self
                    .target()
                    .covers(self.agent(), &sample, severity, hazards)
                    || !row.severity().covers(severity)
                    || !hazards.iter().all(|hazard| row.hazards.contains(hazard))
                {
                    continue;
                }
                cerebellum_permissions::grant_enforcement::reply_release::untracked_permission();
                match row.subject {
                    StandingSubject::Origin(origin) => level.origins.insert(origin),
                    StandingSubject::Domain(domain) => level.domains.insert(domain),
                    StandingSubject::AllSites => false,
                };
            }
        }
        level
    }

    /// The refusal for a document that landed on `site` without an approval to
    /// read it, naming the site and the approval it needs.
    pub(super) fn landing_refusal(&self, site: &str, peer: PeerScope) -> Value {
        let load = Demand::load();
        // The connected address only matters to an approval for all public
        // sites. Without one, the site simply isn't approved.
        let address_refused = self.granted_with_peer(
            site,
            load.severity,
            &load.hazards,
            None,
            PeerScope::Eligible,
        );
        let mut reply = if address_refused {
            peer.refusal()
        } else {
            PeerScope::Eligible.refusal()
        };
        if cerebellum_permissions::classification::canonical_grant_origin(site).as_deref()
            != Some(site)
        {
            return reply;
        }
        reply["detail"] = load.detail(site);
        if reply.get("remedy").is_none() {
            reply["remedy"] = json!(format!("The page loaded at {site}, but the person hasn't approved reading that site. Call open_grant with the arguments in detail.grant_request, then take a snapshot. Don't repeat the action."));
        }
        reply
    }
}

impl Policy {
    /// Wait at most `ms` for the page to get quiet after this plan.
    pub(super) fn settle_within(mut self, ms: u64) -> Self {
        self.settle.ms = self.settle.ms.min(ms);
        self
    }

    /// Name what `site` lacked for a request this policy stopped.
    /// `blocked_reply` left the extension's level in the detail.
    pub(super) fn explain_block(&self, mut reply: Value) -> Value {
        if reply["reason"] != "navigation_blocked" {
            return reply;
        }
        let Some(site) = reply["detail"]["attempted_origin"]
            .as_str()
            .map(str::to_owned)
        else {
            return reply;
        };
        let load = Demand::load();
        let (demand, remedy) = if reply["detail"]["approval"] == "load" {
            (&load, format!("Chrome blocked navigation to {site} before sending the request, because the person hasn't approved opening that site. Call open_grant with the arguments in detail.grant_request. Once allowed, read the tab, and navigate it to the site if it shows an error page."))
        } else {
            (&self.demand, format!("Chrome blocked a request that sends data to {site} before sending it. It needs the same approval at that site as the action itself. Call open_grant with the arguments in detail.grant_request. Once allowed, read the tab. The action may already have had other effects, so don't repeat it without asking the person."))
        };
        reply["detail"] = demand.detail(&site);
        reply["remedy"] = json!(remedy);
        reply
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
        .and_then(cerebellum_permissions::classification::canonical_grant_origin)
        .ok_or_else(|| protocol_field_error(reason, "origin"))?;
    let granted = reason == "granted_navigation_blocked";
    reply["detail"] = json!({"attempted_origin":origin});
    if granted {
        reply["remedy"] = json!(GRANTED_BLOCK_REMEDY);
    } else {
        reply["detail"]["approval"] = detail["approval"].clone();
    }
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
