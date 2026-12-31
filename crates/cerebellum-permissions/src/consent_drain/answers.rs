//! Apply the answers to approval cards that come after the call that asked.
//!
//! [`own_cards`] reads the answers to all of this module's cards as soon as they
//! are there, if Approvals offers that. With an older Approvals each session's
//! calls read the answers to that session's own cards, as below.
//!
//! Each flow owns its pending records and elects the caller that stores the
//! effect. The drain shares that election through a per-kind adapter, rather
//! than keeping a second pending map that could let two callers act.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::CardRecords;
use crate::cingulate_client::desk::{
    AbilityAnswers, Apply, ApplyFailed, ConsentDesk, DeskSession, DrainReport, Enclosures, Ending,
    RaisedCard,
};
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::BoxFuture;
use crate::cingulate_client::wire::Record;
use crate::fleet_permissions::Enclosed;

mod own_cards;

/// An elected settlement, whose completion cannot be announced until the desk
/// has finished recording any single-use approval and its applied mark.
pub struct AppliedSettlement {
    pub effect: Apply,
    pub completion: Option<Arc<tokio::sync::watch::Sender<bool>>>,
}

/// A flow's pending-record lookup and settlement election.
///
/// `apply` removes the pending record under the flow's lock, releases that lock,
/// and stores the effect before returning. Only the elected caller returns the
/// record's completion sender; losers leave it to the winner to fire. Holders
/// subscribe to that same watch before awaiting Cingulate. `has_pending` must
/// include a settlement still being stored by a holder; `apply` returns
/// `ApplyFailed` in that case, so the drain cannot ack before the holder's write.
pub trait ConsentEffects: Send + Sync {
    fn has_pending(&self, card: &RaisedCard) -> bool;

    /// Put the record of a card together again from what was saved with it, after a
    /// restart for example. Returns whether there is one now. Without one no answer to
    /// the card can count, and the card is taken back.
    fn restore(&self, _card: &RaisedCard) -> bool {
        false
    }
    #[cfg(windows)]
    fn check_remote_pending(&self, _card: &RaisedCard) -> bool {
        false
    }
    #[cfg(windows)]
    fn discard_pending(&self, _card: &RaisedCard) {}
    fn apply(
        &self,
        card: &RaisedCard,
        record: &Record,
        ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed>;
    /// Take in a signed permission that came with the answer and write down in the
    /// record what became of it. Called before [`Self::apply`], also when no pending
    /// record is left. `waits` says whether a call still waits for this answer.
    fn take_in<'a>(
        &'a self,
        _card: &'a RaisedCard,
        _record: &'a mut Record,
        _waits: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// The signed permissions of one pass over the answers feed.
struct Pass<'a> {
    effects: &'a HashMap<CardKind, Arc<dyn ConsentEffects>>,
    desk: &'a ConsentDesk,
    calls: Option<&'a dyn CardRecords>,
}

impl Enclosures for Pass<'_> {
    fn take_in<'a>(&'a self, card: &'a RaisedCard, record: &'a mut Record) -> BoxFuture<'a, ()> {
        let id = &card.elicitation_id;
        let waits =
            self.desk.waited_on(id) || self.calls.is_some_and(|calls| calls.holds_consent(id));
        match self.effects.get(&card.kind) {
            Some(adapter) => adapter.take_in(card, record, waits),
            None => Box::pin(async {}),
        }
    }
}

/// Late login answers need no memory-only pending record: the desk saves the
/// approval with the card's subject so a call with the same arguments can take it once.
struct SingleUseEffects;

impl ConsentEffects for SingleUseEffects {
    fn has_pending(&self, _card: &RaisedCard) -> bool {
        true
    }

    fn apply(
        &self,
        _card: &RaisedCard,
        _record: &Record,
        _ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed> {
        Ok(AppliedSettlement {
            effect: Apply::Applied,
            completion: None,
        })
    }
}

/// Shared by every route and clone of a plane. The desk serializes drains with
/// consent creation so an answer cannot overtake a held call's custody write.
pub struct ConsentDrain {
    effects: Mutex<HashMap<CardKind, Arc<dyn ConsentEffects>>>,
    own: own_cards::Reader,
    pub history: crate::removal_reports::Reports,
}

impl Default for ConsentDrain {
    fn default() -> Self {
        let login: Arc<dyn ConsentEffects> = Arc::new(SingleUseEffects);
        Self {
            effects: Mutex::new(HashMap::from([
                (CardKind::LoginImport, Arc::clone(&login)),
                (CardKind::LoginCapture, login),
            ])),
            own: own_cards::Reader::default(),
            history: Default::default(),
        }
    }
}

impl ConsentDrain {
    pub fn production() -> Self {
        Self {
            history: crate::removal_reports::Reports::production(),
            ..Self::default()
        }
    }

    /// Register the flow's adapter before it can raise cards of this kind.
    /// Unregistered kinds are left unapplied and unacknowledged, so a flow wired
    /// later can still receive their answers.
    pub fn register(&self, kind: CardKind, effects: Arc<dyn ConsentEffects>) {
        self.effects.lock().unwrap().insert(kind, effects);
    }

