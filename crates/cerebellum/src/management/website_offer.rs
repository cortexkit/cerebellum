//! Freeze the choices the consent service can display before looking for an
//! open agent-browser card that the incoming request can share.

use super::agent_enforcement::lasting_choice;
use super::{BrowserGrantChoice, ManagementPlane, PendingBrowserGrant, PreparedConsent, Question};
use crate::agent_grants::{AgentGrants, BrowserTarget, GrantDemand, GrantHolder, RefusedAddress};
use crate::authorization::{HazardClass, Severity, OBSERVE};
use crate::browser_consent::WebsiteTiming;
use crate::browser_standing_grants::origin_is_public;
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use crate::cingulate_client::desk::{DeskSession, Ending};
use crate::cingulate_client::features::CingulateFeatures;
use crate::consent_card::words::{
    MoreAccess, Names, PublicAccess, SiteAccess, Where, WhichBrowser,
};
use crate::consent_card::{
    ConsentCard, ConsentOption, Fact, LateExecution, Phrase, Said, Target, TargetKind, Urgency,
    MAX_OPTION_LABEL_CHARS,
};
use crate::permission_cards::website_subject::{encode, with_local_page, WebsiteGrantTerms};
use crate::settings::ApprovalSettings;
use crate::website_access::{
    all_public_offer, WebsiteAccessDemand, WebsiteAccessMode, WebsiteAccessOffer,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::Duration;

/// How many entries of an Always choice cover a whole domain and its
/// subdomains. It decides whether, and for which entries, the choice says the
/// answer covers only HTTPS on the standard port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Subdomains {
    /// Every entry names one exact site.
    None,
    /// Every entry covers a domain and its subdomains.
    All,
    /// Some entries cover a domain and the rest name exact sites.
    Some,
}

impl Subdomains {
    /// Classify the Always entries for these requested origins.
    pub(crate) fn of(origins: &[String]) -> Self {
        let domains = origins
            .iter()
            .filter(|origin| crate::browser_standing_grants::domain_scope(origin).is_some())
            .count();
        if domains == 0 {
            Self::None
        } else if domains == origins.len() {
            Self::All
        } else {
            Self::Some
        }
    }
}

/// On which computers the lasting choices of a card count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// On this one. It shares permissions with no other, so the card doesn't say it.
    Unsaid,
    /// On this one, and the card says it.
    ThisComputer,
    /// On all of these, once the person's device has signed the choice.
    AllComputers(Vec<String>),
}

/// The same for one choice.
pub(crate) enum Counts {
    Unsaid,
    ThisComputer,
    /// With what the person's device signs.
    AllComputers(Value),
}

impl ManagementPlane {
    /// Find out on which computers the lasting choices of this card can count. Called
    /// once, before the card is built, because Connected Devices is asked for the names
    /// of the computers. `features` is what Approvals offers.
    pub(crate) async fn decide_reach(
        &self,
        question: &mut Question,
        features: Option<CingulateFeatures>,
    ) {
        let PreparedConsent::Browser(pending) = &mut question.prepared else {
            return;
        };
        let (Some(store), Some(holder)) = (&self.unified_grants, &pending.holder) else {
            return;
        };
        if !pending.choices.iter().any(|choice| choice.lasting()) || !store.in_a_group() {
            return;
        }
        // An Approvals without the second one would ask for the device check on every
        // signed choice, also where the person has switched that off.
        let can_be_signed =
            features.is_some_and(|features| features.option_grant && features.card_check_setting);
        // Each computer means another machine by a name that isn't public. A site that is
        // reached at a private address here is one of those, too: a shared permission
        // didn't count for it, and another one wouldn't either.
        let public = pending.authorized_origins.iter().all(|origin| {
            let conversation = (holder, pending.conversation_key.as_str());
            origin_is_public(origin) && store.address_refusals.get(conversation, origin).is_none()
        });
        let computers = if can_be_signed && public {
            store.computers_to_offer().await
        } else {
            None
        };
        pending.reach = computers.map_or(Reach::ThisComputer, Reach::AllComputers);
    }

