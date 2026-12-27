//! Freeze the choices the consent service can display before looking for an
//! open agent-browser card that the incoming request can share.

use super::agent_enforcement::lasting_choice;
use super::{BrowserGrantChoice, ManagementPlane, PendingBrowserGrant, PreparedConsent, Question};
use crate::agent_grants::{AgentGrants, BrowserTarget, GrantDemand, GrantHolder, RefusedAddress};
use crate::authorization::{Severity, OBSERVE};
use crate::browser_consent::WebsiteTiming;
use crate::browser_standing_grants::origin_is_public;
use crate::cingulate_client::desk::{DeskSession, Ending};
use crate::cingulate_client::features::CingulateFeatures;
use crate::consent_card::{
    ConsentCard, ConsentOption, Fact, LateExecution, Phrase, Said, Target, TargetKind, Urgency,
    MAX_OPTION_LABEL_CHARS,
};
use crate::permission_cards::website_subject::{encode, with_local_page, WebsiteGrantTerms};
use crate::settings::ApprovalSettings;
use crate::website_access::{all_public_offer, WebsiteAccessDemand, WebsiteAccessOffer};
use serde_json::{json, Value};

/// What a public-sites choice still leaves to a separate card. Public choices
/// never grant Full site access.
const PUBLIC_LIMITS: &str = "The Fonso needs separate approval for actions the browser recognizes as saving, sending, posting or submitting forms.";

/// Browse and Edit limit what the agent does, not what a site does when the
/// agent clicks or types, so every card offering either level says so.
const SITE_RESPONSE_WARNING: &str = "A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds.";

/// A yes for a site also lets the Fonso see what the site embeds from the person's own
/// network. The site's name doesn't tell the person that, so the card does.
const LOCAL_PAGE_LABEL: &str = "Your own network";
const LOCAL_PAGE_FACT: &str = "This page also shows content from your own network. If you allow it, the Fonso sees that, too.";

/// A timed approval is held in memory, so a service restart ends it before
/// its 30 minutes are up.
const TIMED_NOTE: &str = "Ends early if Browser and Computer Use restarts.";

/// A domain-wide Always answer matches only HTTPS pages on the default port.
const DOMAIN_PORT_NOTE: &str = "Only over HTTPS on the standard port (443).";

/// The same rule when an Always choice also names exact sites, which keep
/// their own scheme and port.
const MIXED_DOMAIN_PORT_NOTE: &str =
    "Entries that include subdomains: only over HTTPS on the standard port (443).";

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

/// What the button of a lasting choice says when it counts on this computer only,
/// although the person has others.
pub(crate) const HERE: &str = " on this computer";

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
            Ok(render_question(
                pending, site, public, urgency, escalation, offers,
            ))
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

pub(crate) fn always_site_label(origin: &str) -> String {
    crate::browser_standing_grants::domain_scope(origin).map_or_else(
        || exact_site_label(origin).into(),
        |domain| format!("{domain} and its subdomains"),
    )
}

pub(crate) fn access_name(offer: WebsiteAccessOffer) -> &'static str {
    match offer {
        WebsiteAccessOffer::Browse => "Browse",
        WebsiteAccessOffer::Edit => "Edit",
        WebsiteAccessOffer::Full => "Full site access",
    }
}

fn access_detail(offer: WebsiteAccessOffer) -> &'static str {
    match offer {
        WebsiteAccessOffer::Browse => "Read pages and click ordinary links and buttons.",
        WebsiteAccessOffer::Edit => "Browse, type and change form fields.",
        WebsiteAccessOffer::Full => {
            "Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check."
        }
    }
}