    /// Sweep lost memory-only records before reading the feed, then apply and
    /// acknowledge answers. The session lock covers the entire pass, including
    /// the registry check, so a waiting call opens no second route after a winner.
    pub async fn run(&self, desk: &ConsentDesk, live: &LiveCall) -> Result<DrainReport, Ending> {
        self.run_recording(desk, live, None).await
    }

    pub async fn run_recording(
        &self,
        desk: &ConsentDesk,
        live: &LiveCall,
        calls: Option<&dyn CardRecords>,
    ) -> Result<DrainReport, Ending> {
        self.run_with_ability(desk, live, calls, None).await
    }

    pub async fn run_with_ability(
        &self,
        desk: &ConsentDesk,
        live: &LiveCall,
        calls: Option<&dyn CardRecords>,
        ability: Option<&dyn AbilityAnswers>,
    ) -> Result<DrainReport, Ending> {
        self.history.look();
        if desk.reads_own_cards() && has_work(desk, live, calls, ability.is_some()) {
            // Approvals can have gone back a version. Then this session reads for
            // itself, below.
            if let Some(report) = Box::pin(self.run_own(desk, Some(live), calls, ability)).await? {
                return Ok(report);
            }
        }
        let lock = desk.settlement_lock(live.session());
        let pass = lock.lock().await;
        // An empty in-memory list does not mean there are no answers if the
        // file couldn't be read on startup.
        desk.require_registry()
            .map_err(|error| Ending::of_refusal(&error))?;
        let mut cards = desk.unapplied_for(live);
        if ability.is_none() {
            cards.retain(|card| {
                card.kind != CardKind::AbilityTurnOn || desk.is_lost_to_a_call(card)
            });
        }
        if !has_work(desk, live, calls, ability.is_some()) {
            return Ok(DrainReport::default());
        }
        let owed = owes_look(desk, live, calls, ability.is_some());
        let effects = self.effects.lock().unwrap().clone();
        let mut session = desk
            .session(live)
            .await
            .map_err(|error| Ending::of_refusal(&error))?;
        if desk.reads_own_cards() {
            // The route just said that the module may read for all sessions. From
            // here on only that reader does.
            drop(session);
            drop(pass);
            let report = Box::pin(self.run_own(desk, Some(live), calls, ability)).await?;
            return Ok(report.unwrap_or_default());
        }
        if cards.is_empty() && !owed {
            return Ok(DrainReport::default());
        }
        // Cards whose answer can still have an effect; the others are withdrawn
        // here, or were already settled.
        let mut answerable = Vec::new();
        let mut failed_withdrawals = Vec::new();
        for card in &cards {
            if desk.is_lost_to_a_call(card) {
                let _ = session.withdraw(&card.elicitation_id).await;
                continue;
            }
            if sweep_card(
                &effects,
                &mut session,
                desk,
                calls,
                card,
                &mut failed_withdrawals,
            )
            .await?
            {
                answerable.push(card.clone());
            }
        }
        if let Some(calls) = calls {
            // Before the feed is read, so a card answered first is applied in
            // this pass and one still open is announced when it is answered.
            session.detach_ended_programs(&answerable, calls).await;
        }
        Pass {
            effects: &effects,
            desk,
            calls,
        }
        .read(&mut session, ability, failed_withdrawals)
        .await
    }
}

/// Whether Approvals owes this session something although none of its cards is
/// open: an acknowledgement, or an answer for a program that is still held.
fn owes_look(
    desk: &ConsentDesk,
    live: &LiveCall,
    calls: Option<&dyn CardRecords>,
    ability: bool,
) -> bool {
    desk.owes_ack_for(live, ability) || calls.is_some_and(CardRecords::has_pending_consents)
}

/// Whether a call of this session has a reason to open a route.
fn has_work(
    desk: &ConsentDesk,
    live: &LiveCall,
    calls: Option<&dyn CardRecords>,
    ability: bool,
) -> bool {
    desk.unapplied_for(live)
        .iter()
        .any(|card| ability || card.kind != CardKind::AbilityTurnOn || desk.is_lost_to_a_call(card))
        || desk.has_pending_reports()
        || owes_look(desk, live, calls, ability)
}

/// Whether the answer to this card can still have an effect. A card that lost what
/// it was about is taken back, so that nobody answers it for nothing.
async fn sweep_card(
    effects: &HashMap<CardKind, Arc<dyn ConsentEffects>>,
    session: &mut DeskSession<'_>,
    desk: &ConsentDesk,
    calls: Option<&dyn CardRecords>,
    card: &RaisedCard,
    failed_withdrawals: &mut Vec<String>,
) -> Result<bool, Ending> {
    // A card forgotten here settles the calls suspended on it explicitly, because
    // the desk knows of no call records.
    let settle_forgotten = |id: &str| {
        use cerebellum_core::consent_ending::ConsentEnding;
        if let Some(calls) = calls.filter(|_| desk.raised(id).is_none()) {
            let _ = calls.finish_consent(id, ConsentEnding::Withdrawn);
        }
    };
    let Some(adapter) = effects.get(&card.kind) else {
        // Absence of an adapter is not proof of a lost pending record.
        return Ok(false);
    };
    #[cfg(windows)]
    if adapter.check_remote_pending(card) {
        use crate::cingulate_client::wire::CardState;
        // Only an admitted route can check a saved card with Cingulate.
        // An answered grant still needs settlement from the feed.
        match session.get(&card.elicitation_id).await {
            Ok(record)
                if record.elicitation_id == card.elicitation_id
                    && record.state == CardState::Expired =>
            {
                adapter.discard_pending(card)
            }
            Ok(record)
                if record.elicitation_id == card.elicitation_id
                    && record.state == CardState::Withdrawn =>
            {
                adapter.discard_pending(card);
                desk.forget(std::slice::from_ref(&card.elicitation_id));
            }
            Err(Ending::NoAnswer) => {
                adapter.discard_pending(card);
                desk.forget(std::slice::from_ref(&card.elicitation_id));
            }
            _ => {}
        }
        settle_forgotten(&card.elicitation_id);
        return Ok(true);
    }
    #[cfg(target_os = "linux")]
    let accessibility_offer = crate::computer_grants::linux_accessibility::pending_offer(card);
    #[cfg(not(target_os = "linux"))]
    let accessibility_offer = false;
    if card.kind.single_use()
        || card.lifecycle.deferred_use
        || accessibility_offer
        || adapter.has_pending(card)
        || (desk.reads_own_cards() && adapter.restore(card))
    {
        return Ok(true);
    }
    let record = match session.get(&card.elicitation_id).await {
        Ok(record) => record,
        // Cingulate drops a settled card a day after its answer. No
        // answer to it can be read any more, and keeping it here would
        // end this pass before the feed at every later call, so that
        // no other late answer of the conversation would ever count.
        Err(Ending::NoAnswer) => {
            desk.forget(std::slice::from_ref(&card.elicitation_id));
            settle_forgotten(&card.elicitation_id);
            return Ok(false);
        }
        Err(ending) => return Err(ending),
    };
    if !record.is_settled() {
        // If withdrawal races an answer, keep the settled card for the
        // answer feed to acknowledge without minting a permission.
        // withdraw forgets cards refused as NotOwner or NotFound.
        if session.withdraw(&card.elicitation_id).await.is_err()
            && desk.raised(&card.elicitation_id).is_some()
        {
            failed_withdrawals.push(card.elicitation_id.clone());
        }
        settle_forgotten(&card.elicitation_id);
    }
    Ok(false)
}

impl Pass<'_> {
    /// Apply the answers that this route may read, and acknowledge them.
    async fn read(
        &self,
        session: &mut DeskSession<'_>,
        ability: Option<&dyn AbilityAnswers>,
        failed_withdrawals: Vec<String>,
    ) -> Result<DrainReport, Ending> {
        let Self {
            effects,
            desk,
            calls,
        } = *self;
        let mut completions = Vec::new();
        let result = session
            .drain_answers_with_ability(
                &mut |card, record, ending| {
                    let adapter = effects.get(&card.kind).ok_or_else(|| {
                        ApplyFailed("the card's flow has not registered a consent adapter".into())
                    })?;
                    if !card.kind.single_use()
                        && !adapter.has_pending(card)
                        && !(desk.reads_own_cards() && adapter.restore(card))
                    {
                        // A signed permission needs nothing from before a restart.
                        desk.note_enclosed(record);
                        return Ok(match record.enclosed {
                            Some(Enclosed::InForce(_)) => Apply::Applied,
                            _ => Apply::NoRecord,
                        });
                    }
                    let applied = adapter.apply(card, record, ending)?;
                    if let Some(completion) = applied.completion {
                        completions.push(completion);
                    }
                    Ok(applied.effect)
                },
                &mut |card, ending| {
                    use cerebellum_core::consent_ending::ConsentEnding;
                    let ending = match ending {
                        Ending::Granted { .. } => ConsentEnding::Approved,
                        Ending::Declined { .. } => ConsentEnding::Denied,
                        Ending::Withdrawn => ConsentEnding::Withdrawn,
                        Ending::NoAnswer => ConsentEnding::Expired,
                        _ => {
                            return Err(ApplyFailed(
                                "the consent card has no terminal answer".into(),
                            ))
                        }
                    };
                    if let Some(calls) = calls {
                        calls
                            .finish_consent(&card.elicitation_id, ending)
                            .map_err(ApplyFailed)?;
                    }
                    Ok(())
                },
                ability,
                Some(self),
            )
            .await;
        // A caller that lost the settlement election may now use the stored
        // permission or single-use approval. Release its completion watch even
        // if acknowledging the answer feed failed; the effect is already stored.
        for completion in completions {
            completion.send_replace(true);
        }
        result.map(|mut report| {
            report.failed.extend(failed_withdrawals);
            report
        })
    }
}
