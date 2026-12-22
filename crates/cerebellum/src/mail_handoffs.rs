//! Wait for the Apple Events admitted before a Mail permission was withdrawn.
//!
//! The person's rule is that a withdrawal is confirmed only after a draft or
//! email in its final step has been handed to Apple Mail. The rule covers the
//! Save and Send events, the only ones that create a draft or send an email.
//! Each holds a [`Token`] from its last permission check until its native call
//! returns. A withdrawal waits for those tokens for a bounded time. If one is
//! still held then, the withdrawal is saved and refuses new calls, but nothing
//! may report it as complete, because that event can still go out.
//!
//! The events that build the unsaved message hold no token. They recheck the
//! ability grant before each write instead, and the message is deleted when the
//! grant is gone, so a withdrawal doesn't wait for them.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{sync::watch, time::Instant};

use crate::email_rules::{matching::SendHandoff, Rule};

// Save and Send allow 600 ms for the Apple Event reply. Leave an extra 100 ms
// for the blocking thread to report the result.
const WAIT: Duration = Duration::from_millis(700);

#[cfg(target_os = "macos")]
const _: () = {
    use cerebellum_macos::apple_mail::{SAVE_TIMEOUT, SEND_TIMEOUT};
    assert!(SAVE_TIMEOUT.as_millis() + 100 <= WAIT.as_millis());
    assert!(SEND_TIMEOUT.as_millis() + 100 <= WAIT.as_millis());
};

/// The settings reply for a withdrawal that is saved but not settled.
pub(crate) fn unconfirmed_withdrawal() -> Value {
    json!({
        "outcome": "save_unconfirmed",
        "message": "Access is off. Apple Mail may still finish an email or draft that was already handed to it.",
    })
}

/// The settings reply for a saved rule that is not settled. The person added a
/// "Don't allow" rule or narrowed an Allow, so some access may still be on.
pub(crate) fn unconfirmed_rule() -> Value {
    json!({
        "outcome": "save_unconfirmed",
        "message": "The rule is saved. Apple Mail may still finish an email or draft that was already handed to it.",
    })
}

/// Whether the agent's call has been told that its Save or Send is uncertain.
/// This ends only the wait for a reply. It says nothing about whether the
/// native call returned, so a withdrawal must never treat it as settled.
#[derive(Clone)]
pub(crate) struct Signal(watch::Sender<bool>);

#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
impl Default for Signal {
    fn default() -> Self {
        Self(watch::channel(false).0)
    }
}

#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
impl Signal {
    pub(crate) fn is_unknown(&self) -> bool {
        *self.0.borrow()
    }

    pub(crate) async fn unknown(&self) {
        let _ = self.0.subscribe().wait_for(|unknown| *unknown).await;
    }
}

struct Entry {
    signal: Signal,
    /// Set only when the native call has returned.
    returned: watch::Sender<bool>,
    /// What a Send is allowed to do. Saving a draft has no rule scope.
    send: Option<SendHandoff>,
}

/// A token belongs to the blocking Apple Event sender, not the async task
/// waiting for its reply. Dropping the async task cannot end the handoff.
#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
pub(crate) struct Token(Arc<Entry>);

#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
impl Drop for Token {
    fn drop(&mut self) {
        self.0.returned.send_replace(true);
    }
}

#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<String, Vec<Weak<Entry>>>>);

impl Registry {
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    pub(crate) fn register(&self, agent: &str, signal: Signal, send: Option<SendHandoff>) -> Token {
        let entry = Arc::new(Entry {
            signal,
            returned: watch::channel(false).0,
            send,
        });
        let mut agents = self.0.lock().unwrap_or_else(|error| error.into_inner());
        agents.retain(|_, entries| {
            entries.retain(|entry| entry.strong_count() != 0);
            !entries.is_empty()
        });
        agents
            .entry(agent.into())
            .or_default()
            .push(Arc::downgrade(&entry));
        Token(entry)
    }

    pub(crate) fn for_agent(&self, agent: &str) -> Drain {
        self.snapshot(Some(agent), |_| true)
    }

    pub(crate) fn for_allow(&self, rule_id: &str) -> Drain {
        self.snapshot(None, |entry| {
            entry
                .send
                .as_ref()
                .is_some_and(|send| send.relies_on(rule_id))
        })
    }

    pub(crate) fn for_rule_save(
        &self,
        agent: &str,
        replaced_allow: Option<&str>,
        created: &[Rule],
    ) -> Drain {
        self.snapshot(Some(agent), |entry| {
            entry.send.as_ref().is_some_and(|send| {
                replaced_allow.is_some_and(|id| send.relies_on(id))
                    || created.iter().any(|rule| send.blocked_by(rule))
            })
        })
    }

    /// Every Send that went ahead under an Allow. A Send the person approved
    /// once relies on no Allow, so withdrawing Allows doesn't wait for it.
    pub(crate) fn covered(&self) -> Drain {
        self.snapshot(None, |entry| {
            entry.send.as_ref().is_some_and(SendHandoff::covered)
        })
    }

    // Capture only handoffs already admitted, while still holding the guard
    // that published the permission change. A later grant can admit new work
    // without extending this wait.
    fn snapshot(&self, agent: Option<&str>, matches: impl Fn(&Entry) -> bool) -> Drain {
        let agents = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let entries = agents
            .iter()
            .filter(|(id, _)| agent.is_none_or(|agent| *id == agent))
            .flat_map(|(_, entries)| entries)
            .filter_map(Weak::upgrade)
            .filter(|entry| matches(entry))
            .collect();
        Drain {
            entries,
            cutoff: Instant::now() + WAIT,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
#[must_use = "an unsettled withdrawal must not be confirmed"]
pub(crate) enum Settlement {
    /// Every captured native call has returned.
    Settled,
    /// The wait ran out with a native call still outstanding. Its event can
    /// still reach Mail, so the withdrawal cannot be reported as complete.
    Unsettled,
}

pub(crate) struct Drain {
    entries: Vec<Arc<Entry>>,
    cutoff: Instant,
}

async fn all_returned(entries: Vec<Arc<Entry>>) {
    for entry in entries {
        let _ = entry
            .returned
            .subscribe()
            .wait_for(|returned| *returned)
            .await;
    }
}

impl Drain {
    /// Resolves once every captured call has returned, however long that
    /// takes. `None` when nothing was captured.
    pub(crate) fn returned(&self) -> Option<impl Future<Output = ()> + Send + 'static> {
        (!self.entries.is_empty()).then(|| all_returned(self.entries.clone()))
    }

    /// Wait up to the cutoff. When it passes, each affected agent's call is
    /// told its result is uncertain, but the call itself stays outstanding: a
    /// later withdrawal waits for it again.
    pub(crate) async fn wait(self) -> Settlement {
        if self.entries.is_empty() {
            return Settlement::Settled;
        }
        let returned = all_returned(self.entries.clone());
        if tokio::time::timeout_at(self.cutoff, returned).await.is_ok() {
            return Settlement::Settled;
        }
        for entry in &self.entries {
            if !*entry.returned.borrow() {
                entry.signal.0.send_replace(true);
            }
        }
        Settlement::Unsettled
    }
}
