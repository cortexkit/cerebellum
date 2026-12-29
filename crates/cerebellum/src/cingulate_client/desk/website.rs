//! Order Your Chrome grants without using answer delivery time as a cursor.

use super::{
    lock, CardKind, CardState, ConsentDesk, RaisedCard, Record, SessionKey, UserBrowserGrant,
};
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::agent_grants::{
    AgentGrant, AgentGrantStoreError, AgentGrants, BrowserTarget, ClassificationUpgrade,
    ClassificationUse, GrantDemand, GrantHolder, GrantSubject,
};
use crate::cingulate_client::answer_time::{applying_recorded_card, Raised, THIRTY_MINUTES_MS};
use crate::permission_cards::website_subject::{
    answer_terms_under, WebsiteAnswerTerms, WebsiteGrantTerms,
};
use crate::website_grants::BrowserGrantChoice;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

mod effect;
mod feed;
pub(super) use effect::tolerant as tolerant_effect;
pub(crate) use effect::WebsiteEffect;
#[cfg(test)]
pub(crate) use effect::{AppliedWebsite, WebsiteScope};
pub(crate) use feed::agent_answer_precedes;
pub(super) use feed::WebsiteWalk;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Identity {
    holder: GrantHolder,
    subject: Site,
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

struct Selected {
    identity: Identity,
    terms: WebsiteGrantTerms,
    always: bool,
    frozen: bool,
}

fn select(subject: &str, ids: &[String], intent: &UserBrowserGrant, id: &str) -> Option<Selected> {
    select_under(
        subject,
        ids,
        intent,
        id,
        &crate::browser_standing_grants::domain_scope,
    )
}

/// Select an answer with `always_rule` scoping the named Always choice (see
/// `answer_terms_under`). Only [`receipt_proves`] passes a rule other than
/// today's: selecting an answer to grant always uses the current rule, and a
/// frozen card whose bound named Always scope no longer matches it is refused
/// here, before any first-insert proof is considered.
fn select_under(
    subject: &str,
    ids: &[String],
    intent: &UserBrowserGrant,
    id: &str,
    always_rule: &dyn Fn(&str) -> Option<String>,
) -> Option<Selected> {
    use BrowserGrantChoice::*;
    let choice = [
        SiteThirtyMinutes,
        OriginAlways,
        AllSitesThirtyMinutes,
        AllSitesAlways,
    ]
    .into_iter()
    .find(|choice| choice.option_id() == id)?;
    let base = super::super::subject::user_browser_site(&intent.origin);
    if !subject.starts_with(&base)
        || crate::classification::canonical_origin_from_url(&intent.origin).as_ref()
            != Some(&intent.origin)
    {
        return None;
    }
    let always = matches!(choice, OriginAlways | AllSitesAlways);
    if always && !matches!(intent.holder, GrantHolder::Head { .. }) {
        return None;
    }
    let (terms, frozen) = match answer_terms_under(
        subject,
        ids,
        choice,
        WebsiteGrantTerms {
            severity: intent.severity,
            hazards: intent.hazards.clone(),
        },
        always_rule,
    )
    .ok()?
    {
        WebsiteAnswerTerms::Frozen(terms) => (terms, true),
        WebsiteAnswerTerms::Legacy(mut terms) => {
            if choice.all_sites()
                && !crate::website_grants::offered_browser_grant_choices(
                    std::slice::from_ref(&intent.origin),
                    &intent.hazards,
                    intent.severity,
                    true,
                )
                .contains(&choice)
            {
                return None;
            }
            terms.severity.tier = terms
                .severity
                .tier
                .max(crate::authorization::MUTATE_REVERSIBLE);
            (terms, false)
        }
    };
    // Frozen all-public alternatives still require an eligible disclosed site;
    // their ceiling comes from the alternative, not the site's wider terms.
    if frozen
        && choice.all_sites()
        && !crate::website_grants::offered_browser_grant_choices(
            std::slice::from_ref(&intent.origin),
            &terms.hazards,
            terms.severity,
            true,
        )
        .contains(&choice)
    {
        return None;
    }
    let site = if choice.all_sites() {
        Site::AllPublic
    } else if always {
        always_rule(&intent.origin)
            .map_or_else(|| Site::Origin(intent.origin.clone()), Site::Domain)
    } else {
        Site::Origin(intent.origin.clone())
    };
    Some(Selected {
        identity: Identity {
            holder: intent.holder.clone(),
            subject: site,
        },
        terms,
        always,
        frozen,
    })
}

fn alternatives<'a>(
    subject: &'a str,
    ids: &'a [String],
    intent: &'a UserBrowserGrant,
) -> impl Iterator<Item = Identity> + 'a {
    ids.iter()
        .filter_map(|id| select(subject, ids, intent, id).map(|selection| selection.identity))
}

fn applicable(card: &RaisedCard) -> bool {
    card.kind == CardKind::UserBrowserSite
        && !card.lifecycle.ended
        && !card.applied
        && !card.lifecycle.answer_lost
        && card.lifecycle.deferred_use
        && card.lifecycle.user_browser_grant.is_some()
}

fn receipt_identity(card: &RaisedCard) -> Option<Identity> {
    receipt_selection(card, &crate::browser_standing_grants::domain_scope)
        .map(|selection| selection.identity)
}

fn receipt_selection(
    card: &RaisedCard,
    always_rule: &dyn Fn(&str) -> Option<String>,
) -> Option<Selected> {
    if card.kind != CardKind::UserBrowserSite || !card.applied || !card.lifecycle.answered {
        return None;
    }
    select_under(
        &card.subject,
        &card.grant_ids,
        card.lifecycle.user_browser_grant.as_ref()?,
        card.lifecycle.answer_choice.as_deref()?,
        always_rule,
    )
}

