use std::{collections::VecDeque, sync::Mutex};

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
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce)
            .map_err(|_| std::io::Error::other("could not name ability use report"))?;
        Ok(Self {
            kind,
            package: package.into(),
            incarnation: incarnation.into(),
            agent_id: agent_id.into(),
            request_key: format!("{:032x}", u128::from_be_bytes(nonce)),
        })
    }
}

#[derive(Default)]
pub(crate) struct Intents {
    state: Mutex<(VecDeque<Intent>, bool)>,
    pub(crate) ready: tokio::sync::Notify,
}

impl Intents {
    pub(super) fn mark_dirty(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1 = true;
        self.ready.notify_one();
    }

    pub(super) fn enqueue(&self, intent: &Intent) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .0
            .iter()
            .any(|entry| entry.request_key == intent.request_key)
        {
            return;
        }
        if state.0.len() == CAPACITY {
            state.1 = true;
        } else {
            state.0.push_back(intent.clone());
        }
        self.ready.notify_one();
    }

    #[cfg(test)]
    pub(super) fn queued(&self) -> Vec<Intent> {
        self.state.lock().unwrap().0.iter().cloned().collect()
    }
}
