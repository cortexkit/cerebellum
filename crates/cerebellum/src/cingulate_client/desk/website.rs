//! Order Your Chrome grants without using answer delivery time as a cursor.

use super::{
    lock, CardKind, CardState, ConsentDesk, RaisedCard, Record, SessionKey, UserBrowserGrant,
};
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::agent_grants::{
    AgentGrant, AgentGrants, BrowserTarget, ClassificationUpgrade, ClassificationUse, GrantDemand,
    GrantHolder, GrantSubject,
};
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use crate::management::BrowserGrantChoice;
use crate::permission_cards::website_subject::{
    answer_terms_under, WebsiteAnswerTerms, WebsiteGrantTerms,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

mod feed;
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
                && !crate::management::offered_browser_grant_choices(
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
        && !crate::management::offered_browser_grant_choices(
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

/// Whether a consumed answer is evidence about `identity`. A frozen named
/// Always answer whose bound scope no longer matches today's domain rule is
/// still evidence for the scope its card did bind, which the digest proves
/// for a candidate identity. Without that, a rule change would hide the
/// answer and let a stale request's absence proof count as a first insert.
/// A legacy card binds no scope, so it is only read under today's rule.
fn receipt_proves(card: &RaisedCard, identity: &Identity) -> bool {
    if receipt_identity(card).as_ref() == Some(identity) {
        return true;
    }
    let candidate = match &identity.subject {
        Site::Domain(domain) => Some(domain.clone()),
        Site::Origin(_) => None,
        Site::AllPublic => return false,
    };
    receipt_selection(card, &|_| candidate.clone())
        .is_some_and(|selection| selection.frozen && selection.identity == *identity)
}

/// The consumed answer that is the latest evidence about `identity`.
fn latest_receipt<'a>(
    cards: &'a HashMap<String, RaisedCard>,
    identity: &Identity,
) -> Option<&'a RaisedCard> {
    // New settlements retire the preceding intent for this identity. Older
    // registries may have more than one receipt. Prefer evidence without a
    // trustworthy time, which cannot admit an ordered insert.
    let rank = |card: &RaisedCard| {
        (
            card.lifecycle.settled_at_ms.is_none(),
            card.lifecycle.settled_at_ms,
            card.lifecycle.raised_at_ms,
            card.elicitation_id.clone(),
        )
    };
    cards
        .values()
        .filter(|card| receipt_proves(card, identity))
        .max_by_key(|card| rank(card))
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
        pending
            .iter()
            .filter_map(|identity| latest_receipt(cards, identity))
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
        for (identity, prior) in &observed.identities {
            unchanged &= exact_row(store, identity)? == prior.row
                && latest_receipt(&registry, identity).and_then(Receipt::of) == prior.receipt;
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
    let before = observation.and_then(|observation| {
        let prior = observation.identities.get(identity)?;
        (prior.row.as_ref() == row && prior.receipt.as_ref() == receipt)
            .then_some(observation.before_request.wall_ms)
    });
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
        // legacy receipt with no recorded answer time. It proves nothing for
        // a row that was already absent at that observation.
        && !(before.is_some() && row.is_some() && receipt.is_some_and(|receipt| receipt.answered_at.is_none()))
    {
        return Unproven;
    }
    if row.is_none()
        && observation
            .and_then(|observation| observation.identities.get(identity))
            .is_some_and(|prior| prior.row.is_some())
    {
        return Unproven;
    }
    let Some(row) = row else {
        // A feed proves which answer was earlier, not when a row was revoked.
        // With a consumed receipt and no row, only a new request that already
        // observed that absence can insert.
        return if receipt_before.is_some() && before.is_some_and(|before| before < answered_at) {
            Insert
        } else {
            Unproven
        };
    };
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
            card.clone()
        };
        if let Err(error) = self.save_with_website(&website) {
            if let Some(card) = lock(&self.registry)
                .get_mut(&expected.elicitation_id)
                .filter(|card| **card == updated)
            {
                card.lifecycle.user_browser_detached = expected.lifecycle.user_browser_detached;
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
        for identity in alternatives(subject, grant_ids, intent) {
            let row = exact_row(store, &identity)?;
            let receipt = latest_receipt(&registry, &identity).and_then(Receipt::of);
            identities.insert(identity, Observed { row, receipt });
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
        if !current.applied && !selection.always && observation.is_none() {
            // A restored offer is still drainable for an Always answer. Its
            // timed answer grants nothing. The drain closes it without saving
            // it as the previous approval for future cards to supersede.
            return Ok(false);
        }
        if answered_at.is_some_and(|at| at > now)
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
        let start = match answered_at {
            Some(at) => at,
            None if selection.always => now,
            None => match observation.map(|observed| observed.before_request.wall_ms) {
                Some(at) if at <= now => at,
                _ => return Ok(false),
            },
        };
        let expiry = if selection.always {
            None
        } else {
            start.checked_add(THIRTY_MINUTES_MS)
        };
        if !selection.always && expiry.is_none() {
            return Ok(false);
        }
        let deadline = if selection.always {
            None
        } else {
            observation.and_then(|observed| observed.before_request.deadline(&settled, start))
        };
        let previous = exact_row(store, &selection.identity)?;
        let mut registry = lock(&self.registry);
        if registry.get(&current.elicitation_id) != Some(&current) {
            return Ok(false);
        }
        let latest = latest_receipt(&registry, &selection.identity).and_then(Receipt::of);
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
            granted_at_ms: start,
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
        drop(registry);
        if let Err(error) = self.save_with_website(&website) {
            let mut registry = lock(&self.registry);
            registry.insert(current.elicitation_id.clone(), current);
            for earlier in retired {
                registry.insert(earlier.elicitation_id.clone(), earlier);
            }
            return Err(error);
        }
        let observed = website.registered.remove(&current.elicitation_id);
        let now = store.now_ms();
        if !selection.always && (deadline.is_none() || expiry.is_some_and(|expiry| expiry <= now)) {
            return Ok(false);
        }
        let result = if answered_at.is_none() {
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
        };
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
