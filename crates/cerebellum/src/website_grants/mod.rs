//! Website permission questions, their answers, and the grants in force.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex as SyncMutex};

use cerebellum_core::identity::AcceptedBindFacts;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::authorization::declined_sites::DeclinedSites;
use crate::authorization::{
    ActionGrant, GrantStore, HazardClass, Severity, COMPOSE, MUTATE_DURABLE, MUTATE_REVERSIBLE,
    OBSERVE,
};
use crate::browser_standing_grants::{
    origin_is_public, standing_browser_grant_covers, StandingBrowserGrants, StandingSubject,
    ALL_SITES_SHORT_GRANT_MS,
};
use crate::cingulate_client::desk::{ApplyFailed, Ending, NoCard};
use crate::classification::canonical_grant_origin;
use crate::consent_card::offer::{
    encode_grant, ending_from_answer, note_reachability, previous_request_not_put_to_anyone,
    PHONE_CONSENT_DEADLINE,
};
use crate::fleet_permissions::Enclosed;

pub struct Websites {
    unified_grants: Option<Arc<crate::agent_grants::AgentGrants>>,

    browser_grants: Arc<Mutex<GrantStore>>,
    /// Standing per-agent browser rows; the same store `browser_grants`
    /// consults.
    standing_browser_grants: Arc<StandingBrowserGrants>,
    /// What the person said no to on a site card, for the browser plane.
    declined_sites: Arc<DeclinedSites>,
    signed_in_domains: Arc<crate::browser_signed_in::SignedInDomains>,
    pending_browser_grants: SyncMutex<BTreeMap<String, PendingBrowserGrant>>,
    agent_website_order: SyncMutex<agent_enforcement::WebsiteOrder>,

    /// Browser grant questions that reached no person, by conversation and
    /// the sorted origins asked about, holding the ask id that was never put.
    ///
    /// Kept so the next request for the same grant can say what became of the
    /// previous one. Without it every attempt looks like the first, and the
    /// caller is told to wait for an answer nobody was offered the chance to
    /// give. Not a refusal: the question is still put each time, because a
    /// person who becomes reachable should simply be asked.
    unreached_browser_grants: SyncMutex<BTreeMap<(String, Vec<String>), String>>,
}

/// The key under which a browser grant question is remembered: the same
/// origins asked in another order are the same grant.
fn browser_grant_key(conversation_key: &str, origins: &[String]) -> (String, Vec<String>) {
    let mut origins = origins.to_vec();
    origins.sort();
    (conversation_key.to_string(), origins)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingBrowserGrant {
    can_record: bool,
    holder: Option<crate::agent_grants::GrantHolder>,
    conversation_key: String,
    authorized_origins: Vec<String>,
    disclosed_hazards: BTreeSet<HazardClass>,
    severity: Severity,
    /// The granting options the card offered, which are the only answers
    /// that grant anything.
    choices: Vec<BrowserGrantChoice>,
    frozen_subject: Option<String>,
    /// On which computers the card's lasting choices count, for its words.
    reach: website_offer::Reach,
    /// The attested agent standing rows are recorded for, present only when
    /// the card offered a standing option.
    standing_agent: Option<String>,
    /// The page shows one of the person's own network, and the card says so.
    embedded_local_page: bool,
}

/// A browser permission question before the consent service assigns its id.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserQuestion {
    pub(crate) pending: PendingBrowserGrant,
    pub ask_id: String,
    pub body: Value,
    pub deadline: std::time::Duration,
}

/// One granting option of the browser site-access card, and what answering
/// it grants. The card sends only the option's id, label and detail; the rest
/// of what it means is kept here against the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserGrantChoice {
    /// A site row that expires after thirty minutes.
    SiteThirtyMinutes,
    /// A standing row for each origin asked about.
    OriginAlways,
    /// An all-sites row that expires after thirty minutes.
    AllSitesThirtyMinutes,
    /// A standing all-sites row that lasts until revoked.
    AllSitesAlways,
}

impl BrowserGrantChoice {
    pub(crate) const fn all_sites(self) -> bool {
        matches!(self, Self::AllSitesThirtyMinutes | Self::AllSitesAlways)
    }

    pub(crate) const fn lasting(self) -> bool {
        matches!(self, Self::OriginAlways | Self::AllSitesAlways)
    }

    /// The choice for 30 minutes that stands beside this one on every card.
    pub(crate) const fn for_thirty_minutes(self) -> Self {
        if self.all_sites() {
            Self::AllSitesThirtyMinutes
        } else {
            Self::SiteThirtyMinutes
        }
    }

    /// The option id on the card. The phone app renders these ids and
    /// Cingulate returns these exact ids when the person answers.
    pub const fn option_id(self) -> &'static str {
        match self {
            Self::SiteThirtyMinutes => "allow_30m",
            Self::OriginAlways => "allow_origin_always",
            Self::AllSitesThirtyMinutes => "allow_all_sites_30m",
            Self::AllSitesAlways => "allow_all_sites_always",
        }
    }
}

/// The id of the browser site-access card's decline option, its default.
pub const BROWSER_GRANT_DECLINE: &str = "deny";

/// The granting options a browser site-access card offers, in card order.
///
/// The per-site options require a daemon-attested head or worker and a store
/// that can record its answer. Both
/// all-sites options are further withheld from a request that needs lasting
/// changes, that discloses any hazard, or that names an origin which is not a
/// public website.
pub(crate) fn offered_browser_grant_choices(
    origins: &[String],
    hazards: &BTreeSet<HazardClass>,
    severity: Severity,
    standing_offered: bool,
) -> Vec<BrowserGrantChoice> {
    if !standing_offered {
        return vec![];
    }
    let mut choices = vec![BrowserGrantChoice::SiteThirtyMinutes];
    choices.push(BrowserGrantChoice::OriginAlways);
    if severity.tier < MUTATE_DURABLE
        && !severity.credential
        && !severity.financial
        && hazards.is_empty()
        && origins.iter().all(|origin| origin_is_public(origin))
    {
        choices.extend([
            BrowserGrantChoice::AllSitesThirtyMinutes,
            BrowserGrantChoice::AllSitesAlways,
        ]);
    }
    choices
}

/// How one answer to a browser site-access card was applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserGrantSettlement {
    /// No question with this id was open.
    UnknownAsk,
    /// The answer chose this granting option and its grant is in force.
    Granted(BrowserGrantChoice),
    /// Declined, unanswered, shown to nobody, or withdrawn.
    NotGranted,
    /// An answer naming no option the card offered. It grants nothing.
    UnrecognizedAnswer,
    /// The person chose a granting option, and since the card was filed they removed a
    /// permission for one of its sites. The removal is the newer word, so it grants
    /// nothing.
    RemovedSince,
    /// A granting option was chosen and its grant could not be recorded;
    /// `reason` says why.
    NotRecorded { reason: &'static str },
}

pub(crate) fn ending_choice(ending: &Ending) -> Option<&str> {
    match ending {
        Ending::Granted { choice_id } | Ending::Declined { choice_id } => Some(choice_id),
        _ => None,
    }
}

/// Only an admitted primary head may be offered a permanent site grant.
/// Workers and flows must never borrow a head's minting authority.
pub(crate) fn standing_offer_agent(facts: &AcceptedBindFacts) -> Option<&str> {
    matches!(
        crate::permission_scope::minting_holder(facts),
        Some(crate::agent_grants::GrantHolder::Head { .. })
    )
    .then_some(facts.identity.agent_project_id.as_str())
}

impl Websites {
    pub(crate) fn isolated() -> Self {
        let standing_browser_grants = Arc::new(StandingBrowserGrants::in_memory());
        let signed_in_domains = Arc::new(crate::browser_signed_in::SignedInDomains::default());
        let declined_sites = Arc::<DeclinedSites>::default();
        Self {
            unified_grants: None,
            browser_grants: Arc::new(Mutex::new(
                GrantStore::default()
                    .with_declined_sites(Arc::clone(&declined_sites))
                    .with_standing_grants(Arc::clone(&standing_browser_grants))
                    .with_public_web_baseline(Arc::clone(&signed_in_domains)),
            )),
            standing_browser_grants,
            declined_sites,
            signed_in_domains,
            pending_browser_grants: SyncMutex::default(),
            agent_website_order: SyncMutex::default(),
            unreached_browser_grants: SyncMutex::default(),
        }
    }

