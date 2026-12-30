use std::sync::{Mutex, PoisonError};

use cerebellum_core::activity::{ActivityLog, Begun, CallLog, Code, Detail, Place, Who};
use cerebellum_core::dispatch_witness::DispatchWitness;
use cerebellum_core::journal::JournalIdentity;

/// A keyed call that has seen app state can settle its read without replaying it.
pub(super) fn observation_seen(witness: &DispatchWitness) {
    witness.mark_committed();
}

/// A desktop call's log and the small set of facts found by its workers.
pub(super) struct Activity {
    state: Mutex<State>,
}

struct State {
    call: Option<CallLog>,
    returned: Vec<Begun>,
    items_read: Option<usize>,
}

impl Activity {
    pub(super) fn new(log: &ActivityLog, identity: &JournalIdentity, capability: &str) -> Self {
        let who = cerebellum_core::reply_notes::RESULT_BIND
            .try_with(|bind| {
                Who::new(
                    identity,
                    bind.as_ref()
                        .and_then(|(_, facts)| facts.flow_id.as_deref()),
                )
            })
            .unwrap_or_else(|_| Who::new(identity, None));
        Self {
            state: Mutex::new(State {
                call: Some(CallLog::new(log, who, Code::new(capability))),
                returned: Vec::new(),
                items_read: None,
            }),
        }
    }

    pub(super) fn at_app(&self, identity: &str) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(call) = &state.call {
            call.at(Place::app(identity));
        }
    }

    pub(super) fn items_read(&self, count: usize) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .items_read = Some(count);
    }

    pub(super) fn begin(&self) -> Option<Begun> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.call.as_ref().map(CallLog::begin)
    }

    /// Keep a returned effect for the outcome of the whole call. A worker
    /// that never returns its guard drops it as unfinished.
    pub(super) fn returned(&self, effect: Begun) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.call.is_some() {
            state.returned.push(effect);
        }
    }

    pub(super) fn end(&self, outcome: &str) {
        let (call, effects, items) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            (
                state.call.take(),
                std::mem::take(&mut state.returned),
                state.items_read.take(),
            )
        };
        let how = Code::new(outcome);
        for effect in effects {
            effect.end(how.clone());
        }
        if let Some(call) = call {
            let items = items.map(Detail::ItemsRead);
            call.end(how, items.as_slice());
        }
    }
}

#[cfg(any(test, all(desktop_fixtures, target_os = "macos")))]
pub(super) fn test_identity() -> JournalIdentity {
    JournalIdentity {
        witness: cerebellum_core::dispatch_witness::DispatchWitness::detached(),
        principal: "prefrontal".into(),
        conversation_key: "desktop-test".into(),
        agent_project_id: "test-agent".into(),
        session_kind: cerebellum_core::identity::SessionKind::Primary,
        origin: Default::default(),
        computer_order: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn panic_and_cancellation_end_an_unreturned_desktop_effect() {
        let log = ActivityLog::in_memory();
        let identity = test_identity();
        let panic = {
            let call = Activity::new(&log, &identity, "computer.wait");
            tokio::spawn(async move {
                let _effect = call.begin().unwrap();
                panic!("effect panicked after beginning");
            })
        };
        assert!(panic.await.unwrap_err().is_panic());

        let (ready, started) = tokio::sync::oneshot::channel();
        let pending = {
            let call = Activity::new(&log, &identity, "computer.read_state");
            tokio::spawn(async move {
                let _effect = call.begin().unwrap();
                ready.send(()).unwrap();
                std::future::pending::<()>().await;
            })
        };
        started.await.unwrap();
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());

        assert!(log.flush(std::time::Duration::from_secs(1)));
        let log = log.lines();
        let lines: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 4, "{log}");
        for pair in lines.as_chunks::<2>().0 {
            assert_eq!(pair[0]["do"], "begin", "{log}");
            assert_eq!(pair[1]["do"], "end", "{log}");
            assert_eq!(pair[0]["id"], pair[1]["id"], "{log}");
            assert_eq!(pair[1]["how"], "not_finished", "{log}");
        }
    }
}
