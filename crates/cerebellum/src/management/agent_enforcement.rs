//! A site-permission question records the admitted caller that may receive its
//! grant. The original caller or a later session call reading Cingulate's
//! answers must apply the answer to that same holder, not to the later caller.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

use super::{
    BrowserGrantChoice, BrowserGrantSettlement, ManagementPlane, PendingBrowserGrant,
    PreparedConsent, Question,
};
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::agent_grants::{
    AgentGrant, AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder, GrantSubject,
};
use crate::cingulate_client::answer_time::{applying_recorded_card, Raised, THIRTY_MINUTES_MS};
use crate::cingulate_client::desk::{
    ApplyFailed, ConsentDesk, Ending, OptionWrite, RaisedCard, SavedWrite, WebsiteEffect,
};
use crate::cingulate_client::live_call::SessionKey;
use crate::cingulate_client::wire::{CardState, Record};
use crate::fleet_permissions::{Enclosed, WebsiteChoice};
use crate::permission_cards::website_subject::{
    answer_terms, frozen_terms, website_parts, without_device_check, WebsiteAnswerTerms,
    WebsiteGrantTerms,
};

impl Question {
    pub(crate) fn matches_delivered_browser_grants(&self, ids: &[String]) -> bool {
        !matches!(&self.prepared, PreparedConsent::Browser(pending)
            if pending.frozen_subject.is_some() && pending.grant_ids() != ids)
    }

    #[cfg(test)]
    pub(crate) fn freeze_browser_fixture(
        &mut self,
        offer: crate::website_access::WebsiteAccessOffer,
        choices: Vec<BrowserGrantChoice>,
    ) {
        let PreparedConsent::Browser(pending) = &mut self.prepared else {
            panic!("expected a browser question");
        };
        pending.severity = offer.severity();
        pending.disclosed_hazards = offer.hazards().iter().copied().collect();
        pending.choices = choices;
        pending.frozen_subject = Some(
            crate::permission_cards::website_subject::encode(
                &pending.subject(),
                pending.grant_ids(),
                WebsiteGrantTerms {
                    severity: pending.severity,
                    hazards: pending.disclosed_hazards.clone(),
                },
                false,
            )
            .unwrap(),
        );
        self.body = super::browser_grant_question(
            &pending.authorized_origins,
            &pending
                .disclosed_hazards
                .iter()
                .map(|hazard| hazard.as_str().into())
                .collect::<Vec<_>>(),
            pending.severity,
            crate::consent_card::Urgency::Normal,
            &pending.choices,
        );
    }

    #[cfg(test)]
    pub(crate) fn bind_holder(
        &mut self,
        holder: Option<GrantHolder>,
    ) -> Result<(), crate::permission_cards::GrantCardRefusal> {
        self.bind_holder_for_website_approval(holder)
    }

    pub(crate) fn bind_holder_for_website_approval(
        &mut self,
        holder: Option<GrantHolder>,
    ) -> Result<(), crate::permission_cards::GrantCardRefusal> {
        if let PreparedConsent::Browser(pending) = &mut self.prepared {
            pending.holder = holder;
            pending.choices = crate::permission_cards::browser_choices(
                &pending.authorized_origins,
                &pending.disclosed_hazards,
                pending.severity,
                pending.holder.as_ref(),
                pending.can_record,
            );
            self.body = super::browser_grant_question(
                &pending.authorized_origins,
                &pending
                    .disclosed_hazards
                    .iter()
                    .map(|hazard| hazard.as_str().to_string())
                    .collect::<Vec<_>>(),
                pending.severity,
                if self.body["params"]["urgency"] == "normal" {
                    crate::consent_card::Urgency::Normal
                } else {
                    crate::consent_card::Urgency::High
                },
                &pending.choices,
            );
            crate::permission_cards::require_grant_choice(&self.body, pending.holder.as_ref())?;
        }
        Ok(())
    }
}

impl PendingBrowserGrant {
    pub(super) fn base_subject(&self) -> String {
        crate::cingulate_client::subject::website_access_in_call(
            &self.conversation_key,
            &self.authorized_origins,
        )
    }

    pub(super) fn subject(&self) -> String {
        self.frozen_subject
            .clone()
            .unwrap_or_else(|| self.base_subject())
    }

    pub(super) fn grant_ids(&self) -> Vec<String> {
        self.choices
            .iter()
            .map(|choice| choice.option_id().into())
            .collect()
    }