/// Orders consumed answers for one identity. New settlements retire the
/// preceding intent for their identity, but older registries may hold more
/// than one receipt. Prefer evidence without a trustworthy time, which cannot
/// admit an ordered insert.
fn receipt_rank(card: &RaisedCard) -> (bool, Option<u64>, Option<u64>, &str) {
    (
        card.lifecycle.settled_at_ms.is_none(),
        card.lifecycle.settled_at_ms,
        card.lifecycle.raised_at_ms,
        &card.elicitation_id,
    )
}

/// The holder of a consumed named Always answer, from plain fields only. When
/// today's rule cannot read such an answer, its card may have bound a scope
/// under an earlier domain rule.
fn named_always_holder(card: &RaisedCard) -> Option<&GrantHolder> {
    if card.kind != CardKind::UserBrowserSite
        || !card.applied
        || !card.lifecycle.answered
        || card.lifecycle.answer_choice.as_deref()
            != Some(BrowserGrantChoice::OriginAlways.option_id())
    {
        return None;
    }
    card.lifecycle
        .user_browser_grant
        .as_ref()
        .map(|intent| &intent.holder)
}

/// Whether a consumed named Always answer that today's rule cannot read is
/// evidence for `identity`: its frozen digest must prove that its card bound
/// exactly that scope. A legacy card binds nothing, so it never qualifies.
/// This only ever adds evidence against a write; it never selects an answer
/// to grant.
fn proves_under_earlier_rule(card: &RaisedCard, identity: &Identity) -> bool {
    let candidate = match &identity.subject {
        Site::Domain(domain) => Some(domain.clone()),
        Site::Origin(_) => None,
        Site::AllPublic => return false,
    };
    receipt_selection(card, &|_| candidate.clone())
        .is_some_and(|selection| selection.frozen && selection.identity == *identity)
}

/// Whether a consumed answer is evidence about `identity`, with the same
/// rules as [`Receipts::latest`]. Without the earlier-rule case, a domain
/// rule change would hide the answer and let a stale request's absence proof
/// count as a first insert.
fn receipt_proves(card: &RaisedCard, identity: &Identity) -> bool {
    match receipt_identity(card) {
        Some(today) => today == *identity,
        None => {
            named_always_holder(card).is_some_and(|holder| *holder == identity.holder)
                && proves_under_earlier_rule(card, identity)
        }
    }
}

/// Consumed answers, each read once under today's domain rule.
struct Receipts<'a> {
    latest: HashMap<Identity, &'a RaisedCard>,
    /// Consumed named Always answers that today's rule cannot read, by
    /// holder. Only these are tried against candidate identities.
    unread: HashMap<&'a GrantHolder, Vec<&'a RaisedCard>>,
}

impl<'a> Receipts<'a> {
    fn index(cards: &'a HashMap<String, RaisedCard>) -> Self {
        let mut latest = HashMap::new();
        let mut unread: HashMap<_, Vec<_>> = HashMap::new();
        for card in cards.values() {
            if let Some(identity) = receipt_identity(card) {
                let entry = latest.entry(identity).or_insert(card);
                if receipt_rank(card) > receipt_rank(entry) {
                    *entry = card;
                }
            } else if let Some(holder) = named_always_holder(card) {
                unread.entry(holder).or_default().push(card);
            }
        }
        Self { latest, unread }
    }

    /// The consumed answer that is the latest evidence about `identity`.
    fn latest(&self, identity: &Identity) -> Option<&'a RaisedCard> {
        let earlier_rule = self
            .unread
            .get(&identity.holder)
            .into_iter()
            .flatten()
            .copied()
            .filter(|card| proves_under_earlier_rule(card, identity));
        self.latest
            .get(identity)
            .copied()
            .into_iter()
            .chain(earlier_rule)
            .max_by(|a, b| receipt_rank(a).cmp(&receipt_rank(b)))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Receipt {
    id: String,
    subject: String,
    grant_ids: Vec<String>,
    intent: UserBrowserGrant,
    choice: String,
    answered_at: Option<u64>,
}

impl Receipt {
    fn of(card: &RaisedCard) -> Option<Self> {
        Some(Self {
            id: card.elicitation_id.clone(),
            subject: card.subject.clone(),
            grant_ids: card.grant_ids.clone(),
            intent: card.lifecycle.user_browser_grant.clone()?,
            choice: card.lifecycle.answer_choice.clone()?,
            answered_at: card.lifecycle.settled_at_ms,
        })
    }
}

struct Observed {
    row: Option<AgentGrant>,
    expired: bool,
    receipt: Option<Receipt>,
}

struct Observation {
    before_request: crate::agent_grants::WebsiteTime,
    session: SessionKey,
    subject: String,
    grant_ids: Vec<String>,
    intent: UserBrowserGrant,
    machine: String,
    identities: HashMap<Identity, Observed>,
    classification_waiters: Vec<Weak<ClassificationUpgrade>>,
}

#[derive(Default)]
pub(super) struct WebsiteState {
    raising: HashMap<u64, Observation>,
    registered: HashMap<String, Observation>,
    next: u64,
}

impl WebsiteState {
    pub(super) fn protected(&self, cards: &HashMap<String, RaisedCard>) -> HashSet<String> {
        let mut pending = HashSet::new();
        for card in cards.values().filter(|card| applicable(card)) {
            if let Some(intent) = &card.lifecycle.user_browser_grant {
                pending.extend(alternatives(&card.subject, &card.grant_ids, intent));
            }
        }
        for observation in self.raising.values() {
            pending.extend(observation.identities.keys().cloned());
        }
        let receipts = Receipts::index(cards);
        pending
            .iter()
            .filter_map(|identity| receipts.latest(identity))
            .map(|card| card.elicitation_id.clone())
            .collect()
    }

    pub(super) fn cleanup(&mut self, cards: &HashMap<String, RaisedCard>) {
        self.registered
            .retain(|id, _| cards.get(id).is_some_and(applicable));
    }

    pub(super) fn end_sessions(&mut self, ended: impl Fn(&SessionKey) -> bool) {
        self.raising
            .retain(|_, observation| !ended(&observation.session));
    }
}

pub(crate) struct WebsiteRaise<'a> {
    desk: &'a ConsentDesk,
    sequence: u64,
}

