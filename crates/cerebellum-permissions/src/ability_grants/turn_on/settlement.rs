use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::Arc,
    time::Duration,
};

use cerebellum_ability::{page::ScopeChoice, scope::MAX_BOUND_IDS, Token};
use serde_json::{json, Value};

use super::{AbilityVersion, FiledTurnOn, Offer};
#[cfg(test)]
use crate::ability_catalog::reconcile::resolve::Lookup;
use crate::ability_catalog::reconcile::{
    builtin,
    resolve::{read_installed, ReadOffers},
    Reconciler, SelectionError,
};
use crate::ability_grants::{
    card_picks::{OfferedPicks, PickError, Target},
    mail_limit::AdmittedCall,
    AbilityGrants, CommittedChange, GrantRow, GuardRefusal, NamedResolution, Picks, StoreError,
};
use crate::cingulate_client::{
    desk::{
        AbilityAnswers, ApplyFailed, ConsentDesk, DeskSession, DrainReport, Ending, InCall, LetGo,
        RaisedCard,
    },
    live_call::{LiveCall, SessionKey},
    route::BoxFuture,
    wire::{CardState, Record},
};
use crate::consent_drain::ConsentDrain;

#[cfg(test)]
mod mail_layers_tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Settlement {
    Saved,
    Declined,
    NoPicks,
    NotOffered,
    TooManyPicks,
    /// An option that must be the only pick in its section was picked with others.
    ExclusiveConflict,
    AbilityChanged,
    Ineligible(&'static str),
    StoreUnavailable,
}

impl Settlement {
    pub fn reason(self) -> Option<&'static str> {
        Some(match self {
            Self::Saved | Self::Declined => return None,
            Self::NoPicks => "no_picks",
            Self::NotOffered => "not_offered",
            Self::TooManyPicks => "too_many_picks",
            Self::ExclusiveConflict => "exclusive_conflict",
            Self::AbilityChanged => "ability_changed",
            Self::Ineligible(code) => code,
            Self::StoreUnavailable => "store_unavailable",
        })
    }
}

/// A checked selection in the card or settings-page option-id namespace.
/// Reject repeated ids rather than counting them as additional authority.
pub fn map_picks(
    offer: &OfferedPicks,
    selections: &BTreeMap<String, Vec<String>>,
) -> Result<Picks, Settlement> {
    let mut picks = Picks {
        mail_address: None,
        apps: Vec::new(),
        sites: Vec::new(),
        stores: BTreeMap::new(),
    };
    // A settings request may omit optional sections, but not a section that
    // requires every command. A row records the whole current command reach.
    if offer
        .card_picks
        .sections
        .iter()
        .any(|section| section.min > 0 && !selections.contains_key(section.key))
    {
        return Err(Settlement::NotOffered);
    }
    let mut any = false;
    for (key, ids) in selections {
        let section = offer
            .card_picks
            .sections
            .iter()
            .find(|section| section.key == key)
            .ok_or(Settlement::NotOffered)?;
        // Check the binding limit below, after removing covered mailboxes.
        if !(section.min..=section.options.len()).contains(&ids.len()) {
            return Err(Settlement::NotOffered);
        }
        let mut seen = BTreeSet::new();
        for id in ids {
            if !seen.insert(id.as_str()) {
                return Err(Settlement::NotOffered);
            }
        }
        if ids.len() > 1
            && ids.iter().any(|id| section.exclusive.contains(id))
            && ids.iter().all(|id| offer.target(key, id).is_some())
        {
            return Err(Settlement::ExclusiveConflict);
        }
        for id in ids {
            let target = offer.target(key, id).ok_or(Settlement::NotOffered)?;
            if offer
                .covered_by(key, id)
                .is_some_and(|parent| seen.contains(parent))
            {
                continue;
            }
            any = true;
            match target {
                Target::App(title) => picks.apps.push(title.clone()),
                Target::Site(origin) => picks.sites.push(origin.clone()),
                Target::AppCommand(_) => {}
                Target::Store { token, id } => {
                    let ids = picks.stores.entry(token.as_str().into()).or_default();
                    ids.push(id.clone());
                    if ids.len() > MAX_BOUND_IDS {
                        return Err(Settlement::TooManyPicks);
                    }
                }
            }
        }
    }
    if !any {
        return Err(Settlement::NoPicks);
    }
    Ok(picks)
}

