//! Freeze the choices the consent service can display before looking for an
//! open agent-browser card that the incoming request can share.

use super::agent_enforcement::lasting_choice;
use super::{BrowserGrantChoice, PendingBrowserGrant, Websites};
use crate::agent_grants::{AgentGrants, BrowserTarget, GrantDemand, GrantHolder, RefusedAddress};
use crate::authorization::{HazardClass, Severity, OBSERVE};
use crate::browser_standing_grants::origin_is_public;
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use crate::cingulate_client::card::GrantCardRequest;
use crate::cingulate_client::desk::{DeskSession, Ending};
use crate::cingulate_client::features::CingulateFeatures;
use crate::computer_grants::ApprovalSettings;
use crate::consent_card::words::{Names, SiteAccess, SiteCount, Where, WhichBrowser};
use crate::consent_card::{
    ConsentCard, ConsentOption, Fact, Fonso, LateExecution, Phrase, Said, Target, TargetKind,
    Urgency,
};
use crate::permission_cards::website_subject::{encode, with_local_page, WebsiteGrantTerms};
use crate::website_access::{
    all_public_offer, WebsiteAccessDemand, WebsiteAccessMode, WebsiteAccessOffer,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::Duration;

#[derive(Clone, Copy)]
pub enum WebsiteTiming {
    InCall,
    InAdvance,
}

impl WebsiteTiming {
    pub fn build(
        self,
        body: &Value,
        deadline: Duration,
        requester_ref: Option<&str>,
    ) -> Result<GrantCardRequest, crate::cingulate_client::card::NotACard> {
        let build = match self {
            Self::InCall => GrantCardRequest::website_access_in_call,
            Self::InAdvance => GrantCardRequest::website_access_in_advance,
        };
        build(body, deadline, requester_ref, None)
    }
}

/// How many entries of an Always choice cover a whole domain and its subdomains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subdomains {
    /// Every entry names one exact site.
    None,
    /// Every entry covers a domain and its subdomains.
    All,
    /// Some entries cover a domain and the rest name exact sites.
    Some,
}

impl Subdomains {
    fn of_scopes(scopes: &Scopes) -> Self {
        if scopes.domains.is_empty() {
            Self::None
        } else if scopes.sites.is_empty() {
            Self::All
        } else {
            Self::Some
        }
    }
}

/// On which computers the lasting choices of a card count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// On this one. It shares permissions with no other, so the card doesn't say it.
    Unsaid,
    /// On this one, and the card says it.
    ThisComputer,
    /// On all of these, once the person's device has signed the choice.
    AllComputers(Vec<String>),
}

/// The same for one choice.
pub enum Counts {
    Unsaid,
    ThisComputer,
    /// With what the person's device signs.
    AllComputers(Value),
}

