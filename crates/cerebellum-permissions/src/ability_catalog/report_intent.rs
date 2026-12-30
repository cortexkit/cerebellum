use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize};

const CAPACITY: usize = 256;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum Kind {
    Set,
    Clear,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Intent {
    pub(crate) kind: Kind,
    pub(crate) package: String,
    pub(crate) incarnation: String,
    pub(crate) agent_id: String,
    pub(crate) request_key: String,
}

impl Intent {
    pub(super) fn new(
        kind: Kind,
        package: &str,
        incarnation: &str,
        agent_id: &str,
    ) -> std::io::Result<Self> {
        Ok(Self {
            kind,
            package: package.into(),
            incarnation: incarnation.into(),
            agent_id: agent_id.into(),
            request_key: request_key()?,
        })
    }
}

pub(super) fn request_key() -> std::io::Result<String> {
    let mut nonce = [0; 16];
    getrandom::getrandom(&mut nonce)
        .map_err(|_| std::io::Error::other("could not name ability use report"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(nonce)))
}

#[derive(Default)]
struct State {
    queue: VecDeque<(u64, Intent)>,
    sequence: u64,
    dirty: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Intents {
    state: Mutex<State>,
    ready: tokio::sync::Notify,
}

impl Intents {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn changed(&self) {
        self.lock().sequence += 1;
        self.ready.notify_one();
    }

    pub(super) fn mark_dirty(&self) {
        let mut state = self.lock();
        state.sequence += 1;
        state.dirty = Some(state.sequence);
        self.ready.notify_one();
    }

    pub(super) fn enqueue(&self, intent: &Intent) {
        let mut state = self.lock();
        if state
            .queue
            .iter()
            .any(|(_, entry)| entry.request_key == intent.request_key)
        {
            return;
        }
        state.sequence += 1;
        let sequence = state.sequence;
        if state.queue.len() == CAPACITY {
            state.dirty = Some(sequence);
        } else {
            state.queue.push_back((sequence, intent.clone()));
        }
        self.ready.notify_one();
    }

    pub(super) fn sequence(&self) -> u64 {
        self.lock().sequence
    }

    pub(super) async fn after(&self, sequence: u64) {
        while self.sequence() == sequence {
            self.ready.notified().await;
        }
    }

    pub(super) fn dirty(&self) -> bool {
        self.lock().dirty.is_some()
    }

    // Keep the dirty flag without advancing the sequence, so a failed report
    // cannot schedule its own retry.
    pub(super) fn retry_later(&self) {
        let mut state = self.lock();
        state.dirty = Some(state.sequence);
    }

    pub(super) fn cover_through(&self, sequence: u64) {
        self.lock().queue.retain(|(n, _)| *n > sequence);
    }

    pub(super) fn synced_through(&self, sequence: u64) {
        let mut state = self.lock();
        if state.dirty.is_some_and(|n| n <= sequence) {
            state.dirty = None;
        }
    }

    pub(super) fn take_through(&self, sequence: u64) -> Option<Intent> {
        let mut state = self.lock();
        if state.queue.front().is_some_and(|(n, _)| *n <= sequence) {
            return state.queue.pop_front().map(|(_, intent)| intent);
        }
        None
    }

    #[cfg(any(test, permission_fixtures))]
    pub(super) fn queued(&self) -> Vec<Intent> {
        self.lock()
            .queue
            .iter()
            .map(|(_, intent)| intent.clone())
            .collect()
    }
}