fn answer_picks(offer: &OfferedPicks, record: &Record) -> Result<Picks, Settlement> {
    if record.raw["presence"] != "verified" || record.raw["picks_digest"] != offer.picks_digest {
        return Err(Settlement::NotOffered);
    }
    let selections: BTreeMap<String, Vec<String>> = serde_json::from_value(
        record
            .raw
            .get("selections")
            .ok_or(Settlement::NoPicks)?
            .clone(),
    )
    .map_err(|_| Settlement::NotOffered)?;
    if selections.is_empty() {
        return Err(Settlement::NoPicks);
    }
    if selections.len() != offer.card_picks.sections.len() {
        return Err(Settlement::NotOffered);
    }
    map_picks(offer, &selections)
}

pub trait FreshChoices: Sync {
    fn list(&self, token: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>>;
}

#[derive(Clone, Copy)]
pub enum OfferLookup<'a> {
    Live(ReadOffers<'a>),
    #[cfg(test)]
    Fixture(&'a (dyn Fn(&str) -> Lookup<AbilityVersion, ()> + Sync)),
}

/// The package is looked up again while the grant-store lock is held.
pub struct TurnOnSettlement<'a> {
    pub grants: &'a AbilityGrants,
    pub resolve: OfferLookup<'a>,
    pub choices: &'a dyn FreshChoices,
    pub publish: &'a (dyn Fn(CommittedChange) + Sync),
    pub catalog: Option<&'a Reconciler>,
}

#[derive(Debug)]
pub enum CallAnswer {
    Covered {
        row: Box<GrantRow>,
        stamp: crate::ability_grants::Stamp,
    },
    Denied(Option<Settlement>),
    Store(StoreError),
    Desk(InCall),
    Mail(Value),
}

impl CallAnswer {
    pub fn denial_reply(&self) -> Option<Value> {
        if let Self::Mail(reply) = self {
            return Some(reply.clone());
        }
        let Self::Denied(reason) = self else {
            return None;
        };
        let mut reply = json!({"outcome": "consent_denied", "grant": "ability"});
        if let Some(reason) = reason.and_then(Settlement::reason) {
            reply["detail"] = json!({"reason": reason});
        }
        Some(reply)
    }
}

enum Prepare {
    Validate(Arc<OfferedPicks>),
    Finished(Settlement),
}

#[derive(Debug)]
enum SettleError {
    Store(StoreError),
    Stopped,
    Deferred(GuardRefusal),
}

impl From<StoreError> for SettleError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl TurnOnSettlement<'_> {
    pub async fn drain_for_mail_lookup(
        &self,
        (drain, desk, live): (&ConsentDrain, &ConsentDesk, &LiveCall),
        calls: Option<&dyn crate::cingulate_client::desk::CardRecords>,
        store: &Arc<AbilityGrants>,
        ability: Option<&str>,
        cutoff: tokio::time::Instant,
    ) -> Result<DrainReport, Ending> {
        let agent = live.agent_id();
        let eligible = self.grants.lock().is_ok_and(|mut state| {
            state.offers.prune();
            state.offers.0.values().any(|offer| {
                !offer.provisional
                    && offer.settled.is_none()
                    && !offer.retired()
                    && &offer.filing.session == live.session()
                    && Some(offer.filing.pair.agent_id.as_str()) == agent
                    && Some(offer.filing.pair.ability.as_str()) == ability
                    && offer.filing.mail.is_some()
                    && !self.stale(&state, offer)
            })
        });
        let mail = if eligible {
            store
                .admit_mail(agent.expect("matching offer owner"), cutoff)
                .await
                .ok()
        } else {
            None
        };
        let adapter = DrainAnswers {
            settlement: self,
            ability,
            mail: mail.as_deref(),
        };
        drain
            .run_with_ability(desk, live, calls, Some(&adapter))
            .await
    }