    pub(crate) fn use_agent_grants(&mut self, grants: Arc<crate::agent_grants::AgentGrants>) {
        self.unified_grants = Some(Arc::clone(&grants));
        self.browser_grants = Arc::new(Mutex::new(
            GrantStore::default()
                .with_declined_sites(Arc::clone(&self.declined_sites))
                .with_standing_grants(Arc::clone(&self.standing_browser_grants))
                .with_public_web_baseline(Arc::clone(&self.signed_in_domains))
                .with_agent_grants(grants),
        ));
    }

    pub(crate) fn token_grant_answer(
        &self,
        agent: &str,
        grant: &Value,
        target: &str,
    ) -> (&'static str, &'static str) {
        browser_token_grant_answer(
            &self.standing_browser_grants,
            &self.signed_in_domains,
            agent,
            grant,
            target,
        )
    }

    pub(crate) fn standing_grant_answer(
        &self,
        agent: &str,
        target: &str,
        level: Option<u64>,
    ) -> (&'static str, &'static str) {
        browser_standing_grant_answer(
            &self.standing_browser_grants,
            &self.signed_in_domains,
            agent,
            target,
            level,
        )
    }

    pub(crate) fn unified_agent_grants(&self) -> Option<&Arc<crate::agent_grants::AgentGrants>> {
        self.unified_grants.as_ref()
    }

    /// Use `standing` for standing browser rows, which is how a running module
    /// attaches the operator's durable store. Replaces the browser grant store
    /// with an empty one consulting `standing`, so call it while building the
    /// plane, before the browser grants are shared.
    pub fn with_standing_browser_grants(mut self, standing: Arc<StandingBrowserGrants>) -> Self {
        self.browser_grants = Arc::new(Mutex::new(
            GrantStore::default()
                .with_declined_sites(Arc::clone(&self.declined_sites))
                .with_standing_grants(Arc::clone(&standing))
                .with_public_web_baseline(Arc::clone(&self.signed_in_domains)),
        ));
        self.standing_browser_grants = standing;
        self
    }

    /// The standing per-agent browser rows.
    pub fn standing_browser_grants(&self) -> &Arc<StandingBrowserGrants> {
        &self.standing_browser_grants
    }

    /// The browser and permission planes must consult the same login history.
    /// Attach this store before handing the shared grants to the browser plane.
    pub fn with_signed_in_domains(
        mut self,
        signed_in: Arc<crate::browser_signed_in::SignedInDomains>,
    ) -> Self {
        self.browser_grants = Arc::new(Mutex::new(
            GrantStore::default()
                .with_declined_sites(Arc::clone(&self.declined_sites))
                .with_standing_grants(Arc::clone(&self.standing_browser_grants))
                .with_public_web_baseline(Arc::clone(&signed_in)),
        ));
        self.signed_in_domains = signed_in;
        self
    }

    pub(crate) fn browser_grants(&self) -> Arc<Mutex<GrantStore>> {
        Arc::clone(&self.browser_grants)
    }

    /// Prepare an attributed browser grant question without waiting for a person.
    pub async fn open_browser_grant(
        &self,
        conversation_key: &str,
        origins: Vec<String>,
        hazards: Vec<HazardClass>,
        can_raise_card: bool,
    ) -> Result<(Value, Option<BrowserQuestion>), BrowserGrantRequestError> {
        self.open_browser_grant_at_tier(
            conversation_key,
            origins,
            hazards,
            None,
            can_raise_card,
            None,
        )
        .await
    }

    /// Prepare a browser grant question whose ceiling tier is at least
    /// `severity_tier`. The tier can only raise the ceiling the hazards already
    /// imply; the credential and financial flags still come only from disclosed
    /// hazards, so a number alone never lets the agent submit a sign-in or
    /// payment form.
    ///
    /// For a question asked ahead of the browser call that needs it: the call
    /// asking returns `consent_pending` at once, so the card is sent at normal
    /// urgency.
    ///
    /// `standing_agent` is the attested agent of a primary session, for which
    /// the card may also offer standing options; `None` offers only this
    /// conversation.
    async fn open_browser_grant_at_tier(
        &self,
        conversation_key: &str,
        origins: Vec<String>,
        hazards: Vec<HazardClass>,
        severity_tier: Option<u8>,
        can_raise_card: bool,
        standing_agent: Option<&str>,
    ) -> Result<(Value, Option<BrowserQuestion>), BrowserGrantRequestError> {
        let holder = standing_agent.map(|agent| crate::agent_grants::GrantHolder::Head {
            agent_id: agent.into(),
        });
        self.open_browser_grant_for_holder(
            conversation_key,
            origins,
            hazards,
            severity_tier,
            can_raise_card,
            standing_agent,
            holder.as_ref(),
        )
        .await
    }

    pub(crate) async fn open_browser_grant_on(
        &self,
        facts: &AcceptedBindFacts,
        origins: Vec<String>,
        hazards: Vec<HazardClass>,
        severity_tier: Option<u8>,
        can_raise_card: bool,
    ) -> Result<(Value, Option<BrowserQuestion>), BrowserGrantRequestError> {
        self.open_browser_grant_for_holder(
            &facts.identity.conversation_key,
            origins,
            hazards,
            severity_tier,
            can_raise_card,
            standing_offer_agent(facts),
            crate::permission_scope::authorizing_holder(facts).as_ref(),
        )
        .await
    }

    /// Check the call's resolved holder, which can be a scoped worker, rather
    /// than the agent eligible for permanent choices on a new consent card.
    #[allow(clippy::too_many_arguments)]
    async fn open_browser_grant_for_holder(
        &self,
        conversation_key: &str,
        origins: Vec<String>,
        hazards: Vec<HazardClass>,
        severity_tier: Option<u8>,
        can_raise_card: bool,
        standing_agent: Option<&str>,
        holder: Option<&crate::agent_grants::GrantHolder>,
    ) -> Result<(Value, Option<BrowserQuestion>), BrowserGrantRequestError> {
        let key = browser_grant_key(conversation_key, &origins);
        let (mut reply, question) = self
            .open_browser_grant_with_urgency(
                conversation_key,
                origins,
                hazards,
                severity_tier,
                can_raise_card,
                crate::consent_card::Urgency::Normal,
                standing_agent,
                holder,
            )
            .await?;
        // Only this reply carries the previous question's fate. A browser
        // action held open on its own question replies under the browser
        // action's closed result schema, and that question's ending is in its
        // own reply already.
        if question.is_some() {
            if let Some(ask_id) = self.unreached_browser_grants.lock().unwrap().get(&key) {
                reply["previous_request"] = previous_request_not_put_to_anyone(ask_id);
            }
        }
        Ok((reply, question))
    }

