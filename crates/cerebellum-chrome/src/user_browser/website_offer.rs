//! Build a site card for Your Chrome from the live settings and the open
//! consent route. Keep the requested action separate from the offered ceiling.

use super::{consent_unavailable, refusal, Context, InvocationGrant, PeerScope};
use super::{CONSENT_DEADLINE, SITE_DENY};
use cerebellum_permissions::agent_grants::{BrowserTarget, GrantDemand, GrantHolder};
use cerebellum_permissions::authorization::{Severity, OBSERVE};
use cerebellum_permissions::cingulate_client::card::GrantCardRequest;
use cerebellum_permissions::cingulate_client::desk::{DeskSession, Ending, UserBrowserGrant};
use cerebellum_permissions::cingulate_client::subject;
use cerebellum_permissions::computer_grants::ApprovalSettings;
use cerebellum_permissions::consent_card::words::WhichBrowser;
use cerebellum_permissions::consent_card::{
    ConsentCard, ConsentOption, Fact, LateExecution, Phrase, Said, Scope, Target, TargetKind,
    Urgency,
};
use cerebellum_permissions::permission_cards::website_subject::{encode, WebsiteGrantTerms};
use cerebellum_permissions::website_access::{
    all_public_offer, WebsiteAccessDemand, WebsiteAccessOffer,
};
use cerebellum_permissions::website_grants::website_offer::{
    website_access_copy, website_option, Counts, Scopes, Subdomains,
};
use cerebellum_permissions::website_grants::BrowserGrantChoice;
use serde_json::{json, Value};

pub(super) struct FrozenSiteOffer {
    pub(super) card: GrantCardRequest,
    pub(super) subject: String,
    pub(super) grant_ids: Vec<String>,
    pub(super) intent: UserBrowserGrant,
}

impl Context<'_> {
    pub(super) fn freeze_site_offer(
        &self,
        session: &DeskSession<'_>,
        approvals: ApprovalSettings,
        holder: GrantHolder,
        grant: &InvocationGrant,
        peer: PeerScope,
    ) -> Result<FrozenSiteOffer, Value> {
        let device_check = session
            .everyday_device_check(approvals.device_check)
            .map_err(|ending| consent_unavailable(&ending))?;
        let demand = WebsiteAccessDemand::new(grant.severity, &grant.hazards)
            .ok_or_else(|| refusal("severity_ungrantable"))?;
        let site = demand.offer(approvals.website_access);
        let site_terms = WebsiteGrantTerms {
            severity: site.severity(),
            hazards: site.hazards().iter().copied().collect(),
        };
        let mut choices = cerebellum_permissions::permission_cards::user_browser_choices(
            std::slice::from_ref(&grant.origin),
            &grant.hazards,
            grant.severity,
            Some(&holder),
            true,
            approvals.user_browser_all_sites
                && peer == PeerScope::Eligible
                && demand.allows_all_public(),
        );
        let escalation = self.can_already_browse(&holder, &grant.origin, peer);
        let delivery_failed = || consent_unavailable(&Ending::DeliveryFailed);
        let render = |choices: &[BrowserGrantChoice]| -> Result<GrantCardRequest, Value> {
            let ids = choices
                .iter()
                .map(|choice| choice.option_id())
                .collect::<Vec<_>>();
            let public = all_public_offer(site_terms.severity, &site_terms.hazards, &ids)
                .map_err(|_| delivery_failed())?;
            let body = site_question(&grant.origin, site, public, choices, escalation);
            Ok(GrantCardRequest::user_browser_site(
                &body,
                CONSENT_DEADLINE,
                cerebellum_core::call_context::current_call_key().as_deref(),
                None,
            )
            .map_err(|_| delivery_failed())?
            .everyday(approvals.device_check))
        };

        // Older peers omit public alternatives. Rebuild the text as well as
        // the options so the card and the encoded subject describe only usable choices.
        let mut card = render(&choices)?;
        let grant_ids = session.delivered_grant_ids(&card);
        if card.grant_ids != grant_ids {
            choices.retain(|choice| {
                !choice.all_sites() || grant_ids.iter().any(|id| id == choice.option_id())
            });
            card = render(&choices)?;
            if card.grant_ids != grant_ids {
                return Err(delivery_failed());
            }
        }
        let subject = encode(
            &subject::user_browser_site(&grant.origin),
            grant_ids.clone(),
            site_terms.clone(),
            device_check,
        )
        .map_err(|_| delivery_failed())?;
        let intent = UserBrowserGrant {
            holder,
            origin: grant.origin.clone(),
            severity: site_terms.severity,
            hazards: site_terms.hazards,
            first_insert_choices: Vec::new(),
        };
        Ok(FrozenSiteOffer {
            card,
            subject,
            grant_ids,
            intent,
        })
    }

    fn can_already_browse(&self, holder: &GrantHolder, origin: &str, peer: PeerScope) -> bool {
        let store = self.planes.agent_grants;
        let now = store.now_ms();
        let browse = GrantDemand::Browser {
            target: BrowserTarget::UserBrowser,
            origin: origin.into(),
            severity: Severity::new(OBSERVE, false, false),
            hazards: Default::default(),
        };
        // Read rows only for the headline; don't take a grant reservation.
        // The snapshot checks the machine and elapsed lease, not the wall
        // expiry label of a temporary website grant.
        store
            .live_rows(Some(holder.agent_id()), now)
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    &row.holder == holder
                        && store.reusable(row)
                        && peer.permits(row)
                        && browse.covers(row)
                })
            })
    }
}