    /// Drain from the raising session before an attended call looks up its
    /// grant. Other calls use the ordinary drain without an ability adapter.
    #[cfg(test)]
    pub async fn drain_before_lookup(
        &self,
        drain: &ConsentDrain,
        desk: &ConsentDesk,
        live: &LiveCall,
        calls: Option<&dyn crate::cingulate_client::desk::CardRecords>,
    ) -> Result<DrainReport, Ending> {
        drain.run_with_ability(desk, live, calls, Some(self)).await
    }

    /// Wait for the checked answer without scheduling any late execution of
    /// the operation. Only the original held call can continue under a row.
    pub async fn await_filed(
        &self,
        session: &mut DeskSession<'_>,
        filing: &FiledTurnOn,
        park: Duration,
        cancelled: impl Future<Output = LetGo>,
    ) -> CallAnswer {
        let id = filing.ask_id();
        let (ending, record) = session.park_recording(id, park, cancelled).await;
        self.finish_filed(session, filing, ending, record, None)
            .await
    }

    pub async fn await_mail_filed(
        &self,
        session: &mut DeskSession<'_>,
        filing: &FiledTurnOn,
        park: Duration,
        cancelled: impl Future<Output = LetGo>,
        store: &Arc<AbilityGrants>,
        mail: &Arc<AdmittedCall>,
    ) -> CallAnswer {
        let mut refused = None;
        let id = filing.ask_id();
        let cancelled = async {
            tokio::select! {
                biased;
                reason = store.wait_for_mail_review_end(mail) => {
                    refused = Some(reason);
                    self.retire_filed_offer(id);
                    LetGo::MailEnded
                },
                cancelled = cancelled => cancelled,
            }
        };
        let (ending, record) = session.park_recording(id, park, cancelled).await;
        if let Some(reason) = refused {
            return CallAnswer::Mail(mail_reply(reason));
        }
        if matches!(ending, InCall::Settled(Ending::Granted { .. })) {
            if let Err(reason) = store.prepare_mail_review(mail, true).await {
                // An unchanged established offer can wait for a later attended call.
                if self
                    .grants
                    .lock()
                    .is_ok_and(|state| state.mail.still_same_call(mail.permit()).is_err())
                {
                    self.retire_filed_offer(id);
                }
                return CallAnswer::Mail(mail_reply(reason));
            }
        }
        let settlement = session.settlement_lock();
        let _settling = if matches!(
            ending,
            InCall::Settled(Ending::Granted { .. } | Ending::Declined { .. })
        ) {
            Some(settlement.lock().await)
        } else {
            None
        };
        let answer = self
            .finish_filed(session, filing, ending, record, Some(mail))
            .await;
        if matches!(answer, CallAnswer::Denied(Some(Settlement::AbilityChanged))) {
            if let Some(reason) = store
                .lock()
                .ok()
                .and_then(|state| state.mail.still_same_call(mail.permit()).err())
            {
                return CallAnswer::Mail(mail_reply(reason));
            }
        }
        answer
    }

    fn retire_filed_offer(&self, id: &str) {
        if let Ok(mut state) = self.grants.lock() {
            if let Some(offer) = state
                .offers
                .0
                .get_mut(id)
                .filter(|offer| offer.settled.is_none())
            {
                if let Some(ending) = &offer.ending {
                    ending.retire();
                }
                offer.finish(Settlement::AbilityChanged);
            }
        }
    }