    fn terms(
        &self,
        subject: &str,
        grant_ids: &[String],
        choice: BrowserGrantChoice,
    ) -> Option<WebsiteAnswerTerms> {
        if !subject.starts_with(&self.base_subject()) {
            return None;
        }
        let terms = answer_terms(
            subject,
            grant_ids,
            choice,
            WebsiteGrantTerms {
                severity: self.severity,
                hazards: self.disclosed_hazards.clone(),
            },
        )
        .ok()?;
        let selected = match &terms {
            WebsiteAnswerTerms::Frozen(terms) | WebsiteAnswerTerms::Legacy(terms) => terms,
        };
        if choice.all_sites()
            && !super::offered_browser_grant_choices(
                &self.authorized_origins,
                &selected.hazards,
                selected.severity,
                true,
            )
            .contains(&choice)
        {
            return None;
        }
        Some(terms)
    }

    fn matches_owner(&self, card: &RaisedCard) -> bool {
        self.holder.as_ref().is_some_and(|holder| {
            card.lifecycle.agent_id.as_deref() == Some(holder.agent_id())
                && !matches!(holder, GrantHolder::Worker { scope_ref, .. } if scope_ref != &card.session.scope_ref)
        })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Site {
    Origin(String),
    Domain(String),
    AllPublic,
}

impl Site {
    fn subject(&self) -> GrantSubject {
        match self {
            Self::Origin(origin) => GrantSubject::Origin(origin.clone()),
            Self::Domain(domain) => GrantSubject::Domain(domain.clone()),
            Self::AllPublic => GrantSubject::AllSites,
        }
    }
}

/// The lasting choice with this option id on a card that was raised for an agent's own
/// browser. `None` if the card has none that could be signed.
pub(crate) fn lasting_choice_on(card: &RaisedCard, option_id: &str) -> Option<WebsiteChoice> {
    let choice = [
        BrowserGrantChoice::OriginAlways,
        BrowserGrantChoice::AllSitesAlways,
    ]
    .into_iter()
    .find(|choice| choice.option_id() == option_id)?;
    let agent = card.lifecycle.agent_id.as_deref()?;
    lasting_choice(agent, &card.subject, &card.grant_ids, choice)
}

pub(super) fn lasting_choice(
    agent_id: &str,
    subject: &str,
    grant_ids: &[String],
    choice: BrowserGrantChoice,
) -> Option<WebsiteChoice> {
    let (origins, terms) = frozen_terms(subject, grant_ids, choice).ok()?;
    let sites = sites(&origins, choice);
    Some(WebsiteChoice {
        agent_id: agent_id.to_owned(),
        sites: sites.iter().map(Site::subject).collect(),
        severity: terms.severity,
        hazards: terms.hazards,
    })
}

fn sites(origins: &[String], choice: BrowserGrantChoice) -> Vec<Site> {
    if choice.all_sites() {
        return vec![Site::AllPublic];
    }
    let mut seen = HashSet::new();
    origins
        .iter()
        .map(|origin| {
            if choice == BrowserGrantChoice::OriginAlways {
                if let Some(domain) = crate::browser_standing_grants::domain_scope(origin) {
                    return Site::Domain(domain);
                }
            }
            Site::Origin(origin.clone())
        })
        .filter(|site| seen.insert(site.clone()))
        .collect()
}

/// What each option of a card for the agents' own browser writes, in the card's order.
/// It is read from what the card was frozen with, so it can't be wider than what the
/// person saw. `None` when an option can't be read.
pub(crate) fn website_writes(subject: &str, grant_ids: &[String]) -> Option<Vec<OptionWrite>> {
    grant_ids
        .iter()
        .map(|id| {
            let choice = browser_choice(id)?;
            let (origins, terms) = frozen_terms(subject, grant_ids, choice).ok()?;
            Some(option_write(choice, &sites(&origins, choice), &terms))
        })
        .collect()
}

fn browser_choice(id: &str) -> Option<BrowserGrantChoice> {
    [
        BrowserGrantChoice::SiteThirtyMinutes,
        BrowserGrantChoice::OriginAlways,
        BrowserGrantChoice::AllSitesThirtyMinutes,
        BrowserGrantChoice::AllSitesAlways,
    ]
    .into_iter()
    .find(|choice| choice.option_id() == id)
}

fn option_write(
    choice: BrowserGrantChoice,
    sites: &[Site],
    terms: &WebsiteGrantTerms,
) -> OptionWrite {
    OptionWrite {
        option: choice.option_id().into(),
        subjects: sites.iter().map(Site::subject).collect(),
        level: terms.severity.tier,
        hazards: if choice.all_sites() {
            Vec::new()
        } else {
            terms.hazards.iter().copied().collect()
        },
        lasting: choice.lasting(),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Receipt {
    card: String,
    choice: BrowserGrantChoice,
    answered_at: Option<u64>,
}

type ReceiptSlot = Mutex<Option<Receipt>>;

struct ObservedSite {
    row: Option<AgentGrant>,
    order_stamp: Option<u64>,
    receipt: Option<Receipt>,
    latest: Arc<ReceiptSlot>,
}

pub(crate) struct WebsiteObservation {
    before_request: crate::agent_grants::WebsiteTime,
    conversation: String,
    session: SessionKey,
    subject: String,
    grant_ids: Vec<String>,
    machine: String,
    sites: HashMap<Site, ObservedSite>,
    /// Read back from the saved card, because an earlier run of the module raised it.
    restored: bool,
}

#[derive(Default)]
pub(super) struct WebsiteOrder {
    // Only a raise in flight or a registered pending card owns the slot. Keep
    // the last consumed answer even if its row or desk record disappears.
    receipts: HashMap<(GrantHolder, String, Site), Weak<ReceiptSlot>>,
    registered: HashMap<String, (RaisedCard, WebsiteObservation)>,
}

impl WebsiteOrder {
    pub(super) fn forget(&mut self, id: &str) {
        self.registered.remove(id);
    }

    pub(super) fn forget_conversation(&mut self, conversation: &str) {
        self.registered
            .retain(|_, (_, observed)| observed.conversation != conversation);
    }
}

pub(crate) struct WebsiteAnswer<'a> {
    pub(crate) desk: &'a ConsentDesk,
    pub(crate) record: &'a Record,
}

fn exact_row(
    store: &AgentGrants,
    holder: &GrantHolder,
    site: &Site,
) -> Result<Option<AgentGrant>, crate::agent_grants::AgentGrantStoreError> {
    store.browser_answer_row(holder, &site.subject(), BrowserTarget::AgentProfile)
}

impl ManagementPlane {
    pub(crate) fn forget_agent_website(&self, id: &str) {
        self.agent_website_order.lock().unwrap().forget(id);
    }

    pub(crate) fn begin_agent_website(
        &self,
        desk: &ConsentDesk,
        session: &SessionKey,
        question: &Question,
        subject: &str,
        grant_ids: &[String],
    ) -> Result<Option<WebsiteObservation>, Ending> {
        let (Some(store), PreparedConsent::Browser(pending)) =
            (&self.unified_grants, &question.prepared)
        else {
            return Ok(None);
        };
        let holder = pending.holder.as_ref().ok_or(Ending::DeliveryFailed)?;
        if grant_ids.is_empty()
            || grant_ids.iter().any(|id| {
                !pending
                    .choices
                    .iter()
                    .any(|choice| choice.option_id() == id)
            })
        {
            return Err(Ending::DeliveryFailed);
        }
        let machine = store
            .machine_uuid()
            .ok_or(Ending::DeliveryFailed)?
            .to_owned();
        let mut order = self.agent_website_order.lock().unwrap();
        order.registered.retain(|id, _| {
            desk.raised(id).is_some_and(|card| {
                !card.applied && !card.lifecycle.ended && !card.lifecycle.answer_lost
            })
        });
        order.receipts.retain(|_, slot| slot.strong_count() != 0);
        let mut observed = HashMap::new();
        for &choice in &pending.choices {
            if !grant_ids.iter().any(|id| id == choice.option_id()) {
                continue;
            }
            if pending.terms(subject, grant_ids, choice).is_none() {
                return Err(Ending::DeliveryFailed);
            }
            for site in sites(&pending.authorized_origins, choice) {
                if observed.contains_key(&site) {
                    continue;
                }
                let key = (holder.clone(), machine.clone(), site.clone());
                let latest = order
                    .receipts
                    .get(&key)
                    .and_then(Weak::upgrade)
                    .unwrap_or_else(|| {
                        let slot = Arc::new(Mutex::new(None));
                        order.receipts.insert(key, Arc::downgrade(&slot));
                        slot
                    });
                let receipt = latest.lock().unwrap().clone();
                let row = exact_row(store, holder, &site).map_err(|_| Ending::DeliveryFailed)?;
                observed.insert(
                    site.clone(),
                    ObservedSite {
                        order_stamp: row
                            .as_ref()
                            .and_then(|row| store.browser_answer_order_stamp(row)),
                        row,
                        receipt,
                        latest,
                    },
                );
            }
        }
        Ok(Some(WebsiteObservation {
            before_request: store.observe_website_time(),
            conversation: pending.conversation_key.clone(),
            session: session.clone(),
            subject: subject.into(),
            grant_ids: grant_ids.to_vec(),
            machine,
            sites: observed,
            restored: false,
        }))
    }

    pub(crate) fn register_agent_website(
        &self,
        question: &Question,
        card: RaisedCard,
        observed: WebsiteObservation,
    ) -> Result<(), Ending> {
        let PreparedConsent::Browser(pending) = &question.prepared else {
            return Err(Ending::DeliveryFailed);
        };
        if card.applied
            || card.lifecycle.ended
            || card.lifecycle.answer_lost
            || card.session != observed.session
            || card.subject != observed.subject
            || card.grant_ids != observed.grant_ids
            || !pending.matches_owner(&card)
        {
            return Err(Ending::DeliveryFailed);
        }
        let id = card.elicitation_id.clone();
        let mut order = self.agent_website_order.lock().unwrap();
        if order.registered.contains_key(&id) {
            return Err(Ending::DeliveryFailed);
        }
        order.registered.insert(id.clone(), (card, observed));
        self.record_prepared_consent(question, &id);
        Ok(())
    }

    /// What the answer to a registered card writes, to be saved with the card.
    pub(crate) fn write_of_agent_website(&self, id: &str) -> Option<SavedWrite> {
        let pending = self
            .pending_browser_grants
            .lock()
            .unwrap()
            .get(id)
            .cloned()?;
        let order = self.agent_website_order.lock().unwrap();
        let (card, observed) = order.registered.get(id)?;
        let options = card
            .grant_ids
            .iter()
            .map(|id| {
                let choice = browser_choice(id)?;
                let terms = match pending.terms(&card.subject, &card.grant_ids, choice)? {
                    WebsiteAnswerTerms::Frozen(terms) => terms,
                    // It never said which sites its options cover.
                    WebsiteAnswerTerms::Legacy(_) => return None,
                };
                let sites = sites(&pending.authorized_origins, choice);
                Some(option_write(choice, &sites, &terms))
            })
            .collect::<Option<_>>()?;
        let before = observed
            .sites
            .values()
            .filter_map(|site| site.row.clone())
            // The others live only as long as this run of the module.
            .filter(|row| row.expires_at_ms.is_none())
            .collect();
        Some(SavedWrite::websites(
            pending.holder.clone()?,
            &observed.machine,
            observed.before_request.moment(),
            options,
            before,
        ))
    }

    /// Take up again a card whose question isn't in memory, from what was saved with
    /// it. From here on it is answered and joined like any other.
    pub(crate) fn restore_agent_website(&self, card: &RaisedCard) -> bool {
        let (Some(store), Some(write)) = (&self.unified_grants, card.write()) else {
            return false;
        };
        let Some((origins, conversation_key)) = website_parts(&card.subject) else {
            return false;
        };
        let choices: Option<Vec<_>> = card.grant_ids.iter().map(|id| browser_choice(id)).collect();
        let Some((choices, (_, terms))) = choices.and_then(|choices| {
            let first = *choices.first()?;
            let terms = frozen_terms(&card.subject, &card.grant_ids, first).ok()?;
            Some((choices, terms))
        }) else {
            return false;
        };
        if store.machine_uuid() != Some(&write.machine) {
            return false;
        }
        let pending = PendingBrowserGrant {
            can_record: true,
            holder: Some(write.holder.clone()),
            conversation_key: conversation_key.clone(),
            authorized_origins: origins,
            disclosed_hazards: terms.hazards,
            severity: terms.severity,
            choices,
            frozen_subject: Some(without_device_check(&card.subject).to_owned()),
            reach: super::website_offer::Reach::Unsaid,
            standing_agent: None,
            embedded_local_page: false,
        };
        let mut order = self.agent_website_order.lock().unwrap();
        order.receipts.retain(|_, slot| slot.strong_count() != 0);
        let mut observed = HashMap::new();
        for site in pending
            .choices
            .iter()
            .flat_map(|choice| sites(&pending.authorized_origins, *choice))
        {
            let key = (write.holder.clone(), write.machine.clone(), site.clone());
            let latest = order
                .receipts
                .get(&key)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| {
                    let slot = Arc::new(Mutex::new(None));
                    order.receipts.insert(key, Arc::downgrade(&slot));
                    slot
                });
            let subject = site.subject();
            let row = write.before.iter().find(|row| row.subject == subject);
            observed.entry(site).or_insert(ObservedSite {
                order_stamp: row.and_then(|row| store.browser_answer_order_stamp(row)),
                row: row.cloned(),
                receipt: None,
                latest,
            });
        }
        let observation = WebsiteObservation {
            before_request: store.website_time_at(write.raised),
            conversation: conversation_key,
            session: card.session.clone(),
            subject: card.subject.clone(),
            grant_ids: card.grant_ids.clone(),
            machine: write.machine.clone(),
            sites: observed,
            restored: true,
        };
        order
            .registered
            .insert(card.elicitation_id.clone(), (card.clone(), observation));
        self.pending_browser_grants
            .lock()
            .unwrap()
            .insert(card.elicitation_id.clone(), pending);
        true
    }

    pub(crate) fn same_browser_offer(&self, question: &Question, id: &str) -> bool {
        let PreparedConsent::Browser(incoming) = &question.prepared else {
            return true;
        };
        self.pending_browser_grants
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|pending| {
                pending.holder == incoming.holder
                    && pending.severity == incoming.severity
                    && pending.disclosed_hazards == incoming.disclosed_hazards
                    && pending.choices == incoming.choices
                    && pending.subject() == incoming.subject()
            })
    }

    /// `Err` while the removals in the queue aren't known. The answer is then as it was
    /// before, and has to be applied again.
    pub(super) fn record_agent_browser_answer(
        &self,
        pending: &PendingBrowserGrant,
        card_ref: &str,
        choice: BrowserGrantChoice,
        answer: WebsiteAnswer<'_>,
    ) -> Result<BrowserGrantSettlement, ApplyFailed> {
        let Some(holder) = pending.holder.clone() else {
            return Ok(BrowserGrantSettlement::NotRecorded {
                reason: "agent_not_attested",
            });
        };
        // A signed permission that can't count yet: the person has allowed the action all
        // the same, so this computer allows what the card offers for 30 minutes.
        let signed = match &answer.record.enclosed {
            Some(Enclosed::ThirtyMinutes(signed)) => Some(signed),
            _ => None,
        };
        let granted = match signed {
            Some(_) => choice.for_thirty_minutes(),
            None => choice,
        };
        let always = granted.lasting();
        if choice.lasting() && matches!(holder, GrantHolder::Worker { .. }) {
            return Ok(BrowserGrantSettlement::UnrecognizedAnswer);
        }
        let store = self.agent_grants();
        let storage_failure = BrowserGrantSettlement::NotRecorded {
            reason: "grant_storage_unavailable",
        };
        // Hold the ordering lock through publication, but don't wait for the
        // person or hold the desk registry lock while saving grants.
        let mut order = self.agent_website_order.lock().unwrap();
        let Some((registered, observed)) = order.registered.remove(card_ref) else {
            return Ok(BrowserGrantSettlement::UnknownAsk);
        };
        let Some(current) = answer.desk.raised(card_ref) else {
            return Ok(BrowserGrantSettlement::UnknownAsk);
        };
        let record = answer.record;
        let settled = store.observe_website_time();
        let now = settled.wall_ms;
        let raw_time = record.raw.get("answered_at_ms");
        let answered_at = raw_time.and_then(serde_json::Value::as_u64);
        let accepted_after_request = observed
            .before_request
            .verified_answer_end_ns(
                &settled,
                record.received_uptime_ns,
                record.answered_uptime_ms(),
            )
            .is_some();
        // A temporary grant whose acceptance reading is verified for this
        // request runs on the elapsed clock alone, so its wall stamp may look
        // later than this computer's wall clock (set back since the answer).
        // Every other answer still needs a stamp no later than now.
        let elapsed_verified = !always && accepted_after_request;
        // Nobody can answer a card before it was requested. An Always answer
        // stamped earlier is refused, unless the elapsed clock shows that it was
        // accepted after the request: then the wall clock was set back between
        // the two.
        let answered_too_early = always
            && !accepted_after_request
            && answered_at.is_some_and(|at| at < observed.before_request.wall_ms);
        if current.applied
            || current.lifecycle.ended
            || current.lifecycle.answer_lost
            || current.kind != registered.kind
            || current.session != registered.session
            || current.subject != registered.subject
            || current.grant_ids != registered.grant_ids
            || current.decline_id != registered.decline_id
            || current.lifecycle.raised_at_ms != registered.lifecycle.raised_at_ms
            || !pending.matches_owner(&current)
            || store.machine_uuid() != Some(&observed.machine)
            || record.elicitation_id != card_ref
            || record.state != CardState::Answered
            || record.answered_choice_id.as_deref() != Some(choice.option_id())
            || (raw_time.is_some() && answered_at.is_none())
            || (current.lifecycle.answered
                && (current.lifecycle.answer_choice.as_deref() != Some(choice.option_id())
                    || current
                        .lifecycle
                        .settled_at_ms
                        .is_some_and(|at| Some(at) != answered_at)))
        {
            return Ok(BrowserGrantSettlement::NotGranted);
        }
        match &record.enclosed {
            Some(Enclosed::InForce(_)) => return Ok(BrowserGrantSettlement::Granted(choice)),
            Some(Enclosed::ThirtyMinutes(_)) => {}
            Some(Enclosed::RemovedSince) => return Ok(BrowserGrantSettlement::RemovedSince),
            Some(Enclosed::Later) => return Ok(BrowserGrantSettlement::NotGranted),
            None if record.grant_containers().is_none() => {}
            // What was signed is never replaced by a permission of this computer, or
            // that one would stay when the person removes the other.
            None | Some(Enclosed::Refused) => {
                return Ok(BrowserGrantSettlement::UnrecognizedAnswer)
            }
        }
        // Without a row for 30 minutes the signed permission can still count, or already
        // does. So nothing is written down then: it isn't true that nothing came of the
        // answer.
        let nothing_applied = || {
            if signed.is_none() {
                answer
                    .desk
                    .note_website_effect(&current, WebsiteEffect::NotApplied);
            }
        };
        let answered_too_late = answered_at.is_some_and(|at| at > now && !elapsed_verified);
        if answered_too_early || answered_too_late {
            // The checks above ruled out a replay, so nothing was ever written
            // for this answer and Approvals can say so.
            nothing_applied();
            return Ok(BrowserGrantSettlement::NotGranted);
        }
        let Some(terms) = pending.terms(&current.subject, &current.grant_ids, choice) else {
            return Ok(BrowserGrantSettlement::UnrecognizedAnswer);
        };
        // A legacy agent-browser Always offer is safe without a frozen site
        // list: only the process that raised the offer has its registration.
        // After a restart there is no registration, so the answer cannot grant.
        let (terms, start) = match (terms, answered_at) {
            (WebsiteAnswerTerms::Frozen(terms) | WebsiteAnswerTerms::Legacy(terms), Some(at)) => {
                (terms, at)
            }
            (WebsiteAnswerTerms::Legacy(terms), None)
                if observed.before_request.wall_ms <= now || elapsed_verified =>
            {
                (terms, observed.before_request.wall_ms)
            }
            _ => return Ok(BrowserGrantSettlement::NotGranted),
        };
        if !always && start.checked_add(THIRTY_MINUTES_MS).is_none() {
            return Ok(BrowserGrantSettlement::NotGranted);
        }
        let deadline = if always {
            None
        } else {
            observed
                .before_request
                .deadline(
                    &settled,
                    record.received_uptime_ns,
                    start,
                    record.answered_uptime_ms(),
                )
                .map(|deadline| deadline.standing_for(signed))
        };
        // The rows show the elapsed deadline as a wall time at settlement.
        // Only the elapsed deadline decides whether they are live.
        let expiry = deadline.as_ref().map(|deadline| deadline.wall_ms());
        let granted_at_ms = deadline
            .as_ref()
            .map_or(start, |deadline| deadline.granted_at_ms);
        if store.resume_pending_write().is_err() {
            return Ok(storage_failure);
        }
        let mut selected = Vec::new();
        for site in sites(&pending.authorized_origins, granted) {
            let Some(prior) = observed.sites.get(&site) else {
                return Ok(BrowserGrantSettlement::NotGranted);
            };
            let Ok(row) = exact_row(store, &holder, &site) else {
                return Ok(storage_failure);
            };
            let latest = prior.latest.lock().unwrap().clone();
            selected.push((site, prior, row, latest));
        }
        let mut batch = Vec::new();
        for (site, prior, row, latest) in &selected {
            let admission = admission(
                card_ref,
                choice,
                answered_at,
                observed.before_request.wall_ms,
                prior,
                row.as_ref(),
                latest.as_ref(),
            );
            if matches!(admission, BrowserAnswerAdmission::Unproven) {
                // A competing answer can prevent the entire batch from being
                // written. If any site already names this card, this may be
                // a replay; do not infer what the original write did.
                let replay = selected.iter().any(|(_, _, row, latest)| {
                    row.as_ref().and_then(|row| row.card_ref.as_deref()) == Some(card_ref)
                        || latest
                            .as_ref()
                            .is_some_and(|receipt| receipt.card == card_ref)
                });
                if !replay {
                    nothing_applied();
                }
                return Ok(BrowserGrantSettlement::NotGranted);
            }
            let row = AgentGrant {
                id: String::new(),
                holder: holder.clone(),
                hazards: if granted.all_sites() {
                    vec![]
                } else {
                    terms.hazards.iter().copied().collect()
                },
                subject: site.subject(),
                browser_target: Some(BrowserTarget::AgentProfile),
                machine_uuid: observed.machine.clone(),
                granted_at_ms,
                expires_at_ms: expiry,
                card_ref: Some(card_ref.into()),
                max_level: terms.severity.tier,
                team_id: None,
                designated_requirement: None,
            };
            batch.push((row, admission));
        }
        let publish_now = store.now_ms();
        // A timed answer without a live elapsed deadline grants nothing. The
        // wall clock can't expire one that has: the store checks its elapsed
        // deadline before and after the save.
        let expired = !always && deadline.is_none();
        let installed: Vec<AgentGrant> = batch.iter().map(|(row, _)| row.clone()).collect();
        let raised = if observed.restored {
            Raised::BeforeStart
        } else {
            Raised::AfterRemovals(observed.before_request.removals_known)
        };
        let raised_at_ms = Some(observed.before_request.wall_ms);
        let write = || {
            applying_recorded_card(record, raised_at_ms, raised, || {
                if expired {
                    Ok(BrowserAnswerWrite::NotApplied)
                } else if answered_at.is_some() {
                    store.apply_browser_answer(batch, answered_at, publish_now, deadline.as_ref())
                } else {
                    store.insert_legacy_browser_answers(
                        batch.into_iter().map(|(row, _)| row).collect(),
                        start,
                        publish_now,
                        deadline.as_ref(),
                    )
                }
            })
        };
        let result = match signed {
            // The person can have removed the permission since it was taken in.
            Some(signed) => match store.while_it_can_count(signed, write) {
                Some(result) => result,
                None => return Ok(BrowserGrantSettlement::RemovedSince),
            },
            None => write(),
        };
        if matches!(result, Err(AgentGrantStoreError::RemovalsUnread)) {
            drop(selected);
            order
                .registered
                .insert(card_ref.to_owned(), (registered, observed));
            return Err(ApplyFailed(
                AgentGrantStoreError::RemovalsUnread.to_string(),
            ));
        }
        if (expired && answered_at.is_some())
            || !matches!(
                result,
                Ok(BrowserAnswerWrite::NotApplied | BrowserAnswerWrite::AlreadyApplied)
            )
        {
            // A known but expired answer or a failed save grants nothing, but
            // neither can be ignored to let a competing card replay a write.
            // A batch that expired during its save was written, so pending
            // offers must still account for the change.
            for (_, prior, _, _) in selected {
                *prior.latest.lock().unwrap() = Some(Receipt {
                    card: card_ref.into(),
                    choice,
                    answered_at,
                });
            }
        }
        // Record what the write did while the ordering lock is still held. The
        // desk takes its registry lock only to set the effect, after the grant
        // write has finished. A store that already holds this card's rows says
        // nothing new, so the effect stays unknown.
        let effect = match &result {
            Ok(BrowserAnswerWrite::Applied(_)) => WebsiteEffect::applied(&installed),
            Ok(BrowserAnswerWrite::NotApplied | BrowserAnswerWrite::ExpiredDuringSave) | Err(_) => {
                nothing_applied();
                None
            }
            Ok(BrowserAnswerWrite::AlreadyApplied) => None,
        };
        if let Some(effect) = effect {
            // In memory only. Both callers that pass an answer, the in-call
            // wait and the answer drain, mark the card applied next, and that
            // mark's registry save stores the effect with the card.
            answer.desk.note_website_effect(&current, effect);
        }
        Ok(match result {
            Ok(BrowserAnswerWrite::Applied(_)) => BrowserGrantSettlement::Granted(granted),
            Ok(_) => BrowserGrantSettlement::NotGranted,
            Err(_) => storage_failure,
        })
    }
}

fn admission<'a>(
    card: &str,
    choice: BrowserGrantChoice,
    answered_at: Option<u64>,
    before_request: u64,
    prior: &ObservedSite,
    row: Option<&'a AgentGrant>,
    latest: Option<&Receipt>,
) -> BrowserAnswerAdmission<'a> {
    use BrowserAnswerAdmission::{Insert, Replace, Unproven};
    if row.is_some_and(|row| row.card_ref.as_deref() == Some(card))
        || latest.is_some_and(|receipt| receipt.card == card)
    {
        return Unproven;
    }
    if row.is_none() && latest.is_none() && prior.row.is_none() && prior.receipt.is_none() {
        return Insert;
    }
    let Some(answered_at) = answered_at else {
        return Unproven;
    };
    // A backward wall-clock adjustment between asking and approving can
    // refuse a legitimate Allow. Fail closed if we cannot order the answer.
    let observed_unchanged = prior.row.as_ref() == row
        && prior.receipt.as_ref() == latest
        && before_request < answered_at;
    let Some(row) = row else {
        // The offer must have seen both the absence and this consumed receipt.
        // Receipt identity proves that order even if the wall clock moved back.
        return if observed_unchanged && latest.is_some() {
            Insert
        } else {
            Unproven
        };
    };
    let observed_expired = observed_unchanged && prior.order_stamp.is_none();
    // A request raised after this exact row expired does not inherit its wall
    // stamp or its matching receipt's. Competing and already pending cards
    // still have to prove their order against the receipt they found.
    let latest = latest
        .filter(|receipt| !(observed_expired && row.card_ref.as_ref() == Some(&receipt.card)));
    let feed_precedes = latest.is_some_and(|receipt| {
        receipt.answered_at.is_some_and(|at| {
            crate::cingulate_client::desk::agent_answer_precedes(
                (card, choice.option_id(), answered_at),
                (&receipt.card, receipt.choice.option_id(), at),
            )
        })
    });
    if latest.is_some_and(|receipt| match receipt.answered_at {
        Some(at) => at >= answered_at || !(observed_unchanged || feed_precedes),
        None => !observed_unchanged,
    }) {
        return Unproven;
    }
    let bound = if observed_unchanged {
        before_request.max(prior.order_stamp.unwrap_or(0))
    } else if let Some(receipt) =
        latest.filter(|receipt| feed_precedes && row.card_ref.as_ref() == Some(&receipt.card))
    {
        let at = receipt.answered_at.unwrap_or(u64::MAX);
        if row.expires_at_ms.is_some() {
            at
        } else {
            at.max(row.granted_at_ms)
        }
    } else {
        return Unproven;
    };
    if bound >= answered_at {
        return Unproven;
    }
    Replace {
        previous: row,
        previous_answer_not_after_ms: bound,
    }
}