impl WebsiteRaise<'_> {
    pub(crate) fn register(
        self,
        card: &RaisedCard,
        store: &AgentGrants,
    ) -> Result<RaisedCard, String> {
        let desk = self.desk;
        let mut website = lock(&desk.website);
        let observed = website
            .raising
            .remove(&self.sequence)
            .ok_or("site request was not observed")?;
        if card.kind != CardKind::UserBrowserSite
            || card.session != observed.session
            || card.subject != observed.subject
            || card.grant_ids != observed.grant_ids
            || store.machine_uuid() != Some(&observed.machine)
        {
            return Err("the recorded site offer does not match the request".into());
        }
        let mut registry = lock(&desk.registry);
        let mut unchanged = true;
        {
            let receipts = Receipts::index(&registry);
            for (identity, prior) in &observed.identities {
                unchanged &= exact_row(store, identity)? == prior.row
                    && receipts.latest(identity).and_then(Receipt::of) == prior.receipt;
            }
        }
        let current = registry
            .get_mut(&card.elicitation_id)
            .filter(|current| *current == card && current.lifecycle.user_browser_grant.is_none())
            .ok_or("site card is no longer recorded")?;
        if !unchanged || current.lifecycle.ended {
            current.lifecycle.deferred_use = false;
            drop(registry);
            desk.save_with_website(&website)?;
            return Err("a site permission changed while the card was raised".into());
        }
        let mut intent = observed.intent.clone();
        intent.first_insert_choices = observed
            .grant_ids
            .iter()
            .filter(|choice| {
                select(&observed.subject, &observed.grant_ids, &intent, choice)
                    .filter(|selection| selection.frozen)
                    .and_then(|selection| observed.identities.get(&selection.identity))
                    .is_some_and(|prior| prior.row.is_none() && prior.receipt.is_none())
            })
            .cloned()
            .collect();
        current.lifecycle.user_browser_grant = Some(intent);
        current.lifecycle.raised_at_ms = Some(observed.before_request.wall_ms);
        let registered = current.clone();
        drop(registry);
        if let Err(error) = desk.save_with_website(&website) {
            if let Some(current) = lock(&desk.registry).get_mut(&card.elicitation_id) {
                current.lifecycle.user_browser_grant = None;
                current.lifecycle.deferred_use = false;
            }
            return Err(error);
        }
        website
            .registered
            .insert(card.elicitation_id.clone(), observed);
        Ok(registered)
    }
}

fn exact_row(store: &AgentGrants, identity: &Identity) -> Result<Option<AgentGrant>, String> {
    store
        .browser_answer_row(
            &identity.holder,
            &identity.subject.subject(),
            BrowserTarget::UserBrowser,
        )
        .map_err(|error| error.to_string())
}

fn owner_matches(card: &RaisedCard, intent: &UserBrowserGrant, frozen: bool) -> bool {
    if matches!(&intent.holder, GrantHolder::Worker { scope_ref, .. } if scope_ref != &card.session.scope_ref)
    {
        return false;
    }
    match card.lifecycle.agent_id.as_deref() {
        Some(agent) => agent == intent.holder.agent_id(),
        None => !frozen,
    }
}

fn admission<'a>(
    current: &RaisedCard,
    identity: &Identity,
    answered_at: Option<u64>,
    row: Option<&'a AgentGrant>,
    receipt: Option<&Receipt>,
    observation: Option<&Observation>,
) -> BrowserAnswerAdmission<'a> {
    use BrowserAnswerAdmission::{Insert, Replace, Unproven};
    let unchanged = observation.and_then(|observation| {
        let prior = observation.identities.get(identity)?;
        (prior.row.as_ref() == row && prior.receipt.as_ref() == receipt)
            .then_some((observation.before_request.wall_ms, prior.expired))
    });
    let before = unchanged.map(|(at, _)| at);
    if row.is_some_and(|row| row.card_ref.as_deref() == Some(&current.elicitation_id))
        || receipt.is_some_and(|receipt| receipt.id == current.elicitation_id)
    {
        return Unproven;
    }
    if row.is_none() && receipt.is_none() {
        // A live request that observed a row before raising it cannot treat
        // that row disappearing as a first insert.
        return if observation
            .and_then(|observation| observation.identities.get(identity))
            .is_some_and(|prior| prior.row.is_some() || prior.receipt.is_some())
        {
            Unproven
        } else {
            Insert
        };
    }
    let Some(answered_at) = answered_at else {
        return Unproven;
    };
    let Some(row) = row else {
        // A feed proves which answer was earlier, not when a row was revoked.
        // The offer must have seen the absence and the same consumed receipt.
        // A backward wall-clock adjustment between asking and approving can
        // deny a legitimate Allow. Fail closed if we cannot order the answer.
        return if before.is_some_and(|before| before < answered_at) {
            Insert
        } else {
            Unproven
        };
    };
    // A request that observed this exact row already expired need not order
    // itself by that row's answer stamp. Other receipts, including any that
    // changed since the request, still need the same ordering proof.
    let receipt = receipt.filter(|receipt| {
        !(unchanged.is_some_and(|(_, expired)| expired)
            && row.card_ref.as_ref() == Some(&receipt.id))
    });
    let receipt_before = receipt.and_then(|receipt| {
        let at = receipt.answered_at.filter(|at| *at < answered_at)?;
        if before.is_some()
            || feed::precedes(&receipt.id, identity, Some((&receipt.choice, at))) == Some(at)
        {
            Some(at)
        } else {
            None
        }
    });
    if receipt.is_some() && receipt_before.is_none()
        // An exact row observed before a request is an upper bound even for a
        // legacy receipt with no recorded answer time.
        && !(before.is_some() && receipt.is_some_and(|receipt| receipt.answered_at.is_none()))
    {
        return Unproven;
    }
    let feed_before = || {
        row.card_ref
            .as_deref()
            .and_then(|id| feed::precedes(id, identity, None))
    };
    before
        .or_else(feed_before)
        .map(|bound| bound.max(receipt_before.unwrap_or(0)))
        .filter(|bound| *bound < answered_at)
        .map_or(Unproven, |bound| Replace {
            previous: row,
            previous_answer_not_after_ms: bound,
        })
}