    async fn finish_filed(
        &self,
        session: &mut DeskSession<'_>,
        filing: &FiledTurnOn,
        ending: InCall,
        record: Option<Record>,
        mail: Option<&AdmittedCall>,
    ) -> CallAnswer {
        let id = filing.ask_id();
        if record
            .as_ref()
            .is_some_and(|record| record.elicitation_id != id)
        {
            return CallAnswer::Desk(InCall::Settled(Ending::DeliveryFailed));
        }
        match ending {
            InCall::Settled(Ending::Granted { .. }) => {
                let Some(record) = record else {
                    return CallAnswer::Desk(InCall::Settled(Ending::DeliveryFailed));
                };
                let result = match self
                    .settle(
                        session,
                        id,
                        Some(record),
                        Some(&filing.version.ability),
                        mail,
                    )
                    .await
                {
                    Ok(result) => result,
                    Err(SettleError::Store(error)) => return CallAnswer::Store(error),
                    Err(SettleError::Stopped) => return CallAnswer::Desk(InCall::Cancelled),
                    Err(SettleError::Deferred(reason)) => {
                        return CallAnswer::Mail(mail_reply(reason))
                    }
                };
                session
                    .record_ability_answer(id, Some(result == Settlement::Saved))
                    .await;
                self.lookup_after_allow(session, filing, result)
            }
            InCall::Settled(Ending::Declined { .. }) => {
                if let Err(error) = self.settled_without_allow(id, session.session_key()) {
                    return CallAnswer::Store(error);
                }
                session.record_ability_answer(id, None).await;
                CallAnswer::Denied(None)
            }
            other => CallAnswer::Desk(other),
        }
    }

    fn lookup_after_allow(
        &self,
        session: &DeskSession<'_>,
        filing: &FiledTurnOn,
        result: Settlement,
    ) -> CallAnswer {
        if !session.is_held() {
            return CallAnswer::Desk(InCall::Cancelled);
        }
        let Some(agent) = session.agent_id() else {
            return CallAnswer::Desk(InCall::Settled(Ending::NoCard(
                crate::cingulate_client::desk::NoCard::NoAgentSession,
            )));
        };
        let name = &filing.version.ability;
        #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
        if result == Settlement::StoreUnavailable && self.grants.organizer_ability(name).is_some() {
            return CallAnswer::Denied(Some(result));
        }
        if let Some(identity) = &filing.identity {
            if result != Settlement::Saved {
                return CallAnswer::Denied(Some(result));
            }
            let Some(catalog) = self.catalog else {
                return CallAnswer::Denied(Some(Settlement::AbilityChanged));
            };
            let snapshot = (|| {
                let commit = catalog.serving()?;
                if matches!(self.resolve, OfferLookup::Live(_)) {
                    self.grants.named_catalog(name, Some(&commit))?;
                }
                if catalog.verify_offer(identity).is_err() {
                    return Ok(None);
                }
                let grant = self.grants.snapshot(agent, name)?;
                Ok(grant
                    .row
                    .filter(|row| row.covers(&filing.version.reach, filing.version.acts))
                    .map(|row| CallAnswer::Covered {
                        row: Box::new(row),
                        stamp: grant.stamp,
                    }))
            })();
            return match snapshot {
                Ok(Some(answer)) => answer,
                Ok(None) => CallAnswer::Denied(Some(Settlement::AbilityChanged)),
                Err(error) => CallAnswer::Store(error),
            };
        }
        let catalog = self.catalog.filter(|_| !builtin(name));
        let commit = match catalog.map(Reconciler::serving).transpose() {
            Ok(guard) => guard,
            Err(error) => return CallAnswer::Store(error),
        };
        if catalog.is_some_and(|catalog| catalog.installed(name)) {
            return CallAnswer::Denied(Some(Settlement::AbilityChanged));
        }
        let resolved = match self.resolve {
            OfferLookup::Live(offers) => self
                .grants
                .resolve_named_read(agent, name, commit.as_ref(), offers, self.publish)
                .map(|result| match result {
                    NamedResolution::Resolved { ability, grant } => NamedResolution::Resolved {
                        ability: AbilityVersion::from_package(ability.package()),
                        grant,
                    },
                    NamedResolution::Missing(missing) => NamedResolution::Missing(missing),
                    NamedResolution::Invalid(_) => NamedResolution::Invalid(()),
                }),
            #[cfg(test)]
            OfferLookup::Fixture(resolve) => self.grants.resolve_named(
                agent,
                name,
                || resolve(name),
                |_| BTreeSet::new(),
                self.publish,
            ),
        };
        match resolved {
            Ok(NamedResolution::Resolved { ability, grant }) => {
                if let Some(row) = grant
                    .row
                    .filter(|row| row.covers(&ability.reach, ability.acts))
                {
                    return CallAnswer::Covered {
                        row: Box::new(row),
                        stamp: grant.stamp,
                    };
                }
            }
            Err(error) => return CallAnswer::Store(error),
            _ => {}
        }
        CallAnswer::Denied(Some(if result == Settlement::Saved {
            Settlement::AbilityChanged
        } else {
            result
        }))
    }

