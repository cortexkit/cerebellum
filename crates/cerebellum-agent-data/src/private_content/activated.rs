//! Labels made effective by activated agent moves.
//!
//! A version 3 agent-data move checkpoint records, per agent, the label
//! categories that activated moves brought here (`activated`). They are as
//! permanent as the agent's own `agents` labels in the label file, but they
//! live only in the checkpoint: this store keeps a copy in memory, beside
//! its document, and never writes it to the label file.
//!
//! The agent-data participant replaces the copy while it holds its
//! checkpoint lock: at startup, after reading or committing a checkpoint on
//! an agent-data request, and when a privacy query retries a failed read.
//! An unreadable image or a pending change to the view closes queries until
//! the participant can publish a durable view again.
//!
//! Answers and move snapshots combine the two permanent sets, so an
//! activated `Unattributed` closes a query exactly as a stored one does.

use super::*;

/// Label categories per agent ID.
pub(crate) type Activated = BTreeMap<String, BTreeSet<Source>>;

impl PrivateContent {
    /// Replace the activated labels. `None` closes the privacy barrier while
    /// the checkpoint can't supply a trusted view.
    pub(crate) fn publish_activated(&self, view: Option<Activated>) {
        let previous = std::mem::replace(&mut self.state.lock().unwrap().activated, view);
        drop(previous);
    }

    pub(crate) fn activated_view_unavailable(&self) -> bool {
        self.state.lock().unwrap().activated.is_none()
    }
}

impl State {
    /// The agent's permanent labels: those an older move applied to the
    /// label file, together with those activated moves made effective.
    pub(super) fn permanent_labels(&self, agent: &str) -> BTreeSet<Source> {
        let mut labels = self.document.agents.get(agent).cloned().unwrap_or_default();
        if let Some(activated) = self.activated.as_ref().and_then(|view| view.get(agent)) {
            labels.extend(activated);
        }
        labels
    }
}
