//! The own-route pass shares the registry with the session pass.

use tokio::sync::{Mutex, Notify};

use super::{ConsentDrain, DrainReport, Pass};
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{
    AbilityAnswers, CardRecords, ConsentDesk, Ending, Gate, OwnPass,
};
use crate::cingulate_client::live_call::LiveCall;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Reader {
    /// Held for a whole pass, so that no two read the same answers at once.
    pass: Mutex<()>,
    /// Keeps one permit, so that any number of reasons makes one more look.
    wanted: Notify,
    gate: std::sync::Mutex<Option<Arc<dyn Gate>>>,
}

impl ConsentDrain {
    pub fn install_gate(&self, gate: Arc<dyn Gate>) {
        *self.own.gate.lock().unwrap() = Some(gate);
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn installed_gate_for_test(&self) -> Arc<dyn Gate> {
        self.own
            .gate
            .lock()
            .unwrap()
            .clone()
            .expect("installed gate")
    }

    /// Read the answers soon. It says nothing about what they are.
    pub fn look(&self) {
        self.request_read();
        self.history.look();
    }

    pub fn request_read(&self) {
        self.own.wanted.notify_one();
    }

    pub async fn wait_for_look(&self) {
        self.own.wanted.notified().await;
    }

    /// Read and apply the answers to all of this module's cards. `None` when
    /// Approvals doesn't offer this, so that the caller reads for its own session.
    ///
    /// For a call, `live` is its session: when another pass has settled its cards
    /// meanwhile, there is nothing left to do.
    pub async fn run_own(
        &self,
        desk: &ConsentDesk,
        live: Option<&LiveCall>,
        calls: Option<&dyn CardRecords>,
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
        if let Some(gate) = gate.as_ref().filter(|_| live.is_some()) {
            gate.removals().await;
        }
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
            if card.kind == CardKind::AbilityTurnOn && !desk.is_lost_to_a_call(&card) {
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
                if card.kind != CardKind::AbilityTurnOn || !card.lifecycle.answered {
                    let _ = session.withdraw(id).await;
                }
                continue;
            }
            if card.kind == CardKind::AbilityTurnOn {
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

    #[cfg(test)]
    pub(crate) async fn card_look_for_test(&self) {
        self.wait_for_look().await;
    }

    #[cfg(test)]
    pub(crate) async fn sweep_cards_for_test(&self, desk: &ConsentDesk) -> DrainReport {
        self.run_own(desk, None, None, None).await.unwrap().unwrap()
    }
}