    fn prepare(
        &self,
        id: &str,
        session: &DeskSession<'_>,
        ability: Option<&str>,
        mail: Option<&AdmittedCall>,
    ) -> Result<Prepare, SettleError> {
        let mut state = self.grants.lock()?;
        state.offers.prune();
        let Some(offer) = state
            .offers
            .0
            .get(id)
            .filter(|offer| &offer.filing.session == session.session_key())
        else {
            return Ok(Prepare::Finished(Settlement::AbilityChanged));
        };
        self.check_allow_owner(offer, session)?;
        if offer.provisional {
            return Err(SettleError::Deferred(
                state.mail.refusal(&offer.filing.pair.agent_id),
            ));
        }
        if let Some(result) = offer.settled {
            return Ok(Prepare::Finished(result));
        }
        let stale = self.stale(&state, offer);
        if !stale {
            self.check_allow(&state, offer, ability.as_deref(), mail)?;
        }
        if !(stale && offer.filing.mail.is_some()) && !builtin(&offer.filing.pair.ability) {
            if let Some(catalog) = self.catalog {
                catalog.check_serving()?;
            }
        }
        if stale {
            state
                .offers
                .0
                .get_mut(id)
                .expect("looked up under lock")
                .finish(Settlement::AbilityChanged);
            return Ok(Prepare::Finished(Settlement::AbilityChanged));
        }
        Ok(Prepare::Validate(offer.filing.offered.clone()))
    }

    fn stale(&self, state: &crate::ability_grants::ProcessState, offer: &Offer) -> bool {
        let filing = &offer.filing;
        filing.machine != self.grants.machine_uuid
            || state.stamp(&filing.pair) != filing.stamp
            || offer.retired()
            || filing
                .mail
                .as_ref()
                .is_some_and(|permit| state.mail.still_same_call(permit).is_err())
    }

    fn check_allow_owner(
        &self,
        offer: &Offer,
        session: &DeskSession<'_>,
    ) -> Result<(), SettleError> {
        if offer.filing.mail.is_some() && session.agent_id() != Some(&offer.filing.pair.agent_id) {
            return Err(SettleError::Deferred(GuardRefusal::MailLimitUnknown {
                retryable: true,
            }));
        }
        Ok(())
    }

    fn check_allow(
        &self,
        state: &crate::ability_grants::ProcessState,
        offer: &Offer,
        ability: Option<&str>,
        mail: Option<&AdmittedCall>,
    ) -> Result<(), SettleError> {
        if offer.filing.mail.is_some() {
            let pair = &offer.filing.pair;
            let mail = mail
                .filter(|mail| {
                    mail.owner() == pair.agent_id
                        && ability == Some(&pair.ability)
                        && tokio::time::Instant::now() < mail.cutoff
                })
                .ok_or_else(|| SettleError::Deferred(state.mail.refusal(&pair.agent_id)))?;
            mail.check(&state.mail).map_err(SettleError::Deferred)?;
        }
        Ok(())
    }