impl ConsentDesk {
    /// Called while holding the session settlement lock, before waiting for a
    /// registered offer. Each caller must have selected its own predecessor.
    pub(crate) fn hold_website_classification(
        &self,
        expected: &RaisedCard,
        store: &AgentGrants,
        read: &Arc<ClassificationUse>,
        action: GrantDemand,
        cancel: crate::CancelHandle,
    ) -> Option<Arc<ClassificationUpgrade>> {
        let mut website = lock(&self.website);
        let observation = website.registered.get_mut(&expected.elicitation_id)?;
        let current = self.raised(&expected.elicitation_id)?;
        if current != *expected || !applicable(&current) || current.lifecycle.user_browser_detached
        {
            return None;
        }
        let row = read.row();
        if row.holder != observation.intent.holder
            || !matches!(&action, GrantDemand::Browser { origin, .. } if *origin == observation.intent.origin)
            || !observation
                .identities
                .values()
                .any(|prior| prior.row.as_ref() == Some(row))
        {
            return None;
        }
        let pending =
            ClassificationUpgrade::arm(read, store, &current.elicitation_id, action, cancel)?;
        observation
            .classification_waiters
            .retain(|waiter| waiter.strong_count() != 0);
        observation
            .classification_waiters
            .push(Arc::downgrade(&pending));
        Some(pending)
    }

    /// Only join a card raised here. A restored card may still be drained for
    /// a permanent answer, but cannot provide timing evidence to a new call.
    pub(crate) fn open_website_offer(
        &self,
        session: &SessionKey,
        subject: &str,
    ) -> Option<RaisedCard> {
        let website = lock(&self.website);
        lock(&self.registry)
            .values()
            .find(|card| {
                applicable(card)
                    && !self.is_lost_to_a_call(card)
                    && card.session == *session
                    && card.subject == subject
                    && website.registered.contains_key(&card.elicitation_id)
            })
            .cloned()
    }

    /// Called under the session's settlement lock, before a caller joins a
    /// card. Save even if the bit is already clear: a previous save that
    /// returned an error may have written a detach confirmation to disk.
    pub(crate) fn reclaim_website_hold(&self, expected: &RaisedCard) -> Result<RaisedCard, String> {
        self.set_website_recovery(expected, false)
    }

    /// Called under the session's settlement lock, when no caller will still
    /// hold the card. Only the reply to consent.detach can prove this handoff.
    pub(crate) fn record_website_detach(
        &self,
        expected: &RaisedCard,
        reply: &Record,
    ) -> Result<(), String> {
        if reply.elicitation_id != expected.elicitation_id
            || reply.state != CardState::Pending
            || !reply.detached
        {
            return Err("the site card was not detached".into());
        }
        self.set_website_recovery(expected, true).map(|_| ())
    }

    fn set_website_recovery(
        &self,
        expected: &RaisedCard,
        detached: bool,
    ) -> Result<RaisedCard, String> {
        let website = lock(&self.website);
        let updated = {
            let mut registry = lock(&self.registry);
            let card = registry
                .get_mut(&expected.elicitation_id)
                .filter(|card| **card == *expected && applicable(card))
                .ok_or("the pending site offer changed")?;
            card.lifecycle.user_browser_detached = detached;
            // A call that reclaims the card can cancel it, so no intent stays
            // on disk; a detached card has its detach recorded.
            card.lifecycle.program_waits = false;
            card.clone()
        };
        if let Err(error) = self.save_with_website(&website) {
            if let Some(card) = lock(&self.registry)
                .get_mut(&expected.elicitation_id)
                .filter(|card| **card == updated)
            {
                card.lifecycle.user_browser_detached = expected.lifecycle.user_browser_detached;
                card.lifecycle.program_waits = expected.lifecycle.program_waits;
            }
            return Err(error);
        }
        Ok(updated)
    }

