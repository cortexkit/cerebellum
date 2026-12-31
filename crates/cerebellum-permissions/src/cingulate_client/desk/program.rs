//! Cards whose raising call resumes by itself once the person answers.
//!
//! A program's call answered with a held reply is still running from its
//! caller's point of view: the caller keeps reading `late_results`, each read
//! drains the answers feed, and the answer reaches the program as that call's
//! result. Detaching its card would make Cingulate tell the agent about an
//! answer that was already used. The durable hold in the call record therefore
//! takes the place of the detach reply: it is written while the session's
//! settlement lock keeps any drain from acknowledging the answer, so an answer
//! always finds the call it belongs to.
//!
//! The detach is only postponed. Once every such call ended with the card
//! still open, nothing would report the answer any more, so the card is
//! detached then and the agent hears about a later answer.
//!
//! An ordinary call can wait in place on the same card. When it ends without
//! an answer it leaves the card to the program instead of withdrawing it. A
//! card that has to be withdrawn all the same settles the program's call as
//! withdrawn at once.

use super::{lock, ConsentDesk, DeskSession, Detach, Ending, RaisedCard, Record, SessionKey};
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::BoxFuture;
use cerebellum_core::consent_ending::ConsentEnding;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const PERSON_STOP_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
pub(super) type Waits = std::collections::HashMap<String, Vec<Option<Arc<AtomicBool>>>>;

pub trait CardRecords: Send + Sync {
    fn holds_consent(&self, id: &str) -> bool;
    fn has_pending_consents(&self) -> bool;
    fn finish_consent(&self, id: &str, ending: ConsentEnding) -> Result<(), String>;
    fn cancelled_by_frame(&self) -> bool;
    fn note_cancelled_wait(&self, id: &str);
}

pub trait ProgramWait: Send + Sync {
    fn active(&self) -> bool;
    fn accepts_held(&self) -> bool;
    fn ends_on_card(&self) -> bool;
    fn prepare(self: Arc<Self>, id: &str, kind: CardKind) -> BoxFuture<'_, Result<(), Ending>>;
    fn app(&self, bundle: &str);
    fn origin(&self, origin: &str);
}

tokio::task_local! {
    pub static CALL_RECORDS: Arc<dyn CardRecords>;
    pub static PROGRAM_WAIT: Arc<dyn ProgramWait>;
    pub static PERSON_STOP: Arc<AtomicBool>;
}

pub fn person_stopped() -> bool {
    PERSON_STOP
        .try_with(|stop| stop.load(Ordering::Acquire))
        .unwrap_or(false)
}

pub fn active() -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.active())
        .unwrap_or(false)
}

pub fn accepts_held() -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.accepts_held())
        .unwrap_or(false)
}

pub fn ends_on_card() -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.ends_on_card())
        .unwrap_or(false)
}

pub(crate) fn app(bundle: &str) {
    let _ = PROGRAM_WAIT.try_with(|program| program.app(bundle));
}

pub fn note_program_origin(origin: &str) -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.origin(origin))
        .is_ok()
}

/// A durable hold can belong to a program even when this is an ordinary call.
pub fn program_holds(id: &str) -> bool {
    CALL_RECORDS
        .try_with(|calls| calls.holds_consent(id))
        .unwrap_or(false)
}

pub(crate) fn end_program_holds(id: &str, ending: ConsentEnding) {
    let _ = CALL_RECORDS.try_with(|calls| calls.finish_consent(id, ending));
}

/// One call waiting in place on a card, counted until it is dropped. Such a
/// call takes the answer itself, or detaches the card when it stops waiting.
pub(super) struct Waiting<'a> {
    desk: &'a ConsentDesk,
    id: String,
    stop: Option<Arc<AtomicBool>>,
}

impl<'a> Waiting<'a> {
    pub(super) fn enter(desk: &'a ConsentDesk, id: &str) -> Self {
        let stop = PERSON_STOP.try_with(Arc::clone).ok();
        lock(&desk.waiting)
            .entry(id.to_string())
            .or_default()
            .push(stop.clone());
        Self {
            desk,
            id: id.to_string(),
            stop,
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut waiting = lock(&self.desk.waiting);
        if let Some(waits) = waiting.get_mut(&self.id) {
            let index = waits
                .iter()
                .position(|wait| match (wait, &self.stop) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                })
                .expect("registered wait");
            waits.swap_remove(index);
            if waits.is_empty() {
                waiting.remove(&self.id);
                drop(waiting);
                self.desk.left_waiting.notify_waiters();
            }
        }
    }
}

/// If the worker's cleanup budget ends before it gets the settlement lock,
/// record the withdrawal for the reader instead of opening a route here.
struct MarkOnDrop<'a> {
    desk: &'a ConsentDesk,
    session: SessionKey,
    id: Option<&'a str>,
    calls: Option<Arc<dyn CardRecords>>,
}