    fn settled_without_allow(&self, id: &str, session: &SessionKey) -> Result<(), StoreError> {
        let mut state = self.grants.lock()?;
        state.offers.prune();
        if let Some(offer) = state
            .offers
            .0
            .get_mut(id)
            .filter(|offer| &offer.filing.session == session && offer.settled.is_none())
        {
            if !builtin(&offer.filing.pair.ability) {
                if let Some(catalog) = self.catalog {
                    catalog.check_serving()?;
                }
            }
            offer.finish(Settlement::Declined);
        }
        Ok(())
    }

    async fn settle(
        &self,
        session: &mut DeskSession<'_>,
        id: &str,
        record: Option<Record>,
        ability: Option<&str>,
        mail: Option<&AdmittedCall>,
    ) -> Result<Settlement, SettleError> {
        if !session.is_held() {
            return Err(SettleError::Stopped);
        }
        let mapping = match self.prepare(id, session, ability, mail)? {
            Prepare::Finished(result) => return Ok(result),
            Prepare::Validate(mapping) => mapping,
        };
        let record = match record {
            Some(record) => record,
            // The desk's answers feed identifies the settled card. Read its
            // picks through the raising session's route only if still needed.
            None => session.get(id).await.map_err(|_| SettleError::Stopped)?,
        };
        if record.elicitation_id != id
            || record.state != CardState::Answered
            || record.answered_choice_id.as_deref() != Some("allow")
        {
            return Err(SettleError::Stopped);
        }
        let picks = match answer_picks(&mapping, &record) {
            Ok(picks) => self.fresh_picks(picks).await?,
            Err(reason) => Err(reason),
        };
        let (result, change) = self.commit(session, id, &mapping, picks, (ability, mail))?;
        if let Some(change) = change {
            (self.publish)(change);
        }
        Ok(result)
    }

    async fn fresh_picks(&self, picks: Picks) -> Result<Result<Picks, Settlement>, SettleError> {
        for (name, ids) in &picks.stores {
            let token = Token::parse(name).expect("mapped from a token");
            let choices = match self.choices.list(token).await {
                Ok(choices) => choices,
                Err(PickError::Stopped) => return Err(SettleError::Stopped),
                Err(_) => return Ok(Err(Settlement::StoreUnavailable)),
            };
            let listed: BTreeSet<_> = choices.iter().map(|choice| &choice.id).collect();
            if !ids.iter().all(|id| listed.contains(id)) {
                return Ok(Err(Settlement::NotOffered));
            }
        }
        Ok(Ok(picks))
    }