impl ManagementPlane {
    pub(super) fn agent_browser_answer(
        &self,
        agent: &str,
        origin: &str,
        level: Option<u64>,
        domain: Option<&str>,
    ) -> (&'static str, &'static str) {
        let level = level
            .and_then(|level| u8::try_from(level).ok())
            .unwrap_or(crate::authorization::OBSERVE);
        if crate::authorization::public_web_baseline_covers(
            origin,
            crate::authorization::Severity::new(level, false, false),
            &Default::default(),
        ) && (level == crate::authorization::OBSERVE
            || !self
                .signed_in_domains
                .is_signed_in(agent, "default", origin))
        {
            return ("yes", crate::authorization::PUBLIC_WEB_BASELINE);
        }
        let store = self.agent_grants();
        let Ok(rows) = store.live_rows(Some(agent), store.now_ms()) else {
            return ("would_ask", "browser_standing_grants_unavailable");
        };
        let covers = |required| {
            rows.iter().any(|row| {
                matches!(row.holder, GrantHolder::Head { .. })
                    && store.reusable(row)
                    && row.browser_target == Some(BrowserTarget::AgentProfile)
                    && domain.is_none_or(|domain| {
                        matches!(&row.subject, GrantSubject::Domain(granted) if granted == domain)
                            || row.subject == GrantSubject::AllSites
                    })
                    && crate::agent_grants::GrantDemand::Browser {
                        target: BrowserTarget::AgentProfile,
                        origin: origin.into(),
                        severity: crate::authorization::Severity::new(required, false, false),
                        hazards: Default::default(),
                    }
                    .covers(row)
            })
        };
        if covers(level) {
            ("yes", "standing_grant")
        } else if covers(crate::authorization::OBSERVE) {
            ("would_ask", "level_above_grant")
        } else {
            ("would_ask", "no_standing_grant")
        }
    }
}
