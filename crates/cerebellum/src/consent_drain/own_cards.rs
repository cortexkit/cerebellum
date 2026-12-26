//! The module's one reader of answers, for as long as Approvals offers it a route
//! of its own.
//!
//! It looks once after the start, when the daemon's catalog changes (that is how
//! an Approvals that comes back shows itself), when Approvals says on the message
//! bus that a card was settled, and where a call reads answers. It never looks by
//! the clock, and it opens no route while no card is open. A second reason to look
//! that comes during a pass leads to one more pass, however many there were.

use tokio::sync::{Mutex, Notify};

use super::{ConsentDrain, DrainReport, Pass};
use crate::agent_data::{released::Refusal, Participant};
use crate::agent_grants::AgentGrants;
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{
    writes_permission, AbilityAnswers, Admitted, ConsentDesk, Ending, Gate, OwnPass, RaisedCard,
};
use crate::cingulate_client::live_call::LiveCall;
use crate::journal::call_records::CallRecords;
use crate::Planes;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Reader {
    /// Held for a whole pass, so that no two read the same answers at once.
    pass: Mutex<()>,
    /// Keeps one permit, so that any number of reasons makes one more look.
    wanted: Notify,
    gate: std::sync::Mutex<Option<Arc<dyn Gate>>>,
}

/// The rules that a call meets before it reads answers. The module's reader
/// applies answers for every Fonso, so it asks for each card.
struct PlanesGate {
    agent_data: Arc<Participant>,
    grants: Arc<AgentGrants>,
}

impl Gate for PlanesGate {
    fn admit(&self, card: &RaisedCard) -> Admitted {
        // A removal that still waits in the queue comes before an answer: the
        // person can have removed what an earlier answer would give back.
        if writes_permission(card.kind) && !self.grants.revoke_drain.ready() {
            return Admitted::Later;
        }
        let Some(agent) = card.lifecycle.agent_id.as_deref() else {
            return Admitted::Now(None);
        };
        if self.grants.has_ended(agent) {
            return Admitted::Never;
        }
        match self.agent_data.admit_agent(agent) {
            Ok(hold) => Admitted::Now(Some(Box::new(hold))),
            Err(Refusal::Moved(_)) => Admitted::Never,
            Err(Refusal::Unknown) => Admitted::Later,
        }
    }
}

impl ConsentDrain {
    pub(crate) fn guard(&self, planes: &Planes) {
        *self.own.gate.lock().unwrap() = Some(Arc::new(PlanesGate {
            agent_data: Arc::clone(&planes.agent_data),
            grants: Arc::clone(planes.management.agent_grants()),
        }));
    }

    /// Read the answers soon. It says nothing about what they are.
    pub(crate) fn look(&self) {
        self.own.wanted.notify_one();
    }

    /// Read and apply the answers to all of this module's cards. `None` when
    /// Approvals doesn't offer this, so that the caller reads for its own session.
    ///
    /// For a call, `live` is its session: when another pass has settled its cards
    /// meanwhile, there is nothing left to do.
    pub(super) async fn run_own(
        &self,
        desk: &ConsentDesk,
        live: Option<&LiveCall>,
        calls: Option<&CallRecords>,
        ability: Option<&dyn AbilityAnswers>,
    ) -> Result<Option<DrainReport>, Ending> {
        let _pass = self.own.pass.lock().await;
        desk.require_registry()
            .map_err(|error| Ending::of_refusal(&error))?;
        let wanted = match live {
            Some(live) => super::has_work(desk, live, calls, ability.is_some()),
            None => desk.has_own_work(calls),
        };
        if !wanted {
            return Ok(Some(DrainReport::default()));
        }
        let gate = self.own.gate.lock().unwrap().clone();
        let own = OwnPass {
            gate: gate.as_deref(),
            calls,
        };
        let Some(mut session) = desk
            .own_session(live, own)
            .await
            .map_err(|error| Ending::of_refusal(&error))?
        else {
            return Ok(None);
        };
        let settled = desk.settled_in_calls();
        let effects = self.effects.lock().unwrap().clone();
        let mut answerable = Vec::new();
        let mut failed = Vec::new();
        for card in desk.all_unapplied() {
            if card.kind == CardKind::AbilityTurnOn {
                continue;
            }
            // Whoever is filing or settling this card is done with it after this.
            let settling = desk.settlement_lock(&card.session).lock_owned().await;
            let Some(card) = desk
                .raised(&card.elicitation_id)
                .filter(|card| !card.applied)
            else {
                continue;
            };
            let id = &card.elicitation_id;
            if desk.is_lost_to_a_call(&card) {
                // An earlier withdrawal didn't get through. An answer that came
                // before it is acknowledged below.
                let _ = session.withdraw(id).await;
                continue;
            }
            if super::sweep_card(&effects, &mut session, desk, calls, &card, &mut failed)
                .await
                .unwrap_or_else(|_| {
                    failed.push(id.clone());
                    false
                })
            {
                answerable.push(card);
            }
            drop(settling);
        }
        if let Some(calls) = calls {
            for card in &answerable {
                let _settling = desk.settlement_lock(&card.session).lock_owned().await;
                session
                    .detach_ended_programs(std::slice::from_ref(card), calls)
                    .await;
            }
        }
        let pass = Pass {
            effects: &effects,
            desk,
            calls,
        };
        let report = pass.read(&mut session, ability, failed).await?;
        if report.acked.is_some() {
            desk.note_all_acknowledged(&settled);
        }
        if live.is_some() && !(report.waiting.is_empty() && report.failed.is_empty()) {
            // This call goes on without them. The module's own look can wait for
            // what holds them up.
            self.look();
        }
        Ok(Some(report))
    }
}

/// Look whenever there is a reason, until the module stops.
pub(crate) async fn keep_reading(planes: Planes) {
    let drain = Arc::clone(&planes.consent_drain);
    let mut stop = planes.drain_signal.subscribe();
    let reading = async {
        drain.look();
        loop {
            drain.own.wanted.notified().await;
            let waiting = read_all(&planes).await;
            if !waiting.is_empty() {
                // A call uses these answers first. The bus doesn't say when it's
                // done.
                tokio::select! {
                    () = drain.own.wanted.notified() => {}
                    () = planes.consent.let_go(&waiting) => {}
                }
                drain.look();
            }
            // A removal that came during the pass goes first, and `read_all` waits
            // for it.
            if !planes.management.agent_grants().revoke_drain.ready()
                && planes.consent.has_own_work(Some(&planes.calls))
            {
                drain.look();
            }
        }
    };
    tokio::select! {
        () = reading => {}
        _ = stop.wait_for(|stopping| *stopping) => {}
    }
}

/// One look. Returns the cards that it left to a call.
async fn read_all(planes: &Planes) -> Vec<String> {
    let desk = &planes.consent;
    if !desk.has_own_work(Some(&planes.calls)) {
        return Vec::new();
    }
    planes
        .management
        .agent_grants()
        .revoke_drain
        .until_ready()
        .await;
    if !desk.reads_own_cards() {
        // An older Approvals gets no route that it couldn't use.
        let known = desk.peer_features().await.is_some();
        if !desk.reads_own_cards() {
            if known {
                desk.forget_cards_without_a_chat();
            }
            return Vec::new();
        }
    }
    let report = planes
        .consent_drain
        .run_own(desk, None, Some(&planes.calls), None)
        .await;
    // A program's browser step that waited for this answer runs now.
    crate::browser_held::run_ready(planes).await;
    match report {
        Ok(Some(report)) => report.waiting,
        // The next reason to look finds the answers.
        Ok(None) | Err(_) => Vec::new(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