    pub(crate) fn freeze_browser_offer(
        &self,
        question: &mut Question,
        session: &DeskSession<'_>,
        timing: WebsiteTiming,
        approvals: ApprovalSettings,
    ) -> Result<(), Ending> {
        let PreparedConsent::Browser(pending) = &mut question.prepared else {
            return Ok(());
        };
        if pending.frozen_subject.is_some() {
            return Err(Ending::DeliveryFailed);
        }
        let store = self.unified_grants.as_ref().ok_or(Ending::DeliveryFailed)?;
        let holder = pending.holder.as_ref().ok_or(Ending::DeliveryFailed)?;
        let demand = WebsiteAccessDemand::new(pending.severity, &pending.disclosed_hazards)
            .ok_or(Ending::DeliveryFailed)?;
        let site = demand.offer(approvals.website_access);
        let escalation = is_escalation(store, holder, pending);
        let urgency = if question.body["params"]["urgency"] == "normal" {
            Urgency::Normal
        } else {
            Urgency::High
        };

        let conversation = (holder, pending.conversation_key.as_str());
        let refused: Vec<_> = pending
            .authorized_origins
            .iter()
            .filter_map(|origin| store.address_refusals.get(conversation, origin))
            .collect();
        pending.embedded_local_page = refused.contains(&RefusedAddress::EmbeddedPage);
        // A yes for all public sites never counts at a local address, so the Fonso would
        // be refused again.
        let at_local_address = refused
            .iter()
            .any(|address| *address != RefusedAddress::NotKnown);
        if !demand.allows_all_public() || at_local_address {
            pending.choices.retain(|choice| !choice.all_sites());
        }
        if approvals.browser_all_sites {
            crate::permission_cards::prioritize_all_sites(&mut pending.choices);
        }
        let terms = WebsiteGrantTerms {
            severity: site.severity(),
            hazards: site.hazards().iter().copied().collect(),
        };
        let ids = pending.grant_ids();
        let render = |pending: &PendingBrowserGrant, ids: &[String], offers: Offers| {
            let public = all_public_offer(terms.severity, &terms.hazards, ids)
                .map_err(|_| Ending::DeliveryFailed)?;
            let asked = Asked {
                origins: &pending.authorized_origins,
                choices: &pending.choices,
                embedded_local_page: pending.embedded_local_page,
                site,
                public,
                urgency,
                escalation,
            };
            Ok(render_question(asked, offers))
        };
        let candidate = render(pending, &ids, Offers::new())?;
        let card = timing
            .build(&candidate, question.deadline, None)
            .map_err(|_| Ending::DeliveryFailed)?;
        let delivered = session.delivered_grant_ids(&card);
        if pending
            .choices
            .iter()
            .filter(|choice| !choice.all_sites())
            .any(|choice| !delivered.iter().any(|id| choice.option_id() == id))
        {
            return Err(Ending::DeliveryFailed);
        }
        if ids != delivered {
            pending
                .choices
                .retain(|choice| delivered.iter().any(|id| choice.option_id() == id));
            if pending.grant_ids() != delivered {
                return Err(Ending::DeliveryFailed);
            }
            question.body = render(pending, &delivered, Offers::new())?;
        } else {
            question.body = candidate;
        }

        // The device check is attached by the caller when it raises this card.
        let subject = encode(
            &pending.base_subject(),
            delivered.clone(),
            terms.clone(),
            false,
        )
        .map(|subject| with_local_page(subject, pending.embedded_local_page))
        .map_err(|_| Ending::DeliveryFailed)?;
        if pending.reach != Reach::Unsaid {
            // The subject says what each choice means, for the answer as well.
            let offers = pending.offers(store, &subject, &delivered);
            question.body = render(pending, &delivered, offers)?;
        }
        pending.frozen_subject = Some(subject);
        pending.severity = terms.severity;
        pending.disclosed_hazards = terms.hazards;
        Ok(())
    }
}

/// What each lasting choice says and carries.
type Offers = Vec<(BrowserGrantChoice, Counts)>;

impl PendingBrowserGrant {
    /// All lasting choices of a card are signed ones, or none is.
    fn offers(&self, store: &AgentGrants, subject: &str, grant_ids: &[String]) -> Offers {
        let lasting = || self.choices.iter().copied().filter(|one| one.lasting());
        let signed = || {
            let (Reach::AllComputers(computers), Some(holder)) = (&self.reach, &self.holder) else {
                return None;
            };
            let choices = lasting()
                .map(|choice| lasting_choice(holder.agent_id(), subject, grant_ids, choice))
                .collect::<Option<Vec<_>>>()?;
            let signed = store.offers(&choices, computers)?;
            Some(lasting().zip(signed.into_iter().map(Counts::AllComputers)))
        };
        match signed() {
            Some(signed) => signed.collect(),
            None => lasting().map(|one| (one, Counts::ThisComputer)).collect(),
        }
    }
}