/// The card for exactly what a call needs, for tests that don't choose the offer.
#[cfg(chrome_fixtures)]
pub fn requested_site_question(
    origin: &str,
    tier: u8,
    hazards: &std::collections::BTreeSet<cerebellum_permissions::authorization::HazardClass>,
    choices: &[BrowserGrantChoice],
) -> Value {
    let demand = WebsiteAccessDemand::new(Severity::new(tier, false, false), hazards).unwrap();
    let site = demand.offer(cerebellum_permissions::website_access::WebsiteAccessMode::ByLevel);
    let public = cerebellum_permissions::website_grants::website_offer::public_of(site, choices);
    site_question(origin, site, public, choices, false)
}

pub fn site_question(
    origin: &str,
    site: WebsiteAccessOffer,
    public: Option<WebsiteAccessOffer>,
    choices: &[BrowserGrantChoice],
    escalation: bool,
) -> Value {
    let (prompt, access_facts) = website_access_copy(WhichBrowser::Yours, site, public, escalation);
    let mut facts = vec![
        Fact::new(Phrase::Browser, Phrase::YourOwnChrome),
        Fact::new(Phrase::Site, Said::as_written(origin)),
    ];
    facts.extend(access_facts);
    let origins = [origin.to_string()];
    let subdomains = Subdomains::of(&origins);
    ConsentCard {
        title: Phrase::AllowAccessInYourChrome.into(),
        prompt: prompt.into(),
        target: Target {
            kind: TargetKind::Site,
            label: Said::as_written(origin),
        },
        facts,
        grants: choices
            .iter()
            .map(|&choice| match choice {
                BrowserGrantChoice::SiteThirtyMinutes => website_option(
                    choice,
                    Scopes::exact(&origins),
                    subdomains,
                    site,
                    Counts::Unsaid,
                ),
                BrowserGrantChoice::OriginAlways => website_option(
                    choice,
                    Scopes::always(&origins),
                    subdomains,
                    site,
                    Counts::Unsaid,
                ),
                _ => website_option(
                    choice,
                    Scopes::default(),
                    Subdomains::None,
                    public.expect("offered public terms"),
                    Counts::Unsaid,
                ),
            })
            .collect(),
        decline: ConsentOption::decline(SITE_DENY, Phrase::DontAllow),
        expires_in: CONSENT_DEADLINE,
        material_damage: true,
        late_execution: LateExecution::Execute,
        urgency: Urgency::High,
        scope: Scope::new()
            .with("browser", "user")
            .with("origins", json!([origin]))
            .with("severity_tier", site.severity().tier)
            .with("hazards", json!(site.hazards())),
    }
    .render()
}
