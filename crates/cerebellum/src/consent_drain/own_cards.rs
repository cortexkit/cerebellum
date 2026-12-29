//! The module's one reader of answers, for as long as Approvals offers it a route
//! of its own.
//!
//! It looks once after the start, when the daemon's catalog changes (that is how
//! an Approvals that comes back shows itself), when Approvals says on the message
//! bus that a card was settled, and where a call reads answers. It never looks by
//! the clock, and it opens no route while no card is open. A second reason to look
//! that comes during a pass leads to one more pass, however many there were.
//!
//! **Removals come first.** While the queue of removals isn't read, the person can have
//! removed the very permission that an answer would write. Such a yes is neither saved
//! nor acknowledged. The end of the queue wakes the reader, and then the store decides
//! which came first. A no is saved at once.

use crate::agent_data::{released::Refusal, Participant};
use crate::agent_grants::AgentGrants;
use crate::cingulate_client::desk::{writes_permission, Admitted, DrainReport, Gate, RaisedCard};
use crate::cingulate_client::route::BoxFuture;
use crate::Planes;
use std::sync::Arc;

/// The rules that a call meets before it reads answers. The module's reader
/// applies answers for every Fonso, so it asks for each card.
struct PlanesGate {
    agent_data: Arc<Participant>,
    grants: Arc<AgentGrants>,
}

impl Gate for PlanesGate {
    fn admit(&self, card: &RaisedCard, allows: bool) -> Admitted {
        if allows && writes_permission(card.kind) && !self.grants.revoke_drain.ready() {
            return Admitted::AfterRemovals;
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

    fn removals(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.grants.revoke_drain.wait())
    }
}

pub(crate) fn install_gate(planes: &Planes) {
    planes.consent_drain.install_gate(Arc::new(PlanesGate {
        agent_data: Arc::clone(&planes.agent_data),
        grants: Arc::clone(planes.management.agent_grants()),
    }));
}

/// Look whenever there is a reason, until the module stops.
pub(crate) async fn keep_reading(planes: Planes) {
    let drain = Arc::clone(&planes.consent_drain);
    let mut stop = planes.drain_signal.subscribe();
    let reading = async {
        drain.request_read();
        loop {
            drain.wait_for_look().await;
            let removals = &planes.management.agent_grants().revoke_drain;
            let unread = removals.unread();
            let DrainReport {
                waiting, failed, ..
            } = read_all(&planes).await;
            // The store can also have refused an answer because of the removals.
            let held_back = !failed.is_empty() && unread.was_unread();
            if waiting.is_empty() && !held_back {
                continue;
            }
            tokio::select! {
                () = drain.wait_for_look() => {}
                // A call uses these answers first. The bus doesn't say when it's done.
                () = planes.consent.let_go(&waiting), if !waiting.is_empty() => {}
                () = removals.until_ready(), if held_back => {}
            }
            drain.request_read();
        }
    };
    tokio::select! {
        () = reading => {}
        () = drain.history.keep_sending(&planes.consent) => {}
        _ = stop.wait_for(|stopping| *stopping) => {}
    }
}

/// One look.
async fn read_all(planes: &Planes) -> DrainReport {
    let desk = &planes.consent;
    if !desk.has_own_work(Some(planes.calls.as_ref())) {
        return DrainReport::default();
    }
    if !desk.reads_own_cards() {
        // An older Approvals gets no route that it couldn't use.
        let known = desk.peer_features().await.is_some();
        if !desk.reads_own_cards() {
            if known {
                desk.forget_cards_without_a_chat();
            }
            return DrainReport::default();
        }
    }
    let report = planes
        .consent_drain
        .run_own(desk, None, Some(planes.calls.as_ref()), None)
        .await;
    // A program's browser step that waited for this answer runs now.
    crate::browser_held::run_ready(planes).await;
    // After an error the next reason to look finds the answers.
    report.ok().flatten().unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests;