/// The next step a website permission request gives the agent while the
/// person has not answered. A program suspended on any other card gets it too
/// (see `codemode::word_held_consent`). Cerebellum never repeats the request for the
/// agent, and a stopped request may have left the page changed.
pub(crate) const WEBSITE_PENDING_REMEDY: &str =
    "Wait for the person's answer. If the request was stopped, re-read before acting.";

/// The whole reply a website permission request gives while it waits for the
/// person, in the agent's own browser and in Your Chrome: approval is
/// pending, the id of the request the person was shown, and the next step.
/// The sites, access levels and choices stay on the card the person reads;
/// what was granted is reported once they answer.
pub(crate) fn website_pending_reply(ask_id: &str) -> Value {
    json!({
        "outcome": "consent_pending",
        "ask_id": ask_id,
        "remedy": WEBSITE_PENDING_REMEDY,
    })
}

#[cfg(test)]
impl ManagementPlane {
    /// Check the prepared reply before raising a card replaces it. An earlier
    /// question shown to nobody must not tell a caller to wait for an answer.
    pub(crate) async fn unreached_browser_grant_for_test(
        &self,
        conversation_key: &str,
        origin: &str,
    ) -> Option<String> {
        let (reply, question) = self
            .open_browser_grant_at_tier(
                conversation_key,
                vec![origin.into()],
                vec![],
                None,
                true,
                None,
            )
            .await
            .unwrap();
        assert!(question.is_some(), "{reply}");
        let previous = reply.get("previous_request")?;
        assert_eq!(previous["disposition"], "not_put_to_anyone", "{reply}");
        let remedy = previous["remedy"].as_str().unwrap().to_lowercase();
        for loop_word in ["ask again", "retry", "wait"] {
            assert!(!remedy.contains(loop_word), "{remedy}");
        }
        Some(previous["ask_id"].as_str().unwrap().to_string())
    }
}

impl Question {
    /// Turn the reply prepared before the card was raised into the reply for
    /// a card that is now waiting under `ask_id`, the id the consent service
    /// gave it. For a website permission request, the prepared reply lists
    /// the requested sites and terms, so it is replaced whole by
    /// [`website_pending_reply`]. Before that, the first site the card asks
    /// about is handed to the codemode call detail, which routes a held call
    /// (and names the site when a route that cannot hold the call refuses it)
    /// without putting it in the reply the agent reads. Sites already covered
    /// are not on the card, so they are never named. Other questions keep
    /// their reply and only take the raised id.
    pub(crate) fn note_pending(&self, ask_id: &str, reply: &mut Value) {
        let PreparedConsent::Browser(pending) = &self.prepared else {
            reply["ask_id"] = json!(ask_id);
            return;
        };
        if let Some(origin) = pending.authorized_origins.first() {
            crate::codemode::origin(origin);
        }
        *reply = website_pending_reply(ask_id);
    }
}

fn is_escalation(store: &AgentGrants, holder: &GrantHolder, pending: &PendingBrowserGrant) -> bool {
    // Read rows only to choose the headline. A permission check for dispatch
    // could make the call wait for revocation notices; wording must not do that.
    // The snapshot already checks the machine and lease. A temporary website
    // grant's wall expiry is only a label.
    let now = store.now_ms();
    let rows = store
        .live_rows(Some(holder.agent_id()), now)
        .unwrap_or_default();
    pending.authorized_origins.iter().any(|origin| {
        let demand = |severity, hazards| GrantDemand::Browser {
            target: BrowserTarget::AgentProfile,
            origin: origin.clone(),
            severity,
            hazards,
        };
        let read = demand(Severity::new(OBSERVE, false, false), Default::default());
        let requested = demand(pending.severity, pending.disclosed_hazards.clone());
        let mut can_read = false;
        for row in &rows {
            if &row.holder == holder && store.reusable(row) {
                if requested.covers(row) {
                    return false;
                }
                can_read |= read.covers(row);
            }
        }
        can_read
    })
}

/// A canonical HTTPS origin can be displayed without the scheme, but a
/// non-default port or insecure scheme is part of the choice the person sees.
pub(crate) fn exact_site_label(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap_or(origin)
}

