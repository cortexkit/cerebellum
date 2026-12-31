//! Reading the answers to all of this module's cards on its own route, without
//! the session that asked.
//!
//! An answer is acknowledged for every reader at once. So while Approvals offers
//! this route, nothing reads per session any more: an acknowledgement on one
//! side would take the answer from the other.

use std::sync::atomic::{AtomicU8, Ordering};

use super::{
    lock, CardKind, CardRecords, ConsentDesk, DeskSession, RaisedCard, Record, SessionKey,
};
use crate::cingulate_client::features::CingulateFeatures;
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::{BoxFuture, CallError};

/// What Approvals last said about the module's own route. It is read with every
/// route that is opened, because Approvals can be updated, or go back a version,
/// while this module runs.
#[derive(Default)]
pub(super) struct Offered(AtomicU8);

const NOT_OFFERED: u8 = 1;
const OFFERED: u8 = 2;

impl Offered {
    fn note(&self, features: Option<CingulateFeatures>) {
        // A catalog that couldn't be read says nothing about Approvals.
        if let Some(features) = features {
            let state = if features.own_cards {
                OFFERED
            } else {
                NOT_OFFERED
            };
            self.0.store(state, Ordering::Release);
        }
    }

    fn holds(&self) -> bool {
        self.0.load(Ordering::Acquire) == OFFERED
    }

    fn is_missing(&self) -> bool {
        self.0.load(Ordering::Acquire) == NOT_OFFERED
    }
}

/// Whether the answer to a card may be applied now.
pub enum Admitted {
    /// Keep the hold, if there is one, until the effect is stored.
    Now(Option<Box<dyn Send + Sync>>),
    /// Not yet. The answer stays unacknowledged and comes again.
    Later,
    /// Not before the removals of permissions are read. A call that joins the card
    /// can't use the answer until then either.
    AfterRemovals,
    /// Never: nothing is saved, and the answer is acknowledged.
    Never,
}

/// What must hold before the module's reader applies an answer. A call that
/// reads for its own session has checked these before it got here.
pub trait Gate: Send + Sync {
    fn admit(&self, card: &RaisedCard, allows: bool) -> Admitted;

    /// Wait a moment for the removals to be read, for a call that is held meanwhile.
    fn removals(&self) -> BoxFuture<'_, ()>;
}

/// One pass over the answers to all of this module's cards.
#[derive(Clone, Copy)]
pub(crate) struct OwnPass<'a> {
    pub(crate) gate: Option<&'a dyn Gate>,
    pub(crate) calls: Option<&'a dyn CardRecords>,
}

impl OwnPass<'_> {
    pub(super) fn admit(&self, card: &RaisedCard, record: &Record) -> Admitted {
        let choice = record.answered_choice_id.as_ref();
        let allows = choice.is_some_and(|choice| card.grant_ids.contains(choice));
        self.gate
            .map_or(Admitted::Now(None), |gate| gate.admit(card, allows))
    }

    /// Whether the call that asked is gone, so that the permission is saved but this
    /// one use of it doesn't happen. A call of the same session that reads now is
    /// about to use it, and a held call of a program comes back for it.
    pub(super) fn nobody_waits(&self, card: &RaisedCard, reads: Option<&LiveCall>) -> bool {
        writes_permission(card.kind)
            && reads.is_none_or(|live| *live.session() != card.session)
            && !self
                .calls
                .is_some_and(|calls| calls.holds_consent(&card.elicitation_id))
    }
}

/// Counts one filing until its card is in the registry.
pub(super) struct Filing<'a>(&'a ConsentDesk);

impl Drop for Filing<'_> {
    fn drop(&mut self) {
        self.0.filing.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Stands for "no session" on the module's own route. No card has this key,
/// because a scope always has an owner.
pub(super) fn no_session() -> &'static SessionKey {
    static NONE: std::sync::OnceLock<SessionKey> = std::sync::OnceLock::new();
    NONE.get_or_init(|| SessionKey {
        owner: String::new(),
        scope_ref: String::new(),
        scope_epoch: 0,
    })
}

/// Whether the record is about the Fonso for whom this card was raised. One that
/// names nobody says nothing against it.
pub fn same_agent(record: &Record, card: &RaisedCard) -> bool {
    let named = record.raw["subject"]["agent_id"].as_str();
    named
        .zip(card.lifecycle.agent_id.as_deref())
        .is_none_or(|(named, raised_for)| named == raised_for)
}

impl ConsentDesk {
    /// Whether the module's own route is the only reader now.
    pub fn reads_own_cards(&self) -> bool {
        self.offered.holds()
    }

    /// Whether Approvals said that it doesn't have the module's own route.
    pub(super) fn only_chats_read(&self) -> bool {
        self.offered.is_missing()
    }

    pub(super) fn note_offer(&self, features: Option<CingulateFeatures>) {
        self.offered.note(features);
    }

    /// Mark a card before the withdrawal is sent.
    pub(super) fn note_taken_back(&self, id: &str) {
        let marked = lock(&self.registry)
            .get_mut(id)
            .is_some_and(|card| !std::mem::replace(&mut card.lifecycle.taken_back, true));
        if marked {
            // If this can't be saved, the mark still counts until the next restart.
            let _ = self.save();
        }
    }