    /// Count all the request's possible identities as pending before Cingulate
    /// sees it, even though its remote ID is not yet known.
    pub(crate) fn begin_website_raise(
        &self,
        session: &SessionKey,
        subject: &str,
        grant_ids: &[String],
        intent: &UserBrowserGrant,
        store: &AgentGrants,
    ) -> Result<WebsiteRaise<'_>, String> {
        let mut website = lock(&self.website);
        let registry = lock(&self.registry);
        let machine = store
            .machine_uuid()
            .ok_or("machine identity is unavailable")?
            .to_owned();
        let mut identities = HashMap::new();
        let receipts = Receipts::index(&registry);
        for identity in alternatives(subject, grant_ids, intent) {
            let row = exact_row(store, &identity)?;
            let expired = row
                .as_ref()
                .is_some_and(|row| store.browser_answer_order_stamp(row).is_none());
            let receipt = receipts.latest(&identity).and_then(Receipt::of);
            identities.insert(
                identity,
                Observed {
                    row,
                    expired,
                    receipt,
                },
            );
        }
        let sequence = website.next;
        website.next = sequence.checked_add(1).ok_or("too many site requests")?;
        website.raising.insert(
            sequence,
            Observation {
                before_request: store.observe_website_time(),
                session: session.clone(),
                subject: subject.into(),
                grant_ids: grant_ids.to_vec(),
                intent: UserBrowserGrant {
                    first_insert_choices: Vec::new(),
                    ..intent.clone()
                },
                machine,
                identities,
                classification_waiters: Vec::new(),
            },
        );
        Ok(WebsiteRaise {
            desk: self,
            sequence,
        })
    }

    /// Called within the owning session's settlement lock. Consume the receipt
    /// durably before publishing a row, so a crash can lose a grant but cannot
    /// make the answer mint a second one.
    pub(crate) fn settle_website(
        &self,
        expected: &RaisedCard,
        record: &Record,
        store: &AgentGrants,
        drained: bool,
    ) -> Result<bool, String> {
        let mut website = lock(&self.website);
        let settled = store.observe_website_time();
        let now = settled.wall_ms;
        let Some(current) = self.raised(&expected.elicitation_id) else {
            return Ok(false);
        };
        let Some(choice) = record.answered_choice_id.as_deref() else {
            return Ok(false);
        };
        let Some(intent) = &current.lifecycle.user_browser_grant else {
            return Ok(false);
        };
        let Some(selection) = select(&current.subject, &current.grant_ids, intent, choice) else {
            return Ok(false);
        };
        let answered_at = record
            .raw
            .get("answered_at_ms")
            .and_then(serde_json::Value::as_u64);
        if current.kind != CardKind::UserBrowserSite
            || current.lifecycle.ended
            || current.lifecycle.answer_lost
            || !current.lifecycle.deferred_use
            || current.elicitation_id != record.elicitation_id
            || record.state != CardState::Answered
            || current.kind != expected.kind
            || current.session != expected.session
            || current.subject != expected.subject
            || current.grant_ids != expected.grant_ids
            || current.decline_id != expected.decline_id
            || current.lifecycle.raised_at_ms != expected.lifecycle.raised_at_ms
            || current.lifecycle.agent_id != expected.lifecycle.agent_id
            || current.lifecycle.user_browser_grant != expected.lifecycle.user_browser_grant
            || !owner_matches(&current, intent, selection.frozen)
        {
            return Ok(false);
        }
        let observation = website.registered.get(&current.elicitation_id);
        let accepted_after_request = observation.is_some_and(|observed| {
            observed
                .before_request
                .verified_answer_end_ns(
                    &settled,
                    record.received_uptime_ns,
                    record.answered_uptime_ms(),
                )
                .is_some()
        });
        // A temporary grant whose acceptance reading is verified for this
        // request runs on the elapsed clock alone, so its wall stamp may look
        // later than this computer's wall clock (set back since the answer).
        // Every other answer still needs a stamp no later than now.
        let elapsed_verified = !selection.always && accepted_after_request;
        if answered_at.is_some_and(|at| at > now && !elapsed_verified)
            || (answered_at.is_none()
                && (selection.frozen || record.raw.get("answered_at_ms").is_some()))
            || (current.lifecycle.answered
                && (current.lifecycle.answer_choice.as_deref() != Some(choice)
                    || current
                        .lifecycle
                        .settled_at_ms
                        .is_some_and(|at| Some(at) != answered_at)))
        {
            return Ok(false);
        }
        if current.applied {
            // This is a join, not a second write. Only the live store can tell
            // the caller whether its action is still permitted.
            return Ok(current.lifecycle.answered && current.lifecycle.settled_at_ms == answered_at);
        }
        if !selection.always && observation.is_none() {
            // A restored offer can still grant Always, but a timed answer
            // cannot start a lease in a new process. The drain records the
            // skipped write with the answer when it closes the card.
            return Ok(false);
        }
        // A card raised before choices were bound to their scopes (a bare or
        // `:demand=` subject) never recorded which site its named Always
        // choice showed, and today's domain rule may name a different scope.
        // Its answer cannot grant or replace a permanent site permission, even
        // when an earlier answer for today's scope is proven to come first.
        // The public Always choice has one fixed scope, so it stays usable.
        // Refusing here holds the waiting action and closes the card, so the
        // next request asks again; earlier receipts and rows are untouched.
        if selection.always && !selection.frozen && selection.identity.subject != Site::AllPublic {
            return Ok(false);
        }
        // Nobody can answer a card before it was requested. An Always answer
        // stamped earlier is refused, unless the elapsed clock shows that it was
        // accepted after the request: then the wall clock was set back between
        // the two. A restored card has no elapsed reading to compare. Cards that
        // never bound their choices to a site keep the looser rule they were
        // raised under.
        if selection.always
            && selection.frozen
            && !accepted_after_request
            && answered_at
                .zip(current.lifecycle.raised_at_ms)
                .is_some_and(|(answered, requested)| answered < requested)
        {
            return Ok(false);
        }
        let start = match answered_at {
            Some(at) => at,
            None if selection.always => now,
            None => match observation.map(|observed| observed.before_request.wall_ms) {
                Some(at) if at <= now || elapsed_verified => at,
                _ => return Ok(false),
            },
        };
        if !selection.always && start.checked_add(THIRTY_MINUTES_MS).is_none() {
            return Ok(false);
        }
        let deadline = if selection.always {
            None
        } else {
            observation.and_then(|observed| {
                observed.before_request.deadline(
                    &settled,
                    record.received_uptime_ns,
                    start,
                    record.answered_uptime_ms(),
                )
            })
        };
        // The row shows the elapsed deadline as a wall time at settlement.
        // Only the elapsed deadline decides whether it is live.
        let expiry = deadline.as_ref().map(|deadline| deadline.wall_ms());
        let granted_at_ms = deadline
            .as_ref()
            .map_or(start, |deadline| deadline.granted_at_ms);
        // The answer is consumed below, before its row is written. So look first whether
        // it may be written at all. The store looks again when it writes.
        if !store.revoke_drain.ready() {
            return Err(AgentGrantStoreError::RemovalsUnread.to_string());
        }
        store
            .resume_pending_write()
            .map_err(|error| error.to_string())?;
        let previous = exact_row(store, &selection.identity)?;
        let mut registry = lock(&self.registry);
        if registry.get(&current.elicitation_id) != Some(&current) {
            return Ok(false);
        }
        let latest = Receipts::index(&registry)
            .latest(&selection.identity)
            .and_then(Receipt::of);
        // After a restart a missing row may have been revoked or pruned, even
        // if no receipt survives. Only the original request can certify that
        // the selected identity really was absent when the card went out.
        // `select` has already refused a named Always answer whose bound scope
        // no longer matches today's rule, so this proof can only apply to the
        // scope the card showed.
        if observation.is_none()
            && previous.is_none()
            && latest.is_none()
            && (!selection.frozen || !intent.first_insert_choices.iter().any(|id| id == choice))
        {
            return Ok(false);
        }
        if observation.is_some_and(|observed| {
            store.machine_uuid() != Some(&observed.machine)
                || current.subject != observed.subject
                || current.session != observed.session
                || current.grant_ids != observed.grant_ids
                || !intent.same_offer(&observed.intent)
                || !observed.identities.contains_key(&selection.identity)
        }) {
            return Ok(false);
        }
        let admission = admission(
            &current,
            &selection.identity,
            answered_at,
            previous.as_ref(),
            latest.as_ref(),
            observation,
        );
        if matches!(admission, BrowserAnswerAdmission::Unproven) {
            return Ok(false);
        }
        let row = AgentGrant {
            id: String::new(),
            holder: selection.identity.holder.clone(),
            subject: selection.identity.subject.subject(),
            browser_target: Some(BrowserTarget::UserBrowser),
            machine_uuid: store
                .machine_uuid()
                .ok_or("machine identity is unavailable")?
                .into(),
            granted_at_ms,
            expires_at_ms: expiry,
            card_ref: Some(current.elicitation_id.clone()),
            max_level: selection.terms.severity.tier,
            hazards: selection.terms.hazards.into_iter().collect(),
            team_id: None,
            designated_requirement: None,
        };
        let mut retired = Vec::new();
        for earlier in registry.values_mut() {
            if receipt_proves(earlier, &selection.identity) {
                retired.push(earlier.clone());
                earlier.lifecycle.user_browser_grant = None;
            }
        }
        let consumed = registry
            .get_mut(&current.elicitation_id)
            .ok_or("site card is no longer recorded")?;
        consumed.applied = true;
        consumed.lifecycle.answered = true;
        consumed.lifecycle.answer_choice = Some(choice.into());
        consumed.lifecycle.settled_at_ms = answered_at;
        consumed.lifecycle.ack_owed = drained;
        consumed.lifecycle.user_browser_detached = false;
        consumed.lifecycle.program_waits = false;
        drop(registry);
        let unconsume = || {
            let mut registry = lock(&self.registry);
            for card in std::iter::once(&current).chain(&retired) {
                registry.insert(card.elicitation_id.clone(), card.clone());
            }
        };
        if let Err(error) = self.save_with_website(&website) {
            unconsume();
            return Err(error);
        }
        let observed = website.registered.remove(&current.elicitation_id);
        let now = store.now_ms();
        if !selection.always && deadline.is_none() {
            // The answer is consumed but its timed permission already ended.
            // The wall clock can't end it: the store checks the elapsed
            // deadline before and after its save.
            if self.note_website_effect(&current, WebsiteEffect::NotApplied) {
                let _ = self.save_with_website(&website);
            }
            return Ok(false);
        }
        let installed = [row.clone()];
        let raised = observed.as_ref().map_or(Raised::BeforeStart, |offer| {
            Raised::AfterRemovals(offer.before_request.removals_known)
        });
        let raised_at_ms = current.lifecycle.raised_at_ms;
        let result = applying_recorded_card(record, raised_at_ms, raised, || {
            if answered_at.is_none() {
                store.insert_legacy_browser_answer(row, now, deadline.as_ref())
            } else {
                store.apply_browser_answer_with_classification(
                    vec![(row, admission)],
                    answered_at,
                    now,
                    deadline.as_ref(),
                    observed
                        .as_ref()
                        .map_or(&[], |offer| &offer.classification_waiters),
                )
            }
        });
        if let Err(error @ AgentGrantStoreError::RemovalsUnread) = result {
            // The queue became unread since the look above. The next call finds the answer
            // as it was.
            unconsume();
            if let Some(observed) = observed {
                let id = current.elicitation_id.clone();
                website.registered.insert(id, observed);
            }
            let _ = self.save_with_website(&website);
            return Err(error.to_string());
        }
        // Record what the write did, still inside this ordering lock. A store
        // that already holds this card's rows says nothing new, so it leaves
        // the effect unknown. A failed save adds no authority, but a
        // withdrawal can still take effect.
        let effect = match &result {
            Ok(BrowserAnswerWrite::Applied(_)) => WebsiteEffect::applied(&installed),
            Ok(BrowserAnswerWrite::NotApplied | BrowserAnswerWrite::ExpiredDuringSave) | Err(_) => {
                Some(WebsiteEffect::NotApplied)
            }
            Ok(BrowserAnswerWrite::AlreadyApplied) => None,
        };
        if effect.is_some_and(|effect| self.note_website_effect(&current, effect)) {
            let _ = self.save_with_website(&website);
        }
        result
            .map(|result| matches!(result, BrowserAnswerWrite::Applied(_)))
            .map_err(|error| error.to_string())
    }
}