/// The sites that a choice covers, as its button names them.
#[derive(Default)]
pub(crate) struct Scopes {
    /// Sites that include their subdomains.
    domains: Vec<String>,
    /// Sites that only count exactly.
    sites: Vec<String>,
}

impl Scopes {
    /// Exactly these sites.
    pub(crate) fn exact(origins: &[String]) -> Self {
        Self {
            domains: Vec::new(),
            sites: origins
                .iter()
                .map(|one| exact_site_label(one).into())
                .collect(),
        }
    }

    /// What a lasting yes for these sites covers. It includes the subdomains of a public
    /// site. This is only for the words: the filed scope has the sites in their own order.
    pub(crate) fn always(origins: &[String]) -> Self {
        let mut scopes = Self::default();
        for origin in origins {
            let (list, name) = match crate::browser_standing_grants::domain_scope(origin) {
                Some(domain) => (&mut scopes.domains, domain.to_string()),
                None => (&mut scopes.sites, exact_site_label(origin).to_string()),
            };
            if !list.contains(&name) {
                list.push(name);
            }
        }
        scopes
    }
}

impl From<WebsiteAccessOffer> for SiteAccess {
    fn from(offer: WebsiteAccessOffer) -> Self {
        match offer {
            WebsiteAccessOffer::Browse => Self::Browse,
            WebsiteAccessOffer::Edit => Self::Edit,
            WebsiteAccessOffer::Full => Self::Full,
        }
    }
}

pub(crate) fn access_name(offer: WebsiteAccessOffer) -> &'static str {
    SiteAccess::from(offer).name()
}

/// The card's first line and the facts that explain its access levels.
///
/// The first line names the browser and the level offered on the listed
/// sites. An `escalation` card is put to an agent that can already browse
/// those sites, so it raises the level instead of allowing one. A card that
/// offers Browse or Edit anywhere, including on eligible public sites, also
/// warns that those limits bind the agent and not the site.
pub(crate) fn website_access_copy(
    browser: WhichBrowser,
    site: WebsiteAccessOffer,
    public: Option<WebsiteAccessOffer>,
    escalation: bool,
) -> (Phrase, Vec<Fact>) {
    let access = SiteAccess::from(site);
    let public_access = match public {
        None => PublicAccess::None,
        Some(WebsiteAccessOffer::Browse) => PublicAccess::Browse,
        // Public choices never grant Full site access.
        Some(WebsiteAccessOffer::Edit | WebsiteAccessOffer::Full) => PublicAccess::Edit,
    };
    let more = match (site, escalation) {
        (WebsiteAccessOffer::Edit, true) => Some(MoreAccess::Edit),
        (WebsiteAccessOffer::Full, true) => Some(MoreAccess::Full),
        _ => None,
    };
    let question = match more {
        Some(access) => Phrase::AskForMoreWebsiteAccess {
            browser,
            access,
            public: public_access,
        },
        None => Phrase::AskForWebsiteAccess {
            browser,
            access,
            public: public_access,
        },
    };
    let mut facts = vec![Fact::new(
        Phrase::AccessOnListedSites { access },
        Phrase::WhatAccessCovers { access },
    )];
    if let Some(public) = public {
        let access = SiteAccess::from(public);
        facts.push(Fact::new(
            Phrase::AccessOnPublicSites { access },
            Said::sentences([
                Phrase::WhatAccessCovers { access }.into(),
                Phrase::PublicSitesAskAgain.into(),
            ]),
        ));
    }
    if site != WebsiteAccessOffer::Full || public.is_some() {
        facts.push(Fact::new(Phrase::Warning, Phrase::SiteCanSaveByItself));
    }
    (question, facts)
}