    /// Approvals confirmed that the answer beat the first withdrawal. Let the
    /// ordinary settlement path read it; a retry cannot give this permission.
    pub(super) fn restore_answer_before_stop(&self, id: &str) {
        if let Some(card) = lock(&self.registry).get_mut(id) {
            card.lifecycle.taken_back = false;
            if card.kind != CardKind::UserBrowserSite {
                card.lifecycle.program_waits = false;
            }
        }
        let _ = self.save();
    }

    /// Whether a call must not wait on this card, because an answer to it can't
    /// count any more.
    pub fn is_lost_to_a_call(&self, card: &RaisedCard) -> bool {
        card.lifecycle.taken_back
    }

    pub(super) fn begin_filing(&self) -> Filing<'_> {
        self.filing.fetch_add(1, Ordering::AcqRel);
        Filing(self)
    }

    /// Whether a card has been sent whose id isn't in the registry yet.
    pub(super) fn is_filing(&self) -> bool {
        self.filing.load(Ordering::Acquire) > 0
    }

    /// Open the module's own route. `None` when Approvals doesn't offer it any
    /// more: then each session reads for itself, as before. `asker` is the call
    /// on whose behalf an ability's card may be settled in this pass.
    pub(crate) async fn own_session<'a>(
        &'a self,
        asker: Option<&'a LiveCall>,
        pass: OwnPass<'a>,
    ) -> Result<Option<DeskSession<'a>>, CallError> {
        self.require_registry()?;
        let route = self.opener.open_own().await?;
        let features = route.features();
        self.note_offer(features);
        match features {
            Some(features) if features.own_cards => {}
            Some(_) => return Ok(None),
            None => return Err(CallError::Transport { code: None }),
        }
        let mut session = DeskSession {
            desk: self,
            live: asker,
            own: Some(pass),
            route,
        };
        session.retry_reports().await;
        Ok(Some(session))
    }

    /// Whether Approvals has anything for the module's reader. Without it no
    /// route is opened.
    pub fn has_own_work(&self, calls: Option<&dyn CardRecords>) -> bool {
        lock(&self.registry).values().any(|card| {
            !card.applied
                || card.lifecycle.ack_owed
                || (card.lifecycle.answered && !card.lifecycle.acked && !card.lifecycle.ended)
        }) || self.has_pending_reports()
            || calls.is_some_and(CardRecords::has_pending_consents)
    }

    pub(crate) fn all_unapplied(&self) -> Vec<RaisedCard> {
        lock(&self.registry)
            .values()
            .filter(|card| !card.applied)
            .cloned()
            .collect()
    }

    pub(super) fn hold_back(&self, id: &str, held: bool) {
        let mut held_back = lock(&self.held_back);
        if held {
            held_back.insert(id.to_owned());
        } else {
            held_back.remove(id);
        }
    }

    /// Whether the person allowed something with this card, and a removal that nobody
    /// has read yet may be later than that.
    pub(super) fn is_held_back(&self, id: &str) -> bool {
        lock(&self.held_back).contains(id)
    }

    /// The cards that a waiting call settled itself, so that nobody has
    /// acknowledged their answers yet.
    pub fn settled_in_calls(&self) -> Vec<String> {
        lock(&self.registry)
            .values()
            .filter(|card| card.applied && !card.lifecycle.acked)
            .map(|card| card.elicitation_id.clone())
            .collect()
    }

    /// Everything Approvals had is acknowledged. One of `settled` that it didn't
    /// list any more needs no other look.
    pub(crate) fn note_all_acknowledged(&self, settled: &[String]) {
        {
            let mut registry = lock(&self.registry);
            for id in settled {
                if let Some(card) = registry.get_mut(id) {
                    card.lifecycle.acked = true;
                    card.lifecycle.ack_owed = false;
                }
            }
        }
        let _ = self.save();
    }

    /// Resolves once no call waits in place on any of these cards.
    pub async fn let_go(&self, ids: &[String]) {
        loop {
            let mut left = std::pin::pin!(self.left_waiting.notified());
            left.as_mut().enable();
            if !ids.iter().any(|id| self.waited_on(id)) {
                return;
            }
            left.await;
        }
    }
}

impl DeskSession<'_> {
    /// Whether this route may read and settle the card.
    pub(super) fn reads(&self, card: &RaisedCard) -> bool {
        self.own.is_some()
            || self
                .live
                .is_some_and(|live| super::may_apply_from(card, live))
    }

    /// Whether the answer in `record` can't count for `card`, whoever reads it. Of the
    /// answers after the end of a chat only a permission that belongs to the Fonso
    /// counts (see [`super::saved_write`]).
    pub(super) fn is_void(&self, card: &RaisedCard, record: &Record) -> bool {
        let grants_the_fonso = || {
            record
                .answered_choice_id
                .as_ref()
                .is_some_and(|choice| choice != "allow_once" && card.grant_ids.contains(choice))
        };
        card.lifecycle.taken_back
            || (self.own.is_some()
                && (card.lifecycle.ended
                    || !same_agent(record, card)
                    || (card.lifecycle.chat_over && !grants_the_fonso())))
    }
}

/// The kinds whose answers write a permission.
pub fn writes_permission(kind: CardKind) -> bool {
    super::website_kind(kind) || matches!(kind, CardKind::AppControl | CardKind::Takeover)
}