impl Drop for MarkOnDrop<'_> {
    fn drop(&mut self) {
        if self.id.is_some() {
            self.desk
                .mark_person_stop(&self.session, self.id, self.calls.as_deref(), || {});
        }
    }
}

/// Whether nothing resumes on, or waits in place for, a card kept for
/// programs' calls.
fn unheld(desk: &ConsentDesk, card: &RaisedCard, calls: Option<&dyn CardRecords>) -> bool {
    card.lifecycle.program_waits
        && !card.lifecycle.taken_back
        && !card.lifecycle.answered
        && !calls.is_some_and(|calls| calls.holds_consent(&card.elicitation_id))
        && !lock(&desk.waiting).contains_key(&card.elicitation_id)
}

impl ConsentDesk {
    /// Count as waiting in place on this card until the result is dropped. A call whose
    /// answer has come keeps it until the answer is settled: until then no other call may
    /// take it that nobody waits.
    pub fn wait_in_place(&self, id: &str) -> impl Sized + '_ {
        Waiting::enter(self, id)
    }

    /// Whether a call waits in place on this card.
    pub fn waited_on(&self, id: &str) -> bool {
        lock(&self.waiting).contains_key(id)
    }

    /// End the call and check the card and remaining waiters before marking it
    /// taken back. A stopped waiter can still be unwinding its call but no
    /// longer needs the card kept open. Usually the caller holds the session
    /// lock; at its deadline it can mark the card without sending a request.
    pub fn mark_person_stop(
        &self,
        session: &super::SessionKey,
        id: Option<&str>,
        calls: Option<&dyn CardRecords>,
        end_call: impl FnOnce(),
    ) -> bool {
        let marked = {
            let mut cards = lock(&self.registry);
            end_call();
            id.and_then(|id| cards.get_mut(id)).is_some_and(|card| {
                let id = &card.elicitation_id;
                let waiting = lock(&self.waiting);
                if card.applied
                    || card.lifecycle.answered
                    || card.lifecycle.ended
                    || card.lifecycle.taken_back
                    || card.session != *session
                    || card.kind == CardKind::SecretUse
                    || calls.is_some_and(|calls| calls.holds_consent(id))
                    || waiting.get(id).is_some_and(|waits| {
                        waits.iter().any(|stop| {
                            stop.as_ref()
                                .is_none_or(|stop| !stop.load(Ordering::Acquire))
                        })
                    })
                {
                    return false;
                }
                card.lifecycle.taken_back = true;
                true
            })
        };
        if marked {
            let _ = self.save();
        }
        marked
    }

    pub fn owes_program_detach(&self, live: &LiveCall, calls: &dyn CardRecords) -> bool {
        self.unapplied_for(live)
            .iter()
            .any(|card| unheld(self, card, Some(calls)))
    }

    /// The agent hears about the answer from now on, whoever detached the card,
    /// so nothing is owed. A Your Chrome card keeps the mark until
    /// `record_website_detach` stores the proof of its detach in the same
    /// save: its grant intent stays on disk only under one or the other.
    pub(super) fn note_program_card_detached(&self, id: &str) {
        if self
            .raised(id)
            .is_some_and(|card| card.kind != CardKind::UserBrowserSite)
        {
            self.set_program_waits(id, false);
        }
    }

    pub fn set_program_waits(&self, id: &str, waits: bool) {
        let website = lock(&self.website);
        let changed = match lock(&self.registry).get_mut(id) {
            Some(card) if !card.applied && card.lifecycle.program_waits != waits => {
                card.lifecycle.program_waits = waits;
                true
            }
            _ => false,
        };
        if changed {
            // A mark missing from disk only costs the detach after a restart,
            // and leaves a Your Chrome card without a grant to apply.
            let _ = self.save_with_website(&website);
        }
    }
}