/// One granting choice of a website card. `scopes` names the sites the
/// choice covers, and `subdomains` says which of an Always choice's entries
/// cover a whole domain; public-sites choices ignore both.
/// `counts` matters only for a lasting choice.
pub(crate) fn website_option(
    choice: BrowserGrantChoice,
    scopes: Scopes,
    subdomains: Subdomains,
    offer: WebsiteAccessOffer,
    counts: Counts,
) -> ConsentOption {
    let time = Duration::from_millis(THIRTY_MINUTES_MS);
    let domains = Names::any(scopes.domains);
    let sites = Names::any(scopes.sites);
    let label = |place| -> Said {
        match (choice, &sites) {
            (BrowserGrantChoice::SiteThirtyMinutes, Some(sites)) => {
                let sites = sites.clone();
                Phrase::AllowOnSitesForAWhile { sites, time }.into()
            }
            (BrowserGrantChoice::SiteThirtyMinutes, None) => {
                Phrase::AllowOnListedSitesForAWhile { time }.into()
            }
            (BrowserGrantChoice::OriginAlways, _) => Phrase::AlwaysAllowOnSites {
                sites: sites.clone(),
                domains: domains.clone(),
                r#where: place,
            }
            .into(),
            (BrowserGrantChoice::AllSitesThirtyMinutes, _) => {
                Phrase::AllowOnPublicSitesForAWhile { time }.into()
            }
            (BrowserGrantChoice::AllSitesAlways, _) => {
                Phrase::AlwaysAllowOnPublicSites { r#where: place }.into()
            }
        }
    };
    let listed = |place| -> Said {
        if choice == BrowserGrantChoice::SiteThirtyMinutes {
            Phrase::AllowOnListedSitesForAWhile { time }.into()
        } else {
            Phrase::AlwaysAllowOnListedSites { r#where: place }.into()
        }
    };
    let access = SiteAccess::from(offer);
    let mut covers = vec![Phrase::NamedAccessCovers { access }];
    if choice.all_sites() {
        covers.push(Phrase::PublicSitesAskAgain);
    }
    match choice {
        // A timed approval is held in memory, so a service restart ends it before
        // its 30 minutes are up.
        BrowserGrantChoice::SiteThirtyMinutes | BrowserGrantChoice::AllSitesThirtyMinutes => {
            covers.push(Phrase::EndsEarlyAfterARestart);
        }
        // A domain-wide answer matches only HTTPS pages on the default port. Exact sites
        // keep their own scheme and port.
        BrowserGrantChoice::OriginAlways => match subdomains {
            Subdomains::None => {}
            Subdomains::All => covers.push(Phrase::OnlyOverHttps),
            Subdomains::Some => covers.push(Phrase::SubdomainsOnlyOverHttps),
        },
        BrowserGrantChoice::AllSitesAlways => {}
    }
    let mut detail = vec![Said::sentences(covers.into_iter().map(Said::from))];
    // The details below stand under both labels of a signed choice, so both leave the
    // sites out if the longer one has no room for them.
    let longest = match counts {
        Counts::Unsaid => label(Where::Unsaid),
        Counts::ThisComputer | Counts::AllComputers(_) => label(Where::ThisComputer),
    };
    let fits = longest.english().chars().count() <= MAX_OPTION_LABEL_CHARS;
    let says = |place| if fits { label(place) } else { listed(place) };
    let id = choice.option_id();
    let option = match counts {
        Counts::Unsaid => ConsentOption::grant(id, says(Where::Unsaid)),
        Counts::ThisComputer => ConsentOption::grant(id, says(Where::ThisComputer)),
        Counts::AllComputers(grant) => {
            ConsentOption::grant(id, says(Where::Unsaid)).signed(grant, says(Where::ThisComputer))
        }
    };
    if !fits {
        // Keep the entire list on this choice. The card's target names exact
        // sites, whereas Always can cover their domains and subdomains.
        detail.extend(domains.map(|domains| Phrase::DomainsAre { domains }.into()));
        detail.extend(sites.map(|sites| Phrase::SitesAre { sites }.into()));
    }
    let option = option.with_detail(Said::lines(detail));
    if choice.all_sites() {
        option.danger()
    } else {
        option
    }
}

/// The public sites that a card with these choices offers beside its own sites.
#[cfg(test)]
pub(crate) fn public_of(
    site: WebsiteAccessOffer,
    choices: &[BrowserGrantChoice],
) -> Option<WebsiteAccessOffer> {
    let ids: Vec<_> = choices.iter().map(|choice| choice.option_id()).collect();
    let hazards = site.hazards().iter().copied().collect();
    all_public_offer(site.severity(), &hazards, &ids).unwrap()
}

/// The card that production files for these sites and choices, for tests of cards.
#[cfg(test)]
pub(crate) fn sample_question(
    origins: &[&str],
    site: WebsiteAccessOffer,
    choices: &[BrowserGrantChoice],
    escalation: bool,
    reach: &Reach,
    embedded_local_page: bool,
) -> Value {
    let origins: Vec<_> = origins.iter().map(|&origin| origin.to_owned()).collect();
    let lasting = choices.iter().copied().filter(|one| one.lasting());
    let offers = match reach {
        Reach::Unsaid => Offers::new(),
        Reach::ThisComputer => lasting.map(|one| (one, Counts::ThisComputer)).collect(),
        Reach::AllComputers(computers) => lasting
            .map(|one| (one, Counts::AllComputers(json!({"computers": computers}))))
            .collect(),
    };
    let asked = Asked {
        origins: &origins,
        choices,
        embedded_local_page,
        site,
        public: public_of(site, choices),
        urgency: Urgency::High,
        escalation,
    };
    render_question(asked, offers)
}

/// What a website card asks.
struct Asked<'a> {
    origins: &'a [String],
    choices: &'a [BrowserGrantChoice],
    embedded_local_page: bool,
    site: WebsiteAccessOffer,
    public: Option<WebsiteAccessOffer>,
    urgency: Urgency,
    escalation: bool,
}

/// The card for exactly what a call needs. [`ManagementPlane::freeze_browser_offer`]
/// replaces it before anything is filed, because what is offered also depends on the
/// person's settings and on what Approvals can show.
pub(crate) fn requested_question(
    origins: &[String],
    hazards: &BTreeSet<HazardClass>,
    severity: Severity,
    urgency: Urgency,
    choices: &[BrowserGrantChoice],
) -> Value {
    let site = WebsiteAccessDemand::new(severity, hazards)
        .map_or(WebsiteAccessOffer::Full, |demand| {
            demand.offer(WebsiteAccessMode::ByLevel)
        });
    let ids: Vec<_> = choices.iter().map(|choice| choice.option_id()).collect();
    let terms = site.hazards().iter().copied().collect();
    // Without a choice there are no terms. Such a card is refused before it's filed.
    let public = all_public_offer(site.severity(), &terms, &ids).unwrap_or(None);
    let asked = Asked {
        origins,
        choices,
        embedded_local_page: false,
        site,
        public,
        urgency,
        escalation: false,
    };
    render_question(asked, Offers::new())
}

fn render_question(asked: Asked<'_>, mut offers: Offers) -> Value {
    let Asked {
        origins,
        choices,
        site,
        public,
        ..
    } = asked;
    let subdomains = Subdomains::of(origins);
    let (prompt, mut facts) =
        website_access_copy(WhichBrowser::Own, site, public, asked.escalation);
    if asked.embedded_local_page {
        // A yes for a site also lets the Fonso see what the site embeds from the person's
        // own network. The site's name doesn't tell the person that.
        let fact = Fact::new(Phrase::YourOwnNetwork, Phrase::ShowsYourOwnNetwork);
        facts.insert(0, fact);
    }
    let named = Scopes::exact(origins).sites;
    ConsentCard {
        title: Phrase::AllowBrowserAccess.into(),
        prompt: prompt.into(),
        target: Target {
            kind: TargetKind::Site,
            label: match &named[..] {
                [only] => Said::as_written(only),
                _ => Names::any(named).map_or_else(
                    || Said::as_written(""),
                    |sites| Phrase::TheseSites { sites }.into(),
                ),
            },
        },
        facts,
        grants: choices
            .iter()
            .map(|&choice| {
                let offer = offers.iter().position(|(offered, _)| *offered == choice);
                let counts = offer.map_or(Counts::Unsaid, |at| offers.swap_remove(at).1);
                let (scopes, offer) = match choice {
                    BrowserGrantChoice::SiteThirtyMinutes => (Scopes::exact(origins), site),
                    BrowserGrantChoice::OriginAlways => (Scopes::always(origins), site),
                    BrowserGrantChoice::AllSitesThirtyMinutes
                    | BrowserGrantChoice::AllSitesAlways => (
                        Scopes::default(),
                        public.expect("public terms for an offered public choice"),
                    ),
                };
                website_option(choice, scopes, subdomains, offer, counts)
            })
            .collect(),
        decline: ConsentOption::decline(super::BROWSER_GRANT_DECLINE, Phrase::DontAllow),
        expires_in: super::PHONE_CONSENT_DEADLINE,
        material_damage: true,
        late_execution: LateExecution::Execute,
        urgency: asked.urgency,
        scope: super::browser_grant_scope(
            origins,
            &site
                .hazards()
                .iter()
                .map(|hazard| hazard.as_str().into())
                .collect::<Vec<_>>(),
            site.severity(),
        ),
    }
    .render()
}