    /// [`Self::open_browser_grant_at_tier`] for a browser call that is held
    /// open while the person decides. The agent is blocked on the answer, so
    /// the card is sent at high urgency.
    pub(crate) async fn open_in_call_browser_grant(
        &self,
        facts: &AcceptedBindFacts,
        origins: Vec<String>,
        hazards: Vec<HazardClass>,
        severity_tier: Option<u8>,
    ) -> Result<(Value, Option<BrowserQuestion>), BrowserGrantRequestError> {
        self.open_browser_grant_with_urgency(
            &facts.identity.conversation_key,
            origins,
            hazards,
            severity_tier,
            true,
            crate::consent_card::Urgency::High,
            standing_offer_agent(facts),
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn open_browser_grant_with_urgency(
        &self,
        conversation_key: &str,
        origins: Vec<String>,
        hazards: Vec<HazardClass>,
        severity_tier: Option<u8>,
        can_raise_card: bool,
        urgency: crate::consent_card::Urgency,
        standing_agent: Option<&str>,
        holder: Option<&crate::agent_grants::GrantHolder>,
    ) -> Result<(Value, Option<BrowserQuestion>), BrowserGrantRequestError> {
        if severity_tier.is_some_and(|tier| {
            !(crate::authorization::OBSERVE..=crate::authorization::MAX_GRANTABLE_TIER)
                .contains(&tier)
        }) {
            return Err(BrowserGrantRequestError::InvalidSeverityTier);
        }
        if conversation_key.is_empty()
            || origins.is_empty()
            || origins.len() > crate::authorization::MAX_ORIGINS
        {
            return Err(BrowserGrantRequestError::InvalidOrigins);
        }
        let mut seen_origins = HashSet::new();
        let mut authorized_origins = Vec::with_capacity(origins.len());
        for origin in origins {
            // Only an http(s) origin already in canonical form can be granted,
            // so the person is shown exactly the site the grant will match.
            // The opaque origin `null` is refused here too: it names no site.
            if canonical_grant_origin(&origin).as_deref() != Some(origin.as_str()) {
                return Err(BrowserGrantRequestError::UngrantableOrigin { value: origin });
            }
            if !seen_origins.insert(origin.clone()) {
                return Err(BrowserGrantRequestError::InvalidOrigins);
            }
            authorized_origins.push(origin);
        }
        let mut disclosed_hazards = BTreeSet::new();
        let mut disclosed_hazards_wire = Vec::with_capacity(hazards.len());
        for hazard in hazards {
            if !disclosed_hazards.insert(hazard) {
                return Err(BrowserGrantRequestError::InvalidHazards);
            }
            disclosed_hazards_wire.push(hazard.as_str().to_string());
        }
        let severity = browser_grant_minted_severity(&disclosed_hazards, severity_tier);
        let severity_value = browser_grant_severity_value(severity);

        // A retry must read the authority dispatch would use, including grants
        // recorded by a late answer. Reusing the dispatch check keeps domain,
        // public-site, hazard and expiry rules identical without renewing rows.
        let mut already_covered_origins = Vec::new();
        let mut common_terms: Option<(Severity, BTreeSet<HazardClass>)> = None;
        if let (Some(store), Some(holder)) = (&self.unified_grants, holder) {
            let demand = |origin: &String| crate::agent_grants::GrantDemand::Browser {
                target: crate::agent_grants::BrowserTarget::AgentProfile,
                origin: origin.clone(),
                severity,
                hazards: disclosed_hazards.clone(),
            };
            if authorized_origins
                .iter()
                .any(|origin| store.covered_while_draining(holder, &demand(origin)))
            {
                store.revoke_drain.wait().await;
            }
            authorized_origins.retain(|origin| {
                // The last refusal can have been about the address of the site. A
                // row that needs a public one would be refused again.
                let refused = store
                    .address_refusals
                    .get((holder, conversation_key), origin)
                    .is_some();
                let selected = store.authorize_filtered(holder, demand(origin), |row| {
                    !(refused && row.needs_public_address())
                });
                if let Some(selected) = selected {
                    // Report only what every selected row allows on its site.
                    let row = selected.row();
                    let severity = row.browser_severity();
                    if let Some((common_severity, common_hazards)) = &mut common_terms {
                        common_severity.tier = common_severity.tier.min(severity.tier);
                        common_severity.credential &= severity.credential;
                        common_severity.financial &= severity.financial;
                        common_hazards.retain(|hazard| row.hazards.contains(hazard));
                    } else {
                        common_terms = Some((severity, row.hazards.iter().copied().collect()));
                    }
                    already_covered_origins.push(origin.clone());
                    false
                } else {
                    true
                }
            });
        }
        if authorized_origins.is_empty() {
            let (severity, hazards) = common_terms.expect("at least one covered origin");
            return Ok((
                json!({
                      "outcome": "granted",
                      "origins": already_covered_origins,
                      "hazards": hazards.into_iter().map(HazardClass::as_str).collect::<Vec<_>>(),
                      "severity_ceiling": browser_grant_severity_value(severity),
                }),
                None,
            ));
        }

        if !can_raise_card {
            return Ok((
                json!({
                    "outcome": "consent_unavailable",
                    "origins": authorized_origins,
                    "hazards": disclosed_hazards_wire,
                    "severity_ceiling": severity_value,
                    "detail": {"reason": NoCard::NoAgentSession.reason()},
                    "remedy": NoCard::NoAgentSession.remedy(),
                }),
                None,
            ));
        }

        let standing_agent = standing_agent.filter(|agent| {
            !agent.is_empty()
                && self.unified_grants.as_ref().map_or_else(
                    || self.standing_browser_grants.can_record(),
                    |store| store.can_record(),
                )
        });
        let choices = offered_browser_grant_choices(
            &authorized_origins,
            &disclosed_hazards,
            severity,
            standing_agent.is_some(),
        );
        let ask_id = new_browser_grant_ask_id();
        let pending = PendingBrowserGrant {
            can_record: self.unified_grants.as_ref().map_or_else(
                || self.standing_browser_grants.can_record(),
                |store| store.can_record(),
            ),
            holder: standing_agent.map(|agent| crate::agent_grants::GrantHolder::Head {
                agent_id: agent.into(),
            }),
            conversation_key: conversation_key.to_string(),
            authorized_origins: authorized_origins.clone(),
            disclosed_hazards,
            severity,
            choices: choices.clone(),
            frozen_subject: None,
            reach: website_offer::Reach::Unsaid,
            standing_agent: standing_agent.map(str::to_string),
            // Looked up when the card is filed, once its holder is settled.
            embedded_local_page: false,
        };
        let body = website_offer::requested_question(
            &authorized_origins,
            &pending.disclosed_hazards,
            severity,
            urgency,
            &choices,
        );
        let question = BrowserQuestion {
            pending,
            ask_id: ask_id.clone(),
            body,
            deadline: PHONE_CONSENT_DEADLINE,
        };
        let mut reply = json!({
            "outcome": "consent_pending",
            "ask_id": ask_id,
            "origins": authorized_origins,
            "hazards": disclosed_hazards_wire,
            "severity_ceiling": severity_value,
            "remedy": "retry the browser action after the request has been answered",
        });
        if !already_covered_origins.is_empty() {
            reply["already_covered_origins"] = json!(already_covered_origins);
        }
        Ok((reply, Some(question)))
    }

    /// Apply exactly one human answer to the browser scope recorded at ask time.
    ///
    /// `None` is a question withdrawn without an ending. For a question that
    /// ended, use [`Self::settle_browser_grant_ending`], which also records
    /// whether anyone was asked.
    pub async fn settle_browser_grant(&self, ask_id: &str, answer: Option<&Value>) -> bool {
        let answer = answer.map(ending_from_answer);
        self.settle_browser_grant_ending(ask_id, answer.as_ref())
            .await
    }

    /// Settle a browser grant question by how it ended; `None` means it was
    /// withdrawn (cancelled, route closed, draining) before it ended.
    ///
    /// Returns false when no such question was open or the chosen grant could
    /// not be recorded; see [`Self::settle_browser_grant_outcome`] for which.
    pub async fn settle_browser_grant_ending(&self, ask_id: &str, ending: Option<&Ending>) -> bool {
        !matches!(
            self.settle_browser_grant_outcome(ask_id, ending).await,
            BrowserGrantSettlement::UnknownAsk | BrowserGrantSettlement::NotRecorded { .. }
        )
    }

    /// Settle a browser grant question by how it ended, and say what that did.
    ///
    /// Only an answer naming a granting option the card offered grants
    /// anything, and it grants exactly what was recorded for that option when
    /// the card was filed: a conversation grant, a standing row per origin, or
    /// one all-sites row. The ending is also noted so that the next request
    /// for the same grant can say the previous question was shown to nobody.
    pub async fn settle_browser_grant_outcome(
        &self,
        ask_id: &str,
        ending: Option<&Ending>,
    ) -> BrowserGrantSettlement {
        self.settle_browser_grant_sync(ask_id, ending, None)
            .unwrap_or(BrowserGrantSettlement::NotRecorded {
                reason: "grant_store_busy",
            })
    }

    pub(crate) fn settle_browser_grant_sync(
        &self,
        ask_id: &str,
        ending: Option<&Ending>,
        answer: Option<agent_enforcement::WebsiteAnswer<'_>>,
    ) -> Result<BrowserGrantSettlement, ApplyFailed> {
        let asked = self
            .pending_browser_grants
            .lock()
            .unwrap()
            .get(ask_id)
            .map(|asked| {
                (
                    asked.conversation_key.clone(),
                    asked.authorized_origins.clone(),
                )
            });
        let settled = self.settle_browser_grant_answer(ask_id, ending, answer)?;
        if let Some((conversation, origins)) = asked {
            if matches!(settled, BrowserGrantSettlement::Granted(_)) {
                self.declined_sites.allowed(&conversation, &origins);
            } else if ending.and_then(ending_choice) == Some(BROWSER_GRANT_DECLINE) {
                self.declined_sites.note(&conversation, &origins);
            }
        }
        Ok(settled)
    }

    fn settle_browser_grant_answer(
        &self,
        ask_id: &str,
        ending: Option<&Ending>,
        answer: Option<agent_enforcement::WebsiteAnswer<'_>>,
    ) -> Result<BrowserGrantSettlement, ApplyFailed> {
        let mut grants = if self.unified_grants.is_none()
            && ending.and_then(ending_choice)
                == Some(BrowserGrantChoice::SiteThirtyMinutes.option_id())
        {
            Some(
                self.browser_grants
                    .try_lock()
                    .map_err(|_| ApplyFailed("the browser grant store is busy".into()))?,
            )
        } else {
            None
        };
        let Some(pending) = self.pending_browser_grants.lock().unwrap().remove(ask_id) else {
            return Ok(BrowserGrantSettlement::UnknownAsk);
        };
        note_reachability(
            &self.unreached_browser_grants,
            browser_grant_key(&pending.conversation_key, &pending.authorized_origins),
            ask_id,
            ending,
        );
        let decision = ending.and_then(ending_choice);
        if decision.is_none() {
            return Ok(BrowserGrantSettlement::NotGranted);
        }
        if decision == Some(BROWSER_GRANT_DECLINE) {
            return Ok(BrowserGrantSettlement::NotGranted);
        }
        if !matches!(ending, Some(Ending::Granted { .. })) {
            let enclosed = answer
                .as_ref()
                .and_then(|answer| answer.record.enclosed.as_ref());
            return Ok(match enclosed {
                Some(Enclosed::RemovedSince) => BrowserGrantSettlement::RemovedSince,
                _ => BrowserGrantSettlement::UnrecognizedAnswer,
            });
        }
        let Some(choice) = pending
            .choices
            .iter()
            .copied()
            .find(|choice| Some(choice.option_id()) == decision)
        else {
            return Ok(BrowserGrantSettlement::UnrecognizedAnswer);
        };

        if self.unified_grants.is_some() {
            let Some(answer) = answer else {
                return Ok(BrowserGrantSettlement::NotGranted);
            };
            let settled = self.record_agent_browser_answer(&pending, ask_id, choice, answer);
            if settled.is_err() {
                // The answer is applied again later and needs the question then.
                self.pending_browser_grants
                    .lock()
                    .unwrap()
                    .insert(ask_id.to_owned(), pending);
            }
            return settled;
        }

        if choice == BrowserGrantChoice::SiteThirtyMinutes {
            let grant = ActionGrant::new(
                format!("grant-{ask_id}"),
                1,
                pending.conversation_key,
                pending.severity,
                pending.authorized_origins,
            )
            .with_disclosed_hazards(pending.disclosed_hazards);
            return Ok(
                match grants
                    .as_mut()
                    .expect("conversation grant lock")
                    .replace(grant)
                {
                    Ok(()) => BrowserGrantSettlement::Granted(choice),
                    Err(_) => BrowserGrantSettlement::NotRecorded {
                        reason: "grant_store_invalid",
                    },
                },
            );
        }

        let Some(agent) = pending.standing_agent.as_deref() else {
            return Ok(BrowserGrantSettlement::NotRecorded {
                reason: "agent_not_attested",
            });
        };
        let consent_ref = ask_id;
        let (subjects, hazards, lifetime_ms) = match choice {
            BrowserGrantChoice::OriginAlways => (
                pending
                    .authorized_origins
                    .iter()
                    .cloned()
                    .map(crate::browser_standing_grants::always_subject)
                    .collect::<Vec<_>>(),
                pending.disclosed_hazards.iter().copied().collect(),
                None,
            ),
            BrowserGrantChoice::AllSitesThirtyMinutes => (
                vec![StandingSubject::AllSites],
                Vec::new(),
                Some(ALL_SITES_SHORT_GRANT_MS),
            ),
            BrowserGrantChoice::AllSitesAlways => {
                (vec![StandingSubject::AllSites], Vec::new(), None)
            }
            BrowserGrantChoice::SiteThirtyMinutes => unreachable!("settled above"),
        };
        for subject in subjects {
            if let Err(error) = self.standing_browser_grants.record(
                agent,
                subject,
                pending.severity.tier,
                hazards.clone(),
                lifetime_ms,
                consent_ref,
            ) {
                return Ok(BrowserGrantSettlement::NotRecorded {
                    reason: error.reason_code(),
                });
            }
        }
        Ok(BrowserGrantSettlement::Granted(choice))
    }

    pub async fn browser_grant_question_for_test(
        &self,
        conversation_key: &str,
        origins: Vec<String>,
        hazards: Vec<HazardClass>,
    ) -> BrowserQuestion {
        let (_, question) = self
            .open_browser_grant(conversation_key, origins, hazards, true)
            .await
            .expect("test browser grant scope is valid");
        let question = question.expect("an elicitable browser grant produces a question");
        self.record_prepared(&question.ask_id, &question.pending);
        question
    }

    /// How many browser grant questions are still waiting to be settled.
    pub async fn browser_grant_pending_count(&self) -> usize {
        self.pending_browser_grants.lock().unwrap().len()
    }

    pub(crate) fn record_prepared(&self, id: &str, pending: &PendingBrowserGrant) {
        self.pending_browser_grants
            .lock()
            .unwrap()
            .entry(id.into())
            .or_insert_with(|| pending.clone());
    }

    pub(crate) fn withdraw_pending(&self, id: &str) -> bool {
        let removed = self
            .pending_browser_grants
            .lock()
            .unwrap()
            .remove(id)
            .is_some();
        if removed {
            self.forget_agent_website(id);
        }
        removed
    }

    pub(crate) fn rekey_pending(&self, old: &str, new: Option<&str>) {
        let mut pending = self.pending_browser_grants.lock().unwrap();
        if let Some(record) = pending.remove(old) {
            if let Some(new) = new {
                pending.insert(new.into(), record);
            }
        }
        drop(pending);
        self.forget_agent_website(old);
    }

    #[cfg(test)]
    pub(crate) fn pending_subject(&self, id: &str) -> Option<String> {
        self.pending_browser_grants
            .lock()
            .unwrap()
            .get(id)
            .map(PendingBrowserGrant::subject)
    }

    pub async fn browser_grant_count(&self) -> usize {
        self.browser_grants.lock().await.current_grants().count()
    }

    /// Install a conversation's browser grant directly, as a person's earlier
    /// "this site for 30 minutes" answer would have. For test fixtures.
    #[doc(hidden)]
    pub async fn install_conversation_browser_grant_for_test(&self, grant: ActionGrant) {
        assert!(
            self.browser_grants.lock().await.replace(grant).is_ok(),
            "the fixture grant installs"
        );
    }

    /// Whether `conversation_key` holds a current browser grant. For tests.
    #[doc(hidden)]
    pub async fn holds_conversation_browser_grant_for_test(&self, conversation_key: &str) -> bool {
        self.browser_grants
            .lock()
            .await
            .current_grants()
            .any(|grant| grant.conversation_key == conversation_key)
    }

    /// Whether the browser grant question `ask_id` is still open, so that an
    /// answer arriving now would still be applied.
    pub async fn browser_grant_question_open(&self, ask_id: &str) -> bool {
        self.pending_browser_grants
            .lock()
            .unwrap()
            .contains_key(ask_id)
    }

    /// Forget the browser origin grants a conversation holds and close every
    /// browser grant question it has open, so an answer that arrives
    /// afterwards grants nothing.
    ///
    /// For a conversation whose session scope ended. An ordinary route close
    /// does not come here: browser grants outlive a route, and a session that
    /// reconnects keeps them.
    pub async fn end_browser_conversation(
        &self,
        conversation_key: &str,
        forget: &(dyn Fn(&[String]) + Sync),
    ) {
        let mut over = Vec::new();
        self.pending_browser_grants
            .lock()
            .unwrap()
            .retain(|id, pending| {
                let ends = pending.conversation_key == conversation_key;
                if ends {
                    over.push(id.clone());
                }
                !ends
            });
        // Forgetting may inspect pending questions. Release their lock first,
        // but keep the ordering records until the caller has forgotten the cards.
        forget(&over);
        self.agent_website_order
            .lock()
            .unwrap()
            .forget_conversation(conversation_key);
        self.unreached_browser_grants
            .lock()
            .unwrap()
            .retain(|(conversation, _), _| conversation != conversation_key);
        let mut grants = self.browser_grants.lock().await;
        let held: Vec<String> = grants
            .current_grants()
            .filter(|grant| grant.conversation_key == conversation_key)
            .map(|grant| grant.grant_id().to_string())
            .collect();
        for grant_id in held {
            // A store that refuses a revocation is one that no longer
            // validates, and such a store authorizes nothing anyway.
            let _ = grants.revoke(&grant_id);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserGrantRequestError {
    /// The origin list is empty, too long, or names an origin twice.
    InvalidOrigins,
    /// One origin is not a canonical http(s) origin a grant can name. Carries
    /// the value as sent so the refusal can show the caller which one.
    UngrantableOrigin {
        value: String,
    },
    InvalidHazards,
    /// A `severity_tier` outside the tiers a browser grant may carry.
    InvalidSeverityTier,
}

/// The ceiling tier of a browser grant that discloses no hazard and names no
/// tier: ordinary browsing, reading pages and clicking plain links and buttons.
/// A caller asking for a lower tier still gets this one, so anything that
/// predicts the tier a grant will be minted at must start from here.
pub(crate) const NO_HAZARD_GRANT_TIER: u8 = COMPOSE;

/// The demand implied by `browser.open_grant` arguments. The requested tier
/// can only raise the floor the hazards imply; flags here come from hazards.
/// Legacy offers retained these terms. New cards check whether an existing
/// grant meets the demand and whether an all-sites choice could meet it.
pub(crate) fn browser_grant_minted_severity(
    hazards: &BTreeSet<HazardClass>,
    severity_tier: Option<u8>,
) -> Severity {
    let hazard_severity = browser_grant_severity(hazards);
    Severity {
        tier: hazard_severity
            .tier
            .max(severity_tier.unwrap_or(hazard_severity.tier)),
        ..hazard_severity
    }
}

fn browser_grant_severity(hazards: &BTreeSet<HazardClass>) -> Severity {
    if hazards.is_empty() {
        Severity::new(NO_HAZARD_GRANT_TIER, false, false)
    } else {
        Severity::new(
            MUTATE_DURABLE,
            hazards.contains(&HazardClass::CredentialFormSubmit)
                || hazards.contains(&HazardClass::UnverifiedFormContents),
            hazards.contains(&HazardClass::FinancialFormSubmit)
                || hazards.contains(&HazardClass::UnverifiedFormContents),
        )
    }
}

fn browser_grant_severity_value(severity: Severity) -> Value {
    json!({
        "tier": severity.tier,
        "name": match severity.tier {
            OBSERVE => "observe",
            COMPOSE => "compose",
            MUTATE_REVERSIBLE => "mutate_reversible",
            MUTATE_DURABLE => "mutate_durable",
            _ => "actuate",
        },
        "credential": severity.credential,
        "financial": severity.financial,
    })
}

/// What a grant at this ceiling lets the agent do.
fn browser_grant_level_words(tier: u8) -> &'static str {
    match tier {
        OBSERVE => "Up to reading pages.",
        COMPOSE => "Up to clicking ordinary links and buttons.",
        MUTATE_REVERSIBLE => "Up to filling in forms and other changes that can be undone.",
        _ => "Up to making lasting changes.",
    }
}

/// The values `settle_browser_grant` mints the grant from: its authorized
/// origins, its ceiling tier, and the hazards it discloses. The credential and
/// financial flags of the ceiling are not repeated because only those hazards
/// set them.
fn browser_grant_scope(
    origins: &[String],
    hazards: &[String],
    severity: Severity,
) -> crate::consent_card::Scope {
    let scope = crate::consent_card::Scope::new()
        .with("origins", origins)
        .with("tier", severity.tier);
    if hazards.is_empty() {
        scope
    } else {
        scope.with("hazards", hazards)
    }
}

/// A fresh identity for a question, unique across this module's lifetime.
fn new_browser_grant_ask_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "browser-grant-consent-{}",
        NEXT.fetch_add(1, Ordering::Relaxed) + 1
    )
}

/// Answer one browser item of an install-time check from `standing`, the
/// agent's durable site grants. A conversation grant never counts, because a
/// flow outlives the conversation that granted it.
///
/// The needed level defaults to the lowest, reading a page. A row that covers
/// the origin at a lower level than asked answers `level_above_grant`, so the
/// install card can say which grant to raise. An unreadable store answers
/// `browser_standing_grants_unavailable` rather than reading as no grant.
pub(crate) fn browser_standing_grant_answer(
    standing: &StandingBrowserGrants,
    signed_in: &crate::browser_signed_in::SignedInDomains,
    agent: &str,
    origin: &str,
    level: Option<u64>,
) -> (&'static str, &'static str) {
    let level = level
        .and_then(|level| u8::try_from(level).ok())
        .unwrap_or(crate::authorization::OBSERVE);
    // Install checks name a tier, not an action. At the typing tier, conservatively
    // require consent on signed-in domains; read-only flows remain unattended.
    if crate::authorization::public_web_baseline_covers(
        origin,
        crate::authorization::Severity::new(level, false, false),
        &BTreeSet::new(),
    ) && (level == crate::authorization::OBSERVE
        || !signed_in.is_signed_in(agent, "default", origin))
    {
        return ("yes", crate::authorization::PUBLIC_WEB_BASELINE);
    }
    if standing.store_error().is_some() {
        return ("would_ask", "browser_standing_grants_unavailable");
    }
    let now = standing.now_ms();
    let none = BTreeSet::new();
    if standing_browser_grant_covers(standing, agent, origin, level, &none, now) {
        ("yes", "standing_grant")
    } else if standing_browser_grant_covers(
        standing,
        agent,
        origin,
        crate::authorization::OBSERVE,
        &none,
        now,
    ) {
        ("would_ask", "level_above_grant")
    } else {
        ("would_ask", "no_standing_grant")
    }
}

pub(crate) fn browser_token_grant_answer(
    standing: &StandingBrowserGrants,
    signed_in: &crate::browser_signed_in::SignedInDomains,
    agent: &str,
    grant: &Value,
    origin: &str,
) -> (&'static str, &'static str) {
    if grant["subject"].get("domain").is_none() {
        return browser_standing_grant_answer(
            standing,
            signed_in,
            agent,
            origin,
            grant["level"].as_u64(),
        );
    }
    let baseline =
        browser_standing_grant_answer(standing, signed_in, agent, origin, grant["level"].as_u64());
    if baseline.1 == crate::authorization::PUBLIC_WEB_BASELINE {
        return baseline;
    }
    if standing.store_error().is_some() {
        return ("would_ask", "browser_standing_grants_unavailable");
    }
    // An origin row at the domain's apex does not cover its subdomains.
    let rows = standing.live_rows(agent);
    let ceilings: Vec<_> = rows
        .iter()
        .filter(|row| {
            row.subject.to_value() == grant["subject"]
                || matches!(
                    row.subject,
                    crate::browser_standing_grants::StandingSubject::AllSites
                )
        })
        .map(|row| u64::from(row.severity().tier))
        .collect();
    if ceilings
        .iter()
        .any(|ceiling| *ceiling >= grant["level"].as_u64().unwrap())
    {
        ("yes", "standing_grant")
    } else if !ceilings.is_empty() {
        ("would_ask", "level_above_grant")
    } else {
        ("would_ask", "no_standing_grant")
    }
}

pub(crate) fn browser_missing_grant(origin: &str, level: u64) -> Value {
    let subject = crate::browser_standing_grants::always_subject(origin.to_owned());
    let label = match &subject {
        crate::browser_standing_grants::StandingSubject::Domain(domain) => domain.as_str(),
        _ => origin,
    };
    json!({"reason":"unattended_flow", "grant":encode_grant(json!({"tool":"browser_use", "subject":subject.to_value(), "level":level})), "grant_label":format!("browser access to {label} {}", browser_grant_level_words(level as u8).trim_end_matches('.').to_lowercase())})
}

pub(crate) mod agent_enforcement;
pub(crate) use agent_enforcement::{lasting_choice_on, website_writes, WebsiteAnswer};
pub(crate) mod website_offer;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_grants::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
    use crate::computer_capability::apps::TargetResolver;
    use crate::management::ManagementPlane;
    use cerebellum_computer::platform::TargetResolution;
    use std::time::Duration;

    fn browser_report_holder() -> GrantHolder {
        GrantHolder::Head {
            agent_id: "head".into(),
        }
    }

    fn browser_report_plane() -> ManagementPlane {
        plane(TargetResolution::NotRunning).with_agent_grants(Arc::new(AgentGrants::in_memory(
            Some("machine-test".into()),
        )))
    }

    fn seed_browser_report_row(
        plane: &ManagementPlane,
        subject: GrantSubject,
        tier: u8,
        hazards: &[HazardClass],
    ) {
        let store = plane.agent_grants();
        let now = store.now_ms();
        store
            .seed_grant(
                AgentGrant {
                    id: String::new(),
                    holder: browser_report_holder(),
                    subject,
                    browser_target: Some(BrowserTarget::AgentProfile),
                    machine_uuid: "machine-test".into(),
                    granted_at_ms: now,
                    expires_at_ms: None,
                    card_ref: Some("fixture-card".into()),
                    max_level: tier,
                    hazards: hazards.to_vec(),
                    team_id: None,
                    designated_requirement: None,
                },
                now,
            )
            .unwrap();
    }

    async fn open_browser_report(
        plane: &ManagementPlane,
        origins: &[&str],
        can_raise_card: bool,
    ) -> (Value, Option<BrowserQuestion>) {
        plane
            .websites
            .open_browser_grant_for_holder(
                "conversation",
                origins.iter().map(|origin| (*origin).into()).collect(),
                vec![],
                Some(COMPOSE),
                can_raise_card,
                Some("head"),
                Some(&browser_report_holder()),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn browser_grant_report_uses_the_minimum_of_the_selected_scopes() {
        let plane = browser_report_plane();
        let exact = "https://app.example.org";
        seed_browser_report_row(&plane, GrantSubject::AllSites, MUTATE_REVERSIBLE, &[]);
        seed_browser_report_row(
            &plane,
            GrantSubject::Domain("example.org".into()),
            MUTATE_DURABLE,
            &HazardClass::ALL,
        );
        seed_browser_report_row(&plane, GrantSubject::Origin(exact.into()), COMPOSE, &[]);

        // The common ceiling is MUTATE_REVERSIBLE in either order. Echoing
        // the requested COMPOSE level would understate the permission.
        let domain = "https://docs.example.org";
        let public = "https://example.net";
        for pair in [[domain, public], [public, domain]] {
            let (reply, question) = open_browser_report(&plane, &pair, true).await;
            assert!(question.is_none());
            assert_eq!(
                reply,
                json!({
                    "outcome":"granted", "origins":pair, "hazards":[],
                    "severity_ceiling":{"tier":3,"name":"mutate_reversible","credential":false,"financial":false}
                })
            );
        }

        let origins = [domain, exact, public];
        let (reply, question) = open_browser_report(&plane, &origins, true).await;
        assert!(question.is_none());
        // The exact row wins even though both the domain and public rows have higher tiers.
        assert_eq!(
            reply,
            json!({
                "outcome":"granted", "origins":origins, "hazards":[],
                "severity_ceiling":{"tier":2,"name":"compose","credential":false,"financial":false}
            })
        );
    }

    #[tokio::test]
    async fn browser_grant_report_preserves_legacy_hazards_without_pooling_flags() {
        use HazardClass::{CredentialFormSubmit, FinancialFormSubmit, UnverifiedFormContents};

        let plane = browser_report_plane();
        let credential = "https://example.org";
        let financial = "https://example.net";
        let unverified = "https://example.com";
        let rows: [(_, &[HazardClass]); 3] = [
            (credential, &[CredentialFormSubmit, UnverifiedFormContents]),
            (financial, &[FinancialFormSubmit, UnverifiedFormContents]),
            (unverified, &[UnverifiedFormContents]),
        ];
        for (origin, hazards) in rows {
            seed_browser_report_row(
                &plane,
                GrantSubject::Origin(origin.into()),
                MUTATE_DURABLE,
                hazards,
            );
        }

        for (origins, hazards, credential, financial) in [
            (
                vec![credential],
                vec!["credential_form_submit", "unverified_form_contents"],
                true,
                false,
            ),
            (
                vec![financial],
                vec!["financial_form_submit", "unverified_form_contents"],
                false,
                true,
            ),
            (
                vec![unverified],
                vec!["unverified_form_contents"],
                false,
                false,
            ),
            (
                vec![credential, financial],
                vec!["unverified_form_contents"],
                false,
                false,
            ),
        ] {
            let (reply, question) = open_browser_report(&plane, &origins, false).await;
            assert!(question.is_none());
            assert_eq!(
                reply,
                json!({
                    "outcome":"granted", "origins":origins, "hazards":hazards,
                    "severity_ceiling":{
                        "tier":4,"name":"mutate_durable","credential":credential,"financial":financial
                    }
                })
            );
        }
    }

    #[tokio::test]
    async fn browser_grant_report_keeps_request_terms_for_partial_coverage() {
        let plane = browser_report_plane();
        let covered = "https://example.org";
        let missing = "https://example.net";
        seed_browser_report_row(
            &plane,
            GrantSubject::Origin(covered.into()),
            MUTATE_DURABLE,
            &HazardClass::ALL,
        );

        for can_raise_card in [true, false] {
            let (reply, question) =
                open_browser_report(&plane, &[covered, missing], can_raise_card).await;
            assert_eq!(reply["origins"], json!([missing]));
            assert_eq!(reply["hazards"], json!([]));
            assert_eq!(
                reply["severity_ceiling"],
                json!({"tier":2,"name":"compose","credential":false,"financial":false})
            );
            if can_raise_card {
                assert_eq!(reply["outcome"], "consent_pending");
                assert_eq!(reply["already_covered_origins"], json!([covered]));
                assert_eq!(reply["ask_id"], question.unwrap().ask_id);
            } else {
                assert_eq!(reply["outcome"], "consent_unavailable");
                assert!(reply.get("already_covered_origins").is_none());
                assert!(question.is_none());
            }
        }
    }

    struct Fixed(TargetResolution);

    impl TargetResolver for Fixed {
        fn resolve(&self, _bundle_identity: &str) -> TargetResolution {
            self.0.clone()
        }
    }

    fn plane(resolution: TargetResolution) -> ManagementPlane {
        ManagementPlane::new(Arc::new(Fixed(resolution)))
    }

    async fn answer_browser_grant(
        plane: &ManagementPlane,
        question: &BrowserQuestion,
        choice: BrowserGrantChoice,
    ) -> u64 {
        use crate::cingulate_client::card::GrantCardRequest;
        use crate::cingulate_client::desk::ConsentDesk;
        use crate::cingulate_client::double::{Reply, ScriptedCingulate};
        use crate::cingulate_client::live_call::{CallHold, LiveCall};
        use crate::cingulate_client::wire;

        struct Held;
        impl CallHold for Held {
            fn held(&self) -> bool {
                true
            }
        }

        let peer = ScriptedCingulate::new().advertise_answer_uptime();
        peer.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": question.ask_id})),
        );
        let desk = ConsentDesk::new(Arc::new(peer.clone()))
            .with_receipt_clock(plane.agent_grants().website_clock());
        let live = LiveCall::with_hold_for_test(
            Some(&crate::computer_grants::tests::stamp("head")),
            Arc::new(Held),
        )
        .unwrap();
        let subject = question.pending.subject();
        let card = GrantCardRequest::website_access_in_advance(
            &question.body,
            question.deadline,
            None,
            None,
        )
        .unwrap();
        let mut session = desk.session(&live).await.unwrap();
        let observed = plane
            .websites
            .begin_agent_website(
                &desk,
                live.session(),
                &question.pending,
                &subject,
                &session.delivered_grant_ids(&card),
            )
            .unwrap()
            .unwrap();
        let id = session
            .raise_grant(card, &subject, plane.agent_grants(), false)
            .await
            .unwrap();
        plane
            .websites
            .register_agent_website(&question.pending, desk.raised(&id).unwrap(), observed)
            .unwrap();
        let choice_id = choice.option_id();
        let answered_at_ms = plane.agent_grants().now_ms();
        // Accepted on this computer now, by the clock the grant store reads.
        let answered_uptime_ms = plane.agent_grants().accepted_uptime_ms();
        peer.then(
            wire::CONSENT_GET,
            Reply::Result(json!({
                "elicitation_id": id,
                "state": "answered",
                "answered_choice_id": choice_id,
                "answered_at_ms": answered_at_ms,
                "answered_uptime_ms": answered_uptime_ms,
            })),
        );
        let record = session.get(&id).await.unwrap();
        assert_eq!(
            plane
                .websites
                .settle_browser_grant_sync(
                    &id,
                    Some(&Ending::Granted {
                        choice_id: choice_id.into(),
                    }),
                    Some(WebsiteAnswer {
                        desk: &desk,
                        record: &record,
                        store: plane.agent_grants(),
                    }),
                )
                .unwrap(),
            BrowserGrantSettlement::Granted(choice)
        );
        answered_at_ms
    }

    #[tokio::test]
    async fn closing_the_conversation_forgets_pending_cards_before_clearing_order() {
        use crate::cingulate_client::{
            card::GrantCardRequest,
            desk::ConsentDesk,
            double::{Reply, ScriptedCingulate},
            live_call::LiveCall,
            wire,
        };
        use crate::computer_grants::AlwaysOpenRoute;

        let plane = browser_report_plane();
        let websites = &plane.websites;
        let facts = crate::test_support::head_website_facts("conversation", "head")
            .with_scope(Some(crate::computer_grants::tests::stamp("head")));
        let (_, question) = websites
            .open_browser_grant_on(
                &facts,
                vec!["https://example.com".into()],
                vec![],
                None,
                true,
            )
            .await
            .unwrap();
        let question = question.unwrap();
        let peer = ScriptedCingulate::new();
        peer.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"open"})),
        );
        let desk = ConsentDesk::new(Arc::new(peer));
        let clock = cerebellum_core::clock::FakeClock::new();
        let timing = Arc::new(cerebellum_core::dispatch::DispatchTimingState::new(&clock));
        let guard = Arc::new(timing.enter(&clock));
        let live = LiveCall::from_accepted(&facts, &guard, Arc::new(AlwaysOpenRoute)).unwrap();
        let mut session = desk.session(&live).await.unwrap();
        let subject = question.pending.subject();
        let card = GrantCardRequest::website_access_in_advance(
            &question.body,
            question.deadline,
            None,
            None,
        )
        .unwrap();
        let observed = websites
            .begin_agent_website(
                &desk,
                live.session(),
                &question.pending,
                &subject,
                &session.delivered_grant_ids(&card),
            )
            .unwrap()
            .unwrap();
        let id = session
            .raise_grant(card, &subject, plane.agent_grants(), false)
            .await
            .unwrap();
        websites
            .register_agent_website(&question.pending, desk.raised(&id).unwrap(), observed)
            .unwrap();
        assert!(websites.browser_grant_question_open(&id).await);

        let forgot = std::sync::atomic::AtomicBool::new(false);
        websites
            .end_browser_conversation("conversation", &|ids| {
                assert_eq!(ids, std::slice::from_ref(&id));
                assert!(!websites
                    .pending_browser_grants
                    .try_lock()
                    .unwrap()
                    .contains_key(&id));
                assert!(websites.agent_website_order.lock().unwrap().has_card(&id));
                forgot.store(true, std::sync::atomic::Ordering::Relaxed);
            })
            .await;
        assert!(forgot.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!websites.agent_website_order.lock().unwrap().has_card(&id));
    }

    #[tokio::test]
    async fn browser_grant_question_renders_and_mints_the_exact_disclosed_scope() {
        const SETTLED_AT_MS: u64 = 100;
        let plane = plane(TargetResolution::NotRunning).with_agent_grants(Arc::new(
            crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into()))
                .with_clock(Arc::new(
                    crate::browser_standing_grants::ManualWallClock::at(SETTLED_AT_MS),
                ))
                .with_test_website_clock(),
        ));
        let (reply, question) = plane
            .websites
            .open_browser_grant_at_tier(
                "conversation",
                vec![
                    "https://docs.example.com".to_string(),
                    "https://example.net".to_string(),
                ],
                vec![
                    HazardClass::CredentialFormSubmit,
                    HazardClass::FinancialFormSubmit,
                ],
                None,
                true,
                Some("head"),
            )
            .await
            .unwrap();
        let question = question.unwrap();
        crate::consent_card::assert_contract(
            &question.body,
            &["allow_30m", "allow_origin_always", "deny"],
            "deny",
        );
        assert_eq!(
            question.body["params"]["target"]["label"],
            "docs.example.com and example.net"
        );
        assert_eq!(reply["outcome"], "consent_pending");
        assert_eq!(
            question.body["params"]["scope"]["origins"],
            reply["origins"]
        );
        assert_eq!(
            question.body["params"]["scope"]["tier"],
            reply["severity_ceiling"]["tier"]
        );
        // `open_browser_grant` replies consent_pending without waiting for the
        // answer, so the card is not an interrupting alert.
        assert_eq!(question.body["params"]["urgency"], "normal");
        // Signing in and paying are offered only together, as full access.
        assert_eq!(
            question.body["params"]["prompt"],
            "Fonso's own browser: allow Full site access, including sign-in and payment forms?"
        );
        // Answered from a phone, so its deadline is the phone one, not the
        // five minutes an application-control question gets.
        assert_eq!(question.deadline, Duration::from_secs(30 * 60));

        answer_browser_grant(&plane, &question, BrowserGrantChoice::SiteThirtyMinutes).await;
        let rows = plane
            .agent_grants()
            .live_rows(None, plane.agent_grants().now_ms())
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows.iter()
                .map(|row| row.subject.clone())
                .collect::<Vec<_>>(),
            vec![
                crate::agent_grants::GrantSubject::Origin("https://docs.example.com".into()),
                crate::agent_grants::GrantSubject::Origin("https://example.net".into())
            ]
        );
        for row in rows {
            assert_eq!(
                row.hazards,
                vec![
                    HazardClass::CredentialFormSubmit,
                    HazardClass::FinancialFormSubmit
                ]
            );
            assert_eq!(row.max_level, MUTATE_DURABLE);
            assert_eq!(row.granted_at_ms, SETTLED_AT_MS);
            assert_eq!(row.expires_at_ms, Some(row.granted_at_ms + 1_800_000));
            for origin in [
                "https://example.com",
                "https://mail.example.com",
                "https://docs.example.com:8443",
                "http://docs.example.com",
            ] {
                assert!(
                    !crate::agent_grants::GrantDemand::Browser {
                        target: crate::agent_grants::BrowserTarget::AgentProfile,
                        origin: origin.into(),
                        severity: Severity::new(OBSERVE, false, false),
                        hazards: Default::default(),
                    }
                    .covers(&row),
                    "{origin}"
                );
            }
        }
    }

    #[tokio::test]
    async fn browser_grant_preserves_first_site_order_when_hosts_share_a_domain() {
        use crate::agent_grants::GrantSubject;

        let plane = plane(TargetResolution::NotRunning).with_agent_grants(Arc::new(
            crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into())),
        ));
        let (_, question) = plane
            .websites
            .open_browser_grant_at_tier(
                "conversation",
                vec![
                    "https://docs.zeta.net".into(),
                    "https://middle.org".into(),
                    "https://alpha.com".into(),
                    "https://mail.zeta.net".into(),
                ],
                vec![],
                Some(MUTATE_DURABLE),
                true,
                Some("head"),
            )
            .await
            .unwrap();
        answer_browser_grant(&plane, &question.unwrap(), BrowserGrantChoice::OriginAlways).await;
        let store = plane.agent_grants();
        let subjects: Vec<_> = store
            .live_rows(None, store.now_ms())
            .unwrap()
            .into_iter()
            .map(|row| row.subject)
            .collect();
        assert_eq!(
            subjects,
            vec![
                GrantSubject::Domain("zeta.net".into()),
                GrantSubject::Domain("middle.org".into()),
                GrantSubject::Domain("alpha.com".into()),
            ]
        );
    }

    /// A requested tier above the default must be spelled out for the person,
    /// must raise only the tier, and must never turn on the credential or
    /// financial flags, which only a disclosed hazard can grant.
    #[tokio::test]
    async fn a_requested_tier_is_told_to_the_person_and_raises_only_the_tier() {
        let plane = plane(TargetResolution::NotRunning).with_agent_grants(Arc::new(
            crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into()))
                .with_test_website_clock(),
        ));
        let (reply, question) = plane
            .websites
            .open_browser_grant_at_tier(
                "conversation",
                vec!["https://example.com".to_string()],
                vec![],
                Some(MUTATE_DURABLE),
                true,
                Some("head"),
            )
            .await
            .unwrap();
        let question = question.unwrap();
        assert_eq!(
            reply["severity_ceiling"],
            json!({"tier": 4, "name": "mutate_durable", "credential": false, "financial": false})
        );
        assert_eq!(
            question.body["params"]["scope"],
            json!({
                "origins": ["https://example.com"],
                "tier": 4,
                "hazards": HazardClass::ALL.map(HazardClass::as_str),
            })
        );
        assert_eq!(
            question.body["params"]["prompt"],
            "Fonso's own browser: allow Full site access, including sign-in and payment forms?"
        );
        answer_browser_grant(&plane, &question, BrowserGrantChoice::SiteThirtyMinutes).await;
        let rows = plane
            .agent_grants()
            .live_rows(None, plane.agent_grants().now_ms())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].max_level, MUTATE_DURABLE);
        assert!(rows[0].hazards.is_empty());

        let (reply, question) = plane
            .websites
            .open_browser_grant_at_tier(
                "conversation",
                vec!["https://example.com".to_string()],
                vec![],
                Some(MUTATE_REVERSIBLE),
                true,
                None,
            )
            .await
            .unwrap();
        assert_eq!(reply["severity_ceiling"]["name"], "mutate_reversible");
        assert_eq!(
            question.unwrap().body["params"]["prompt"],
            "Fonso's own browser: allow Edit access?"
        );

        // A tier at or below what the hazards imply changes neither the
        // ceiling nor the words.
        let (reply, question) = plane
            .websites
            .open_browser_grant_at_tier(
                "conversation",
                vec!["https://example.com".to_string()],
                vec![],
                Some(OBSERVE),
                true,
                None,
            )
            .await
            .unwrap();
        assert_eq!(reply["severity_ceiling"]["tier"], 2);
        assert_eq!(
            question.unwrap().body["params"]["prompt"],
            "Fonso's own browser: allow Browse access?"
        );
    }

    #[tokio::test]
    async fn a_requested_tier_outside_the_grantable_range_is_refused() {
        let plane = plane(TargetResolution::NotRunning);
        for tier in [0, crate::authorization::ACTUATE, u8::MAX] {
            assert_eq!(
                plane
                    .websites
                    .open_browser_grant_at_tier(
                        "conversation",
                        vec!["https://example.com".to_string()],
                        vec![],
                        Some(tier),
                        true,
                        None,
                    )
                    .await
                    .unwrap_err(),
                BrowserGrantRequestError::InvalidSeverityTier,
                "tier {tier}"
            );
        }
        assert_eq!(plane.websites.browser_grant_count().await, 0);
    }

    /// The approval of a saved login asks about this note before it lets a Fonso
    /// press the sign-in button.
    #[tokio::test]
    async fn a_no_to_a_site_is_remembered_until_the_person_allows_the_site() {
        const SITE: &str = "https://example.test";
        let plane = plane(TargetResolution::NotRunning).with_agent_grants(Arc::new(
            crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into()))
                .with_test_website_clock(),
        ));
        for allowed in [false, true] {
            let (_, question) = plane
                .websites
                .open_browser_grant_at_tier(
                    "conversation",
                    vec![SITE.to_string()],
                    vec![HazardClass::CredentialFormSubmit],
                    None,
                    true,
                    Some("head"),
                )
                .await
                .unwrap();
            let question = question.unwrap();
            plane
                .websites
                .record_prepared(&question.ask_id, &question.pending);
            if allowed {
                answer_browser_grant(&plane, &question, BrowserGrantChoice::SiteThirtyMinutes)
                    .await;
            } else {
                plane
                    .websites
                    .settle_browser_grant(&question.ask_id, Some(&json!({"decision": "deny"})))
                    .await;
            }
            // The browser plane reads the note through the grants that it shares.
            let grants = plane.websites.browser_grants();
            let grants = grants.lock().await;
            let declined = grants.declined_sites();
            assert_eq!(declined.contains("conversation", SITE), !allowed);
            assert!(!declined.contains("another", SITE));
        }
    }

    #[tokio::test]
    async fn browser_grant_refusal_and_no_agent_each_leave_the_store_empty() {
        let plane = plane(TargetResolution::NotRunning);
        let (reply, question) = plane
            .websites
            .open_browser_grant(
                "conversation",
                vec!["https://example.test".to_string()],
                vec![HazardClass::CredentialFormSubmit],
                true,
            )
            .await
            .unwrap();
        assert_eq!(reply["outcome"], "consent_pending");
        let question = question.unwrap();
        plane
            .websites
            .record_prepared(&question.ask_id, &question.pending);
        assert!(
            plane
                .websites
                .settle_browser_grant(&question.ask_id, Some(&json!({"decision": "deny"})))
                .await
        );
        assert_eq!(plane.websites.browser_grant_count().await, 0);

        let (unavailable, question) = plane
            .websites
            .open_browser_grant(
                "conversation",
                vec!["https://example.test".to_string()],
                vec![HazardClass::UnverifiedFormContents],
                false,
            )
            .await
            .unwrap();
        assert_eq!(unavailable["outcome"], "consent_unavailable");
        assert!(question.is_none());
        assert_eq!(plane.websites.browser_grant_count().await, 0);
    }

    /// A browser call held open on the answer blocks the agent, so its card is
    /// sent at high urgency; the same grant asked ahead is not.
    #[tokio::test]
    async fn only_a_browser_grant_held_in_call_is_sent_at_high_urgency() {
        let plane = plane(TargetResolution::NotRunning);
        let origins = vec!["https://example.com".to_string()];
        let facts = crate::test_support::head_website_facts("conversation", "");
        let (_, held) = plane
            .websites
            .open_in_call_browser_grant(&facts, origins.clone(), vec![], Some(OBSERVE))
            .await
            .unwrap();
        let (_, ahead) = plane
            .websites
            .open_browser_grant_at_tier("conversation", origins, vec![], Some(OBSERVE), true, None)
            .await
            .unwrap();
        assert_eq!(held.unwrap().body["params"]["urgency"], "high");
        assert_eq!(ahead.unwrap().body["params"]["urgency"], "normal");
    }
}