impl Drop for WebsiteRaise<'_> {
    fn drop(&mut self) {
        lock(&self.desk.website).raising.remove(&self.sequence);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission_cards::website_subject::{choice_scope_for, encode};
    use crate::website_access::WebsiteAccessOffer;

    const T: u64 = 1_000;
    const SITE: &str = "allow_30m";
    const ALWAYS: &str = "allow_origin_always";
    const DOTTED: &str = "https://www.example.com.";

    fn holder(agent: &str) -> GrantHolder {
        GrantHolder::Head {
            agent_id: agent.into(),
        }
    }

    fn card(id: &str, agent: &str, origin: &str, ids: &[&str]) -> RaisedCard {
        let offer = WebsiteAccessOffer::Edit;
        let terms = WebsiteGrantTerms {
            severity: offer.severity(),
            hazards: offer.hazards().iter().copied().collect(),
        };
        let grant_ids: Vec<String> = ids.iter().map(|id| (*id).into()).collect();
        RaisedCard {
            elicitation_id: id.into(),
            session: SessionKey {
                owner: "owner".into(),
                scope_ref: "scope".into(),
                scope_epoch: 1,
            },
            kind: CardKind::UserBrowserSite,
            subject: encode(
                &crate::cingulate_client::subject::user_browser_site(origin),
                grant_ids.clone(),
                terms.clone(),
                true,
            )
            .unwrap(),
            grant_ids,
            decline_id: "deny".into(),
            next_steps: Default::default(),
            applied: false,
            lifecycle: super::super::CardLifecycle {
                agent_id: Some(agent.into()),
                deferred_use: true,
                user_browser_grant: Some(UserBrowserGrant {
                    holder: holder(agent),
                    origin: origin.into(),
                    severity: terms.severity,
                    hazards: terms.hazards,
                    first_insert_choices: Vec::new(),
                }),
                raised_at_ms: Some(T - 1),
                ..Default::default()
            },
        }
    }

    fn receipt(id: &str, agent: &str, origin: &str, choice: &str, at: u64) -> RaisedCard {
        let mut card = card(id, agent, origin, &[choice]);
        card.applied = true;
        card.lifecycle.deferred_use = false;
        card.lifecycle.answered = true;
        card.lifecycle.answer_choice = Some(choice.into());
        card.lifecycle.settled_at_ms = Some(at);
        card
    }

    /// Rewrite the card as raised by a service whose rule gave `origin` the
    /// named Always scope `earlier` instead of today's.
    fn bound_earlier(card: &mut RaisedCard, origin: &str, earlier: Option<&str>) {
        let named = BrowserGrantChoice::OriginAlways;
        let today = crate::browser_standing_grants::domain_scope(origin);
        let shown = card.subject.replace(
            &choice_scope_for(named, &[(origin, today.as_deref())]),
            &choice_scope_for(named, &[(origin, earlier)]),
        );
        assert_ne!(shown, card.subject);
        card.subject = shown;
    }

    fn identity(agent: &str, subject: Site) -> Identity {
        Identity {
            holder: holder(agent),
            subject,
        }
    }

    /// A registry that refuses to store any card carrying an effect while
    /// `refuse` is set, so only the effect's own save fails.
    struct RefuseEffects {
        cards: std::sync::Mutex<Vec<RaisedCard>>,
        refuse: std::sync::atomic::AtomicBool,
    }

    impl super::super::RegistryStore for RefuseEffects {
        fn load(&self) -> Result<Vec<RaisedCard>, String> {
            Ok(self.cards.lock().unwrap().clone())
        }

        fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
            if self.refuse.load(std::sync::atomic::Ordering::SeqCst)
                && cards
                    .iter()
                    .any(|card| card.lifecycle.website_effect.is_some())
            {
                return Err("refused by the test".into());
            }
            *self.cards.lock().unwrap() = cards.to_vec();
            Ok(())
        }
    }

    /// Removals come in while the card is saved as used, just before its permission is
    /// written.
    struct RemovalsComeIn {
        cards: std::sync::Mutex<Vec<RaisedCard>>,
        grants: Arc<AgentGrants>,
        came: std::sync::atomic::AtomicBool,
    }

    impl super::super::RegistryStore for RemovalsComeIn {
        fn load(&self) -> Result<Vec<RaisedCard>, String> {
            Ok(self.cards.lock().unwrap().clone())
        }

        fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
            if !self.came.swap(true, std::sync::atomic::Ordering::SeqCst) {
                self.grants.revoke_drain.begin();
            }
            *self.cards.lock().unwrap() = cards.to_vec();
            Ok(())
        }
    }

    #[tokio::test]
    async fn removals_that_come_in_leave_the_answer_for_later() {
        let mut offered = card("el_always", "a", "https://app.example.com", &[ALWAYS]);
        let intent = offered.lifecycle.user_browser_grant.as_mut().unwrap();
        intent.first_insert_choices = vec![ALWAYS.into()];
        offered.lifecycle.user_browser_detached = true;
        let clock = Arc::new(crate::browser_standing_grants::ManualWallClock::at(T + 5));
        let store = Arc::new(
            AgentGrants::in_memory(Some("machine".into()))
                .with_clock(clock)
                .with_test_website_clock(),
        );
        let registry = Arc::new(RemovalsComeIn {
            cards: std::sync::Mutex::new(vec![offered.clone()]),
            grants: Arc::clone(&store),
            came: Default::default(),
        });
        let opener = Arc::new(crate::cingulate_client::double::ScriptedCingulate::new());
        let desk = ConsentDesk::with_store(opener.clone(), registry.clone());
        let record = Record::parse(serde_json::json!({"elicitation_id":"el_always",
            "state":"answered","answered_choice_id":ALWAYS,"answered_at_ms":T}))
        .unwrap();
        desk.settle_website(&offered, &record, &store, true)
            .unwrap_err();
        assert!(registry.came.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(desk.raised("el_always"), Some(offered.clone()));
        crate::grant_revokes::tests::read_empty_queue(&store).await;
        assert!(desk
            .settle_website(&offered, &record, &store, true)
            .unwrap());
        assert!(desk.raised("el_always").unwrap().applied);
    }

    #[test]
    fn a_failed_effect_save_keeps_the_grant_and_the_next_save_stores_the_effect() {
        use super::super::{AppliedWebsite, WebsiteScope};
        let mut offered = card("el_always", "a", "https://app.example.com", &[ALWAYS]);
        // Only the original request can prove a first insert after a restart.
        offered
            .lifecycle
            .user_browser_grant
            .as_mut()
            .unwrap()
            .first_insert_choices = vec![ALWAYS.into()];
        // Opening a registry drops an offer whose detach was never confirmed.
        offered.lifecycle.user_browser_detached = true;
        let registry = Arc::new(RefuseEffects {
            cards: std::sync::Mutex::new(vec![offered]),
            refuse: std::sync::atomic::AtomicBool::new(true),
        });
        let opener = Arc::new(crate::cingulate_client::double::ScriptedCingulate::new());
        let desk = ConsentDesk::with_store(opener.clone(), registry.clone());
        let clock = Arc::new(crate::browser_standing_grants::ManualWallClock::at(T + 5));
        let store = AgentGrants::in_memory(Some("machine".into()))
            .with_clock(clock)
            .with_test_website_clock();
        let record = Record::parse(serde_json::json!({"elicitation_id":"el_always",
            "state":"answered","answered_choice_id":ALWAYS,"answered_at_ms":T}))
        .unwrap();
        let expected = desk.raised("el_always").unwrap();
        let offer = crate::website_access::WebsiteAccessOffer::Edit;
        let effect = Some(WebsiteEffect::Applied(AppliedWebsite {
            target: BrowserTarget::UserBrowser,
            scopes: vec![WebsiteScope::Domain("example.com".into())],
            ceiling: offer.severity().tier,
            hazards: offer.hazards().iter().copied().collect(),
            started_at_ms: T,
            expires_no_later_than_ms: None,
        }));

        assert_eq!(
            desk.settle_website(&expected, &record, &store, false),
            Ok(true)
        );
        let rows = store.live_rows(None, store.now_ms()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].card_ref.as_deref(), Some("el_always"));
        let held = desk.raised("el_always").unwrap();
        assert!(held.applied);
        assert_eq!(held.lifecycle.website_effect, effect);
        // The consumed answer is on disk; its effect is not yet, so it reads
        // as unknown rather than as not granted.
        let [stored] = registry.cards.lock().unwrap().clone().try_into().unwrap();
        assert!(stored.applied);
        assert_eq!(stored.lifecycle.website_effect, None);

        // A second caller with the same answer joins without writing again.
        assert_eq!(
            desk.settle_website(&expected, &record, &store, false),
            Ok(true)
        );
        assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), rows);
        assert_eq!(desk.raised("el_always").unwrap(), held);

        registry
            .refuse
            .store(false, std::sync::atomic::Ordering::SeqCst);
        desk.save().unwrap();
        let [stored] = registry.cards.lock().unwrap().clone().try_into().unwrap();
        assert_eq!(stored.lifecycle.website_effect, effect);
        let reopened = ConsentDesk::with_store(opener, registry.clone());
        assert_eq!(
            reopened
                .raised("el_always")
                .unwrap()
                .lifecycle
                .website_effect,
            effect
        );
        assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), rows);
    }

    #[test]
    fn pending_identities_protect_only_their_latest_receipts_under_either_rule() {
        for earlier_rule in [false, true] {
            let mut dotted = receipt("r_dotted", "a", DOTTED, ALWAYS, T + 1);
            // Later than the holder's own answer: picking it for holder a's
            // identity would mean holders were mixed.
            let mut dotted_other = receipt("r_dotted_other_holder", "b", DOTTED, ALWAYS, T + 2);
            if earlier_rule {
                bound_earlier(&mut dotted, DOTTED, Some("example.com"));
                bound_earlier(&mut dotted_other, DOTTED, Some("example.com"));
            }
            let cards: HashMap<String, RaisedCard> = [
                card("p_a", "a", "https://example.com", &[SITE, ALWAYS]),
                card("p_b", "b", "https://shop.example.net", &[ALWAYS]),
                receipt("r_site_old", "a", "https://example.com", SITE, T),
                receipt("r_site_new", "a", "https://example.com", SITE, T + 5),
                receipt("r_domain_today", "a", "https://shop.example.com", ALWAYS, T),
                receipt(
                    "r_unrelated",
                    "a",
                    "https://other.example.org",
                    ALWAYS,
                    T + 9,
                ),
                dotted,
                dotted_other,
            ]
            .into_iter()
            .map(|card| (card.elicitation_id.clone(), card))
            .collect();

            let protected = WebsiteState::default().protected(&cards);
            let expected = if earlier_rule {
                ["r_site_new", "r_dotted"]
            } else {
                ["r_site_new", "r_domain_today"]
            };
            assert_eq!(
                protected,
                expected
                    .into_iter()
                    .map(String::from)
                    .collect::<HashSet<_>>(),
                "earlier_rule={earlier_rule}"
            );

            // The index, the per-card check used for retirement, and a full
            // scan agree on every identity involved.
            let receipts = Receipts::index(&cards);
            let mut identities: Vec<Identity> = cards
                .values()
                .filter(|card| applicable(card))
                .flat_map(|card| {
                    let intent = card.lifecycle.user_browser_grant.as_ref().unwrap();
                    alternatives(&card.subject, &card.grant_ids, intent).collect::<Vec<_>>()
                })
                .collect();
            for agent in ["a", "b"] {
                identities.extend([
                    identity(agent, Site::Domain("example.com".into())),
                    identity(agent, Site::Origin(DOTTED.into())),
                    identity(agent, Site::Domain("example.org".into())),
                    identity(agent, Site::AllPublic),
                ]);
            }
            assert_eq!(identities.len(), 3 + 8);
            for identity in &identities {
                let scan = cards
                    .values()
                    .filter(|card| receipt_proves(card, identity))
                    .max_by(|a, b| receipt_rank(a).cmp(&receipt_rank(b)));
                assert_eq!(
                    receipts.latest(identity).map(|card| &card.elicitation_id),
                    scan.map(|card| &card.elicitation_id),
                );
            }
            let dotted_domain = identity("a", Site::Domain("example.com".into()));
            assert_eq!(
                receipt_proves(&cards["r_dotted"], &dotted_domain),
                earlier_rule
            );
            assert_eq!(
                receipt_proves(
                    &cards["r_dotted"],
                    &identity("a", Site::Origin(DOTTED.into()))
                ),
                !earlier_rule
            );
            assert!(!receipt_proves(
                &cards["r_dotted_other_holder"],
                &dotted_domain
            ));
        }
    }
}