/// The card's first line and the facts that explain its access levels.
///
/// The first line names the browser and the level offered on the listed
/// sites. An `escalation` card is put to an agent that can already browse
/// those sites, so it raises the level instead of allowing one. A card that
/// offers Browse or Edit anywhere, including on eligible public sites, also
/// warns that those limits bind the agent and not the site.
pub(crate) fn website_access_copy(
    browser: &str,
    site: WebsiteAccessOffer,
    public: Option<WebsiteAccessOffer>,
    escalation: bool,
) -> (Said, Vec<Fact>) {
    let site_name = access_name(site);
    let mut prompt = format!(
        "{browser}: {}",
        match (site, escalation) {
            (WebsiteAccessOffer::Edit, true) => "increase access to Edit",
            (WebsiteAccessOffer::Full, true) => "switch to Full site access",
            (WebsiteAccessOffer::Browse, _) => "allow Browse access",
            (WebsiteAccessOffer::Edit, false) => "allow Edit access",
            (WebsiteAccessOffer::Full, false) => "allow Full site access",
        }
    );
    if public.is_some() {
        prompt.push_str(" on the listed sites");
    }
    if site == WebsiteAccessOffer::Full {
        prompt.push_str(", including sign-in and payment forms");
    }
    let mut facts = vec![Fact::new(
        Said::no_phrase_yet(format!("{site_name} on the listed sites")),
        Said::no_phrase_yet(access_detail(site)),
    )];
    if let Some(public) = public {
        let name = access_name(public);
        prompt.push_str(&format!(", or {name} on eligible public sites"));
        facts.push(Fact::new(
            Said::no_phrase_yet(format!("{name} on eligible public sites")),
            Said::no_phrase_yet(format!("{} {PUBLIC_LIMITS}", access_detail(public))),
        ));
    }
    prompt.push('?');
    if site != WebsiteAccessOffer::Full || public.is_some() {
        facts.push(Fact::new(
            Said::no_phrase_yet("Warning"),
            Said::no_phrase_yet(SITE_RESPONSE_WARNING),
        ));
    }
    (Said::no_phrase_yet(prompt), facts)
}

/// One granting choice of a website card. `scopes` names the sites the
/// choice covers, and `subdomains` says which of an Always choice's entries
/// cover a whole domain; public-sites choices ignore both.
/// `counts` matters only for a lasting choice.
pub(crate) fn website_option(
    choice: BrowserGrantChoice,
    scopes: &str,
    subdomains: Subdomains,
    offer: WebsiteAccessOffer,
    counts: Counts,
) -> ConsentOption {
    let mut label = match choice {
        BrowserGrantChoice::SiteThirtyMinutes => {
            format!("Allow on {scopes} for up to 30 minutes")
        }
        BrowserGrantChoice::OriginAlways => format!("Always allow on {scopes}"),
        BrowserGrantChoice::AllSitesThirtyMinutes => {
            "Allow on eligible public sites for up to 30 minutes".into()
        }
        BrowserGrantChoice::AllSitesAlways => "Always allow on eligible public sites".into(),
    };
    let mut detail = format!("{}: {}", access_name(offer), access_detail(offer));
    if choice.all_sites() {
        detail.push(' ');
        detail.push_str(PUBLIC_LIMITS);
    }
    match choice {
        BrowserGrantChoice::SiteThirtyMinutes | BrowserGrantChoice::AllSitesThirtyMinutes => {
            detail.push(' ');
            detail.push_str(TIMED_NOTE);
        }
        BrowserGrantChoice::OriginAlways => match subdomains {
            Subdomains::None => {}
            Subdomains::All => {
                detail.push(' ');
                detail.push_str(DOMAIN_PORT_NOTE);
            }
            Subdomains::Some => {
                detail.push(' ');
                detail.push_str(MIXED_DOMAIN_PORT_NOTE);
            }
        },
        BrowserGrantChoice::AllSitesAlways => {}
    }
    // The details below stand under both labels of a signed choice, so both leave the
    // sites out if the longer one has no room for them.
    let room = match counts {
        Counts::Unsaid => MAX_OPTION_LABEL_CHARS,
        Counts::ThisComputer | Counts::AllComputers(_) => MAX_OPTION_LABEL_CHARS - HERE.len(),
    };
    if !choice.all_sites() && label.chars().count() > room {
        // Keep the entire list on this choice. The card's target names exact
        // sites, whereas Always can cover their domains and subdomains.
        label = if choice == BrowserGrantChoice::SiteThirtyMinutes {
            "Allow for up to 30 minutes on the sites listed below"
        } else {
            "Always allow on the sites listed below"
        }
        .into();
        detail.push_str("\nSites: ");
        detail.push_str(scopes);
    }
    let here = Said::no_phrase_yet(format!("{label}{HERE}"));
    let label = Said::no_phrase_yet(label);
    let option = match counts {
        Counts::Unsaid => ConsentOption::grant(choice.option_id(), label),
        Counts::ThisComputer => ConsentOption::grant(choice.option_id(), here),
        Counts::AllComputers(grant) => {
            ConsentOption::grant(choice.option_id(), label).signed(grant, here)
        }
    };
    let option = option.with_detail(Said::no_phrase_yet(detail));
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
    let pending = PendingBrowserGrant {
        can_record: true,
        holder: None,
        conversation_key: "conversation".into(),
        authorized_origins: origins.iter().map(|&origin| origin.into()).collect(),
        disclosed_hazards: site.hazards().iter().copied().collect(),
        severity: site.severity(),
        choices: choices.to_vec(),
        frozen_subject: None,
        reach: reach.clone(),
        standing_agent: None,
        embedded_local_page,
    };
    let lasting = choices.iter().copied().filter(|one| one.lasting());
    let offers = match reach {
        Reach::Unsaid => Offers::new(),
        Reach::ThisComputer => lasting.map(|one| (one, Counts::ThisComputer)).collect(),
        Reach::AllComputers(computers) => lasting
            .map(|one| (one, Counts::AllComputers(json!({"computers": computers}))))
            .collect(),
    };
    let public = public_of(site, choices);
    render_question(&pending, site, public, Urgency::High, escalation, offers)
}