    fn commit(
        &self,
        session: &DeskSession<'_>,
        id: &str,
        mapping: &Arc<OfferedPicks>,
        picks: Result<Picks, Settlement>,
        (ability, mail): (Option<&str>, Option<&AdmittedCall>),
    ) -> Result<(Settlement, Option<CommittedChange>), SettleError> {
        // First identify which store owns the offer; never take the commit lock
        // while holding the grant-store lock. Recheck the offer under both locks.
        let offered_ability = self
            .grants
            .lock()?
            .offers
            .0
            .get(id)
            .filter(|offer| {
                &offer.filing.session == session.session_key()
                    && Arc::ptr_eq(&offer.filing.offered, mapping)
            })
            .map(|offer| offer.filing.pair.ability.clone());
        let is_catalog = offered_ability
            .as_deref()
            .is_some_and(|name| !builtin(name));
        let catalog = self.catalog.filter(|_| is_catalog);
        let commit = catalog.map(Reconciler::serving).transpose()?;
        #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
        let organizer = offered_ability
            .as_deref()
            .and_then(|name| self.grants.organizer_ability(name));
        #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
        let mut changes = organizer.filter(|_| picks.is_ok()).and_then(|_| {
            self.grants
                .organizer_changes
                .as_ref()?
                .load(|| session.is_held())
                .ok()
        });
        let mut state = self.grants.lock()?;
        state.offers.prune();
        if !session.is_held() {
            return Err(SettleError::Stopped);
        }
        let Some(offer) = state.offers.0.get(id).filter(|offer| {
            &offer.filing.session == session.session_key()
                && Arc::ptr_eq(&offer.filing.offered, mapping)
        }) else {
            return Ok((Settlement::AbilityChanged, None));
        };
        if let Some(result) = offer.settled {
            return Ok((result, None));
        }
        self.check_allow_owner(offer, session)?;
        if !self.stale(&state, offer) {
            self.check_allow(&state, offer, ability, mail)?;
        }
        let filing = &offer.filing;
        let identity = filing.identity.clone();
        let (result, change) = if self.stale(&state, offer) {
            (Settlement::AbilityChanged, None)
        } else if let Err(reason) = picks {
            (reason, None)
        } else {
            let version = &filing.version;
            let eligibility = if let Some(identity) = &identity {
                if matches!(self.resolve, OfferLookup::Live(_)) {
                    self.grants
                        .named_catalog(&filing.pair.ability, commit.as_ref())?;
                }
                catalog
                    .ok_or(SelectionError::Changed)
                    .and_then(|catalog| catalog.verify_offer(identity))
            } else if catalog.is_some_and(|catalog| catalog.installed(&filing.pair.ability)) {
                Err(SelectionError::Changed)
            } else {
                self.current_version(&filing.pair.ability, commit.as_ref())?
                    .filter(|current| {
                        current.ability == version.ability
                            && current.reach_digest == version.reach_digest
                            && current.acts == version.acts
                    })
                    .map(|_| ())
                    .ok_or(SelectionError::Changed)
            };
            if let Err(error) = eligibility {
                (
                    match error {
                        SelectionError::Changed => Settlement::AbilityChanged,
                        SelectionError::Checking => Settlement::Ineligible("unavailable"),
                        SelectionError::Ineligible(code) => Settlement::Ineligible(code),
                    },
                    None,
                )
            } else {
                let stamp = filing.stamp;
                let row = GrantRow {
                    agent_id: filing.pair.agent_id.clone(),
                    ability: filing.pair.ability.clone(),
                    reach: version.reach.clone(),
                    reach_digest: version.reach_digest.clone(),
                    acts_allowed: version.acts,
                    picks: picks.expect("validated picks"),
                    granted_at_ms: crate::wall_clock_ms(),
                    machine_uuid: None,
                };
                #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
                let agent_id = row.agent_id.clone();
                let commit = || {
                    if !session.is_held() {
                        return Err(SettleError::Stopped);
                    }
                    self.grants
                        .compare_and_write_checked(
                            &mut state,
                            row,
                            stamp,
                            crate::ability_grants::GrantMailProof::TurnOn(mail),
                        )?
                        .map_err(SettleError::Deferred)
                };
                #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
                let committed = if let Some(ability) = organizer {
                    // This card doesn't tell the person that changes would
                    // be turned off for every Fonso. Refuse rather than empty
                    // the store if just this pair cannot be removed.
                    // This also refuses changes started under the old grant.
                    // One already handed over isn't waited for: this answer
                    // confirms the new access, not that changes are off.
                    changes
                        .as_mut()
                        .and_then(|store| {
                            store
                                .replace_grants(&[(&agent_id, ability)], || {}, commit)
                                .ok()
                        })
                        .transpose()?
                } else {
                    Some(commit()?)
                };
                #[cfg(not(any(test, permission_fixtures, organizer_changes_reviewed)))]
                let committed = Some(commit()?);
                match committed {
                    Some(Some(change)) => (Settlement::Saved, Some(change)),
                    Some(None) => (Settlement::AbilityChanged, None),
                    None if !session.is_held() => return Err(SettleError::Stopped),
                    None => (Settlement::StoreUnavailable, None),
                }
            }
        };
        state
            .offers
            .0
            .get_mut(id)
            .expect("looked up under lock")
            .finish(result);
        drop(state);
        #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
        drop(changes);
        if let (Some(catalog), Some(identity), Some(change)) = (catalog, &identity, &change) {
            // The row is saved, so a failed marker write must not be reported as unsaved.
            let _ = catalog.granted(&change.agent_id, identity);
            (self.publish)(change.clone());
            Ok((result, None))
        } else {
            Ok((result, change))
        }
    }

