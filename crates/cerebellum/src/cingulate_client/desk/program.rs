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

use super::{lock, ConsentDesk, DeskSession, Detach, Ending, RaisedCard};
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::BoxFuture;
use cerebellum_core::consent_ending::ConsentEnding;
use std::sync::Arc;

pub(crate) trait CardRecords: Send + Sync {
    fn holds_consent(&self, id: &str) -> bool;
    fn has_pending_consents(&self) -> bool;
    fn finish_consent(&self, id: &str, ending: ConsentEnding) -> Result<(), String>;
}

pub(crate) trait ProgramWait: Send + Sync {
    fn active(&self) -> bool;
    fn accepts_held(&self) -> bool;
    fn ends_on_card(&self) -> bool;
    fn prepare(self: Arc<Self>, id: &str, kind: CardKind) -> BoxFuture<'_, Result<(), Ending>>;
    fn app(&self, bundle: &str);
    fn origin(&self, origin: &str);
}

tokio::task_local! {
    pub(crate) static CALL_RECORDS: Arc<dyn CardRecords>;
    pub(crate) static PROGRAM_WAIT: Arc<dyn ProgramWait>;
}

pub(crate) fn active() -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.active())
        .unwrap_or(false)
}

pub(crate) fn accepts_held() -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.accepts_held())
        .unwrap_or(false)
}

pub(crate) fn ends_on_card() -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.ends_on_card())
        .unwrap_or(false)
}

pub(crate) fn app(bundle: &str) {
    let _ = PROGRAM_WAIT.try_with(|program| program.app(bundle));
}

pub(crate) fn note_program_origin(origin: &str) -> bool {
    PROGRAM_WAIT
        .try_with(|program| program.origin(origin))
        .is_ok()
}

/// A durable hold can belong to a program even when this is an ordinary call.
pub(crate) fn program_holds(id: &str) -> bool {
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
}

impl<'a> Waiting<'a> {
    pub(super) fn enter(desk: &'a ConsentDesk, id: &str) -> Self {
        *lock(&desk.waiting).entry(id.to_string()).or_default() += 1;
        Self {
            desk,
            id: id.to_string(),
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut waiting = lock(&self.desk.waiting);
        if let Some(count) = waiting.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                waiting.remove(&self.id);
                drop(waiting);
                self.desk.left_waiting.notify_waiters();
            }
        }
    }
}

/// Whether nothing resumes on, or waits in place for, a card kept for
/// programs' calls.
fn unheld(desk: &ConsentDesk, card: &RaisedCard, calls: Option<&dyn CardRecords>) -> bool {
    card.lifecycle.program_waits
        && !calls.is_some_and(|calls| calls.holds_consent(&card.elicitation_id))
        && !lock(&desk.waiting).contains_key(&card.elicitation_id)
}

impl ConsentDesk {
    /// Count as waiting in place on this card until the result is dropped. A call whose
    /// answer has come keeps it until the answer is settled: until then no other call may
    /// take it that nobody waits.
    pub(crate) fn wait_in_place(&self, id: &str) -> impl Sized + '_ {
        Waiting::enter(self, id)
    }

    /// Whether a call waits in place on this card.
    pub(crate) fn waited_on(&self, id: &str) -> bool {
        lock(&self.waiting).contains_key(id)
    }

    pub(crate) fn owes_program_detach(&self, live: &LiveCall, calls: &dyn CardRecords) -> bool {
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

    pub(crate) fn set_program_waits(&self, id: &str, waits: bool) {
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
    /// Give the card to the current call, whose caller resumes it by itself
    /// once the person answers, instead of detaching it. Called under the
    /// session's settlement lock. Does nothing for any other caller.
    pub(crate) async fn hold_for_program(
        &mut self,
        id: &str,
        kind: CardKind,
    ) -> Result<(), Ending> {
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
            self.detach_unheld_program_card(id, calls.as_deref()).await;
        } else if self.desk.raised(id).is_none() {
            // A call that was leaving the card withdrew it before it could
            // see this hold.
            end_program_holds(id, ConsentEnding::Withdrawn);
        }
        held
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
    pub(crate) async fn detach_ended_programs(
        &mut self,
        cards: &[RaisedCard],
        calls: &dyn CardRecords,
    ) {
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
        match self.detach_or_withdraw(id).await {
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