fn render_question(
    pending: &PendingBrowserGrant,
    site: WebsiteAccessOffer,
    public: Option<WebsiteAccessOffer>,
    urgency: Urgency,
    escalation: bool,
    mut offers: Offers,
) -> Value {
    let exact = pending
        .authorized_origins
        .iter()
        .map(|origin| exact_site_label(origin))
        .collect::<Vec<_>>();
    let mut standing = Vec::new();
    for origin in &pending.authorized_origins {
        let scope = always_site_label(origin);
        if !standing.contains(&scope) {
            standing.push(scope);
        }
    }
    let domain_scopes = super::join_words(
        &standing.iter().map(String::as_str).collect::<Vec<_>>(),
        "and",
    );
    let exact_scopes = super::join_words(&exact, "and");
    let subdomains = Subdomains::of(&pending.authorized_origins);
    let (prompt, mut facts) = website_access_copy("Fonso's own browser", site, public, escalation);
    if pending.embedded_local_page {
        facts.insert(
            0,
            Fact::new(
                Said::no_phrase_yet(LOCAL_PAGE_LABEL),
                Said::no_phrase_yet(LOCAL_PAGE_FACT),
            ),
        );
    }
    ConsentCard {
        title: Said::no_phrase_yet("Allow browser access"),
        prompt,
        target: Target {
            kind: TargetKind::Site,
            label: Said::no_phrase_yet(&exact_scopes),
        },
        facts,
        grants: pending
            .choices
            .iter()
            .map(|&choice| {
                let offer = offers.iter().position(|(offered, _)| *offered == choice);
                let counts = offer.map_or(Counts::Unsaid, |at| offers.swap_remove(at).1);
                if choice.all_sites() {
                    website_option(
                        choice,
                        "",
                        Subdomains::None,
                        public.expect("public terms for an offered public choice"),
                        counts,
                    )
                } else {
                    let scopes = if choice == BrowserGrantChoice::SiteThirtyMinutes {
                        &exact_scopes
                    } else {
                        &domain_scopes
                    };
                    website_option(choice, scopes, subdomains, site, counts)
                }
            })
            .collect(),
        decline: ConsentOption::decline(super::BROWSER_GRANT_DECLINE, Phrase::DontAllow),
        expires_in: super::PHONE_CONSENT_DEADLINE,
        material_damage: true,
        late_execution: LateExecution::Execute,
        urgency,
        scope: super::browser_grant_scope(
            &pending.authorized_origins,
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