    fn current_version(
        &self,
        name: &str,
        serving: Option<&crate::ability_catalog::reconcile::Serving<'_>>,
    ) -> Result<Option<AbilityVersion>, StoreError> {
        match self.resolve {
            OfferLookup::Live(offers) => {
                let catalog = self.grants.named_catalog(name, serving)?;
                Ok(
                    read_installed(catalog, offers, name, self.grants._production.is_none())
                        .available()
                        .map(|ability| AbilityVersion::from_package(ability.package())),
                )
            }
            #[cfg(test)]
            OfferLookup::Fixture(resolve) => Ok(resolve(name).available()),
        }
    }
}

fn mail_reply(reason: GuardRefusal) -> Value {
    let mut reply = json!({"outcome": reason.code()});
    if matches!(reason, GuardRefusal::MailLimitUnknown { retryable: true }) {
        reply["retryable"] = json!(true);
    }
    reply
}

struct DrainAnswers<'a, 'services> {
    settlement: &'a TurnOnSettlement<'services>,
    ability: Option<&'a str>,
    mail: Option<&'a AdmittedCall>,
}

impl AbilityAnswers for DrainAnswers<'_, '_> {
    fn allow<'a>(
        &'a self,
        session: &'a mut DeskSession<'_>,
        card: &'a RaisedCard,
    ) -> BoxFuture<'a, Result<Option<bool>, ApplyFailed>> {
        Box::pin(async move {
            let result = self
                .settlement
                .settle(session, &card.elicitation_id, None, self.ability, self.mail)
                .await;
            match result {
                Ok(result) => Ok(Some(result == Settlement::Saved)),
                Err(SettleError::Deferred(_)) => Ok(None),
                Err(SettleError::Store(error)) => Err(ApplyFailed(error.code().into())),
                Err(SettleError::Stopped) => {
                    Err(ApplyFailed("no live checked answer could be read".into()))
                }
            }
        })
    }

    fn provisional(&self, card: &RaisedCard) -> bool {
        self.settlement.grants.lock().is_ok_and(|state| {
            state
                .offers
                .0
                .get(&card.elicitation_id)
                .is_some_and(|offer| offer.provisional)
        })
    }

    fn non_allow(&self, card: &RaisedCard) -> Result<(), ApplyFailed> {
        self.settlement.non_allow(card)
    }

    fn acknowledged(&self, id: &str) {
        self.settlement.acknowledged(id);
    }
}

impl AbilityAnswers for TurnOnSettlement<'_> {
    fn allow<'a>(
        &'a self,
        session: &'a mut DeskSession<'_>,
        card: &'a RaisedCard,
    ) -> BoxFuture<'a, Result<Option<bool>, ApplyFailed>> {
        Box::pin(async move {
            DrainAnswers {
                settlement: self,
                ability: None,
                mail: None,
            }
            .allow(session, card)
            .await
        })
    }

    fn non_allow(&self, card: &RaisedCard) -> Result<(), ApplyFailed> {
        self.settled_without_allow(&card.elicitation_id, &card.session)
            .map_err(|error| ApplyFailed(error.code().into()))
    }

    fn acknowledged(&self, id: &str) {
        if let Ok(mut state) = self.grants.lock() {
            state.offers.0.remove(id);
        }
    }
}