impl DeskSession<'_> {
    pub(super) async fn detach_after_cancel(&mut self, id: &str) {
        let calls = CALL_RECORDS
            .try_with(Arc::clone)
            .ok()
            .filter(|calls| calls.cancelled_by_frame());
        if let Some(calls) = calls {
            let settlement = self.settlement_lock();
            let _pass = settlement.lock().await;
            calls.note_cancelled_wait(id);
            // Once the call names the card, a Stop can find it even if
            // detaching has already started. Do not start a detach if a Stop
            // is already here.
            let _ = self.detach_or_withdraw_locked(id).await;
        } else {
            let _ = self.detach_or_withdraw(id).await;
        }
    }

    /// Give the card to the current call, whose caller resumes it by itself
    /// once the person answers, instead of detaching it. Called under the
    /// session's settlement lock. Does nothing for any other caller.
    pub async fn hold_for_program(&mut self, id: &str, kind: CardKind) -> Result<(), Ending> {
        let Ok(program) = PROGRAM_WAIT.try_with(Arc::clone) else {
            return Ok(());
        };
        if !program.accepts_held() {
            return Ok(());
        }
        // A Your Chrome card a program raised already carries the mark. One
        // that an ordinary call is holding must not: the mark keeps its grant
        // intent on disk, and that call may still cancel the card. The
        // ordinary call detaches it when it stops waiting.
        if kind != CardKind::UserBrowserSite {
            self.desk.set_program_waits(id, true);
        }
        let held = program.prepare(id, kind).await;
        if held.is_err() {
            // The call is refused instead of suspended, so it ends here.
            let calls = CALL_RECORDS.try_with(Arc::clone).ok();
            if person_stopped() && kind != CardKind::SecretUse {
                self.stop_wait_locked(id, calls.as_deref()).await;
            } else {
                self.detach_unheld_program_card(id, calls.as_deref()).await;
            }
        } else if self
            .desk
            .raised(id)
            .is_none_or(|card| self.desk.is_lost_to_a_call(&card))
        {
            // A call that was leaving the card withdrew it before it could
            // see this hold.
            end_program_holds(id, ConsentEnding::Withdrawn);
        }
        held
    }

    /// Stop waiting, keeping the card if another call can still use it.
    pub(super) async fn stop_wait(&mut self, id: &str) -> Option<Record> {
        let mut fallback = MarkOnDrop {
            desk: self.desk,
            session: self.session_key().clone(),
            id: Some(id),
            calls: CALL_RECORDS.try_with(Arc::clone).ok(),
        };
        let settlement = self.settlement_lock();
        let _pass = settlement.lock().await;
        fallback.id = None;
        self.stop_wait_locked(id, fallback.calls.as_deref()).await
    }

    pub(super) async fn stop_wait_locked(
        &mut self,
        id: &str,
        calls: Option<&dyn CardRecords>,
    ) -> Option<Record> {
        if !self
            .desk
            .mark_person_stop(self.session_key(), Some(id), calls, || {})
        {
            return None;
        }
        tokio::time::timeout(PERSON_STOP_LIMIT, self.send_person_stop(id))
            .await
            .ok()?
            .ok()
            .filter(|record| {
                record.elicitation_id == id && record.state == super::CardState::Answered
            })
    }

    /// Withdraw the card a call stops waiting for, unless a program's call is
    /// still suspended on it: then it stays open, keeps what its answer would
    /// grant, and is detached once no program needs it.
    pub(super) async fn withdraw_unless_held(&mut self, card: &RaisedCard) {
        let id = &card.elicitation_id;
        if program_holds(id) {
            return;
        }
        if card.kind == CardKind::UserBrowserSite {
            // Void the grant intent before the withdrawal is even sent, so
            // neither a failed withdrawal nor a crash during it leaves a
            // cancelled card able to grant.
            self.desk.void_grant_intent(id);
        }
        let _ = self.withdraw(id).await;
    }

    /// Forget a card no answer can come for, and settle the programs' calls
    /// suspended on it. Forgetting first lets `hold_for_program` notice a card
    /// that went away while it was storing its hold.
    pub(super) fn forget_unanswerable(&self, id: &str) {
        self.desk.forget(&[id.to_string()]);
        end_program_holds(id, ConsentEnding::Withdrawn);
    }

    /// Detach those of `cards` that are still open and were kept for programs'
    /// calls, none of which can resume any more: each was cancelled, or its
    /// program, its scope or this module ended first. Called under the
    /// session's settlement lock. A failed detach stays owed for the session's
    /// next call.
    pub async fn detach_ended_programs(&mut self, cards: &[RaisedCard], calls: &dyn CardRecords) {
        for card in cards {
            self.detach_unheld_program_card(&card.elicitation_id, Some(calls))
                .await;
        }
    }

    async fn detach_unheld_program_card(&mut self, id: &str, calls: Option<&dyn CardRecords>) {
        let Some(card) = self
            .desk
            .raised(id)
            .filter(|card| !card.applied && unheld(self.desk, card, calls))
        else {
            return;
        };
        match self.detach_with_fallback(id).await {
            Ok(Detach::Detached(reply)) if card.kind == CardKind::UserBrowserSite => {
                let _ = self.desk.record_website_detach(&card, &reply);
            }
            // Cingulate no longer has the card, so asking again is pointless.
            Err(Ending::NoAnswer) => self.desk.set_program_waits(id, false),
            // A card that had already settled needs no notice: the answers
            // feed still delivers its answer, and applying it clears the
            // mark. A card that could not be detached was withdrawn. Any
            // other failure leaves the detach owed.
            Ok(_) | Err(_) => {}
        }
    }
}