impl Websites {
    /// Find out on which computers the lasting choices of this card can count. Called
    /// once, before the card is built, because Connected Devices is asked for the names
    /// of the computers. `features` is what Approvals offers.
    pub async fn decide_reach(
        &self,
        pending: &mut PendingBrowserGrant,
        features: Option<CingulateFeatures>,
    ) {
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

    #[allow(clippy::too_many_arguments)]
    pub fn freeze_browser_offer(
        &self,
        pending: &mut PendingBrowserGrant,
        body: &mut Value,
        deadline: Duration,
        session: &DeskSession<'_>,
        timing: WebsiteTiming,
        approvals: ApprovalSettings,
        fonso: Option<&Fonso>,
    ) -> Result<(), Ending> {
        if pending.frozen_subject.is_some() {
            return Err(Ending::DeliveryFailed);
        }
        let store = self.unified_grants.as_ref().ok_or(Ending::DeliveryFailed)?;
        let holder = pending.holder.as_ref().ok_or(Ending::DeliveryFailed)?;
        let demand = WebsiteAccessDemand::new(pending.severity, &pending.disclosed_hazards)
            .ok_or(Ending::DeliveryFailed)?;
        let site = demand.offer(approvals.website_access);
        let escalation = is_escalation(store, holder, pending);
        let urgency = if body["params"]["urgency"] == "normal" {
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
                fonso,
            };
            Ok(render_question(asked, offers))
        };
        let candidate = render(pending, &ids, Offers::new())?;
        let card = timing
            .build(&candidate, deadline, None)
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
            *body = render(pending, &delivered, Offers::new())?;
        } else {
            *body = candidate;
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
            *body = render(pending, &delivered, offers)?;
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
pub const WEBSITE_PENDING_REMEDY: &str =
    "Wait for the person's answer. If the request was stopped, re-read before acting.";

/// The whole reply a website permission request gives while it waits for the
/// person, in the agent's own browser and in Your Chrome: approval is
/// pending, the id of the request the person was shown, and the next step.
/// The sites, access levels and choices stay on the card the person reads;
/// what was granted is reported once they answer.
pub fn website_pending_reply(ask_id: &str) -> Value {
    json!({
        "outcome": "consent_pending",
        "ask_id": ask_id,
        "remedy": WEBSITE_PENDING_REMEDY,
    })
}

#[cfg(any(test, permission_fixtures))]
impl Websites {
    /// Check the prepared reply before raising a card replaces it. An earlier
    /// question shown to nobody must not tell a caller to wait for an answer.
    pub async fn unreached_browser_grant_for_test(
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

fn is_escalation(store: &AgentGrants, holder: &GrantHolder, pending: &PendingBrowserGrant) -> bool {
    // Read rows only for the disclosure about existing access. A permission check for dispatch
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
pub fn exact_site_label(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap_or(origin)
}

/// The sites that a choice covers, as its button names them.
#[derive(Default)]
struct Scopes {
    /// Sites that include their subdomains.
    domains: Vec<String>,
    /// Sites that only count exactly.
    sites: Vec<String>,
}

impl Scopes {
    /// Exactly these sites.
    fn exact(origins: &[String]) -> Self {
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
    fn always(origins: &[String]) -> Self {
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

/// Display text shared by both browser cards. Their filed targets and scopes
/// are built separately and do not depend on what fits in the title.
pub fn website_access_copy(
    browser: WhichBrowser,
    site: WebsiteAccessOffer,
    escalation: bool,
    origins: &[String],
    fonso: Option<&Fonso>,
    embedded_local_page: bool,
) -> (Said, Said, Vec<Fact>) {
    let access = site.into();
    let fonso = fonso.cloned();
    let names = Scopes::exact(origins).sites;
    let title = Names::any(names.clone())
        .filter(|_| names.len() <= 3)
        .map(|sites| {
            Said::from(Phrase::CardSiteQuestion {
                fonso: fonso.clone(),
                access,
                sites,
            })
        })
        .filter(|title| title.english().chars().count() <= MAX_WEBSITE_TITLE_CHARS);
    let (title, facts) = match title {
        Some(title) => (title, vec![]),
        None => (
            match names.len() as u64 {
                1 => Phrase::CardSiteQuestionThis {
                    fonso: fonso.clone(),
                    access,
                },
                count => Phrase::CardSiteQuestionCount {
                    fonso: fonso.clone(),
                    access,
                    count,
                },
            }
            .into(),
            vec![Fact::new(Phrase::CardSites, site_names(names))],
        ),
    };
    let mut prompt = vec![match browser {
        WhichBrowser::Own => Phrase::CardSiteOwnBrowser,
        WhichBrowser::Yours => Phrase::CardSiteChrome,
    }];
    match site {
        WebsiteAccessOffer::Browse => {
            prompt.extend([Phrase::CardSiteBrowse, Phrase::CardSiteBrowseCanSave])
        }
        WebsiteAccessOffer::Edit => {
            if escalation {
                prompt.extend([Phrase::CardSiteBrowseAlready, Phrase::CardSiteEditIfAllowed]);
            } else {
                prompt.push(Phrase::CardSiteEdit);
            }
        }
        WebsiteAccessOffer::Full => prompt.push(Phrase::CardSiteFull),
    }
    if embedded_local_page {
        prompt.push(Phrase::CardSiteLocalNetwork { fonso });
    }
    if site == WebsiteAccessOffer::Edit {
        prompt.push(Phrase::CardSiteEditCanSave);
    }
    if matches!(browser, WhichBrowser::Yours)
        && site != WebsiteAccessOffer::Browse
        && origins
            .iter()
            .any(|origin| crate::chat_services::of_origin(origin))
    {
        prompt.push(Phrase::CardChatWriteAsYou);
    }
    (
        title,
        Said::sentences(prompt.into_iter().map(Said::from)),
        facts,
    )
}

const MAX_WEBSITE_TITLE_CHARS: usize = 200;

fn site_names(names: Vec<String>) -> Said {
    Names::any(names).map_or_else(
        || Said::as_written(""),
        |sites| Phrase::TheseSites { sites }.into(),
    )
}

/// One granting choice of a website card. The covered domains use the same
/// scope classification as the grant, not the visible names in the title.
pub fn website_option(
    choice: BrowserGrantChoice,
    origins: &[String],
    site: WebsiteAccessOffer,
    public: Option<WebsiteAccessOffer>,
    counts: Counts,
) -> ConsentOption {
    let time = Duration::from_millis(THIRTY_MINUTES_MS);
    let label = |place| match choice {
        BrowserGrantChoice::SiteThirtyMinutes => Phrase::CardAllowForMinutes { time },
        BrowserGrantChoice::OriginAlways => Phrase::CardAllowAlways { r#where: place },
        BrowserGrantChoice::AllSitesThirtyMinutes => Phrase::CardAllowPublicForMinutes { time },
        BrowserGrantChoice::AllSitesAlways => Phrase::CardAllowPublicAlways { r#where: place },
    };
    let id = choice.option_id();
    let option = match counts {
        Counts::Unsaid => ConsentOption::grant(id, label(Where::Unsaid)),
        Counts::ThisComputer => ConsentOption::grant(id, label(Where::ThisComputer)),
        Counts::AllComputers(grant) => {
            ConsentOption::grant(id, label(Where::Unsaid)).signed(grant, label(Where::ThisComputer))
        }
    };
    if choice.all_sites() {
        // No yes for all public websites includes sending forms.
        let typing_only =
            site == WebsiteAccessOffer::Full && public == Some(WebsiteAccessOffer::Edit);
        let detail = Said::sentences(
            typing_only
                .then_some(Phrase::CardSitePublicTypeNotSend)
                .into_iter()
                .chain([Phrase::CardSitePublicChatException])
                .map(Said::from),
        );
        return option.with_detail(detail).danger();
    }
    let detail = if choice == BrowserGrantChoice::OriginAlways {
        let scopes = Scopes::always(origins);
        let exact = Scopes::exact(origins).sites;
        match Subdomains::of_scopes(&scopes) {
            Subdomains::None => None,
            Subdomains::All if scopes.domains == exact => Some(Phrase::CardSiteSubdomains {
                sites: match scopes.domains.len() {
                    1 => SiteCount::One,
                    _ => SiteCount::Several,
                },
            }),
            Subdomains::Some if scopes.domains.iter().all(|domain| exact.contains(domain)) => {
                Names::any(scopes.domains).map(|sites| Phrase::CardSiteSubdomainsSome { sites })
            }
            // A requested host can be narrower than the domain that Always
            // grants. Name the domains.
            Subdomains::All | Subdomains::Some => Names::any(scopes.domains)
                .map(|domains| Phrase::CardSiteSubdomainsOfDomains { domains }),
        }
    } else {
        None
    };
    match detail {
        Some(detail) => option.with_detail(detail),
        None => option,
    }
}

/// The public sites that a card with these choices offers beside its own sites.
#[cfg(any(test, permission_fixtures))]
pub fn public_of(
    site: WebsiteAccessOffer,
    choices: &[BrowserGrantChoice],
) -> Option<WebsiteAccessOffer> {
    let ids: Vec<_> = choices.iter().map(|choice| choice.option_id()).collect();
    let hazards = site.hazards().iter().copied().collect();
    all_public_offer(site.severity(), &hazards, &ids).unwrap()
}

/// The card that production files for these sites and choices, for tests of cards.
#[cfg(any(test, permission_fixtures))]
pub fn sample_question(
    origins: &[&str],
    site: WebsiteAccessOffer,
    choices: &[BrowserGrantChoice],
    escalation: bool,
    reach: &Reach,
    embedded_local_page: bool,
    fonso: Option<&Fonso>,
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
        fonso,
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
    fonso: Option<&'a Fonso>,
}

/// The card for exactly what a call needs. [`Websites::freeze_browser_offer`]
/// replaces it before anything is filed, because what is offered also depends on the
/// person's settings and on what Approvals can show.
pub fn requested_question(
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
        fonso: None,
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
    let (title, prompt, facts) = website_access_copy(
        WhichBrowser::Own,
        site,
        asked.escalation,
        origins,
        asked.fonso,
        asked.embedded_local_page,
    );
    let named = Scopes::exact(origins).sites;
    ConsentCard {
        title,
        prompt,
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
                website_option(choice, origins, site, public, counts)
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

#[cfg(test)]
mod tests {
    use super::*;
    use BrowserGrantChoice::{AllSitesAlways, AllSitesThirtyMinutes};
    use WebsiteAccessOffer::{Browse, Edit, Full};

    #[test]
    fn public_answers_disclose_chat_exceptions_after_any_narrower_access() {
        const EXCEPTION: &str =
            "In Slack, Discord and Telegram, it still asks you before it types.";
        for (site, public, detail) in [
            (Browse, Browse, EXCEPTION),
            (Edit, Edit, EXCEPTION),
            (Full, Edit, "There it can type, but not send. In Slack, Discord and Telegram, it still asks you before it types."),
        ] {
            for (choice, label) in [
                (
                    AllSitesThirtyMinutes,
                    "Allow on all public websites for 30 minutes",
                ),
                (AllSitesAlways, "Always allow on all public websites"),
            ] {
                let option = json!(website_option(
                    choice,
                    &[],
                    site,
                    Some(public),
                    Counts::Unsaid
                ));
                assert_eq!(option["label"], label);
                assert_eq!(option["detail"], detail);
                assert_eq!(option["group"], "danger");
            }
        }
    }

    #[test]
    fn chat_site_cards_only_disclose_writing_as_you_in_your_chrome() {
        const DISCLOSURE: &str =
            "It can write to anybody there in your name, also to your other Fonsos.";
        let origins = ["https://web.telegram.org".into()];
        for site in [Browse, Edit, Full] {
            for browser in [WhichBrowser::Own, WhichBrowser::Yours] {
                let (_, prompt, _) =
                    website_access_copy(browser, site, false, &origins, None, false);
                let prompt = prompt.english();
                if matches!(browser, WhichBrowser::Yours) && site != Browse {
                    assert!(prompt.ends_with(DISCLOSURE), "{prompt}");
                } else {
                    assert!(!prompt.contains(DISCLOSURE), "{prompt}");
                }
            }
        }
    }
}
