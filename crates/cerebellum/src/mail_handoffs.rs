//! Wait for the Apple Events admitted before a Mail permission was withdrawn.

#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
use std::sync::Arc;
use std::{
    collections::HashMap,
    sync::{Mutex, Weak},
    time::Duration,
};

use tokio::{sync::watch, time::Instant};

use crate::email_rules::{matching::CoveredSend, Rule};

// Save and Send allow 600 ms for the Apple Event reply. Leave an extra 100 ms
// for the blocking thread to report the result.
const WAIT: Duration = Duration::from_millis(700);

#[cfg(target_os = "macos")]
const _: () = {
    use cerebellum_macos::apple_mail::{SAVE_TIMEOUT, SEND_TIMEOUT};
    assert!(SAVE_TIMEOUT.as_millis() + 100 <= WAIT.as_millis());
    assert!(SEND_TIMEOUT.as_millis() + 100 <= WAIT.as_millis());
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    InFlight,
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    Finished,
    Unknown,
}

#[derive(Clone)]
pub(crate) struct Signal(watch::Sender<State>);

#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
impl Default for Signal {
    fn default() -> Self {
        Self(watch::channel(State::InFlight).0)
    }
}

#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
impl Signal {
    pub(crate) fn is_unknown(&self) -> bool {
        *self.0.borrow() == State::Unknown
    }

    pub(crate) async fn unknown(&self) {
        let _ = self
            .0
            .subscribe()
            .wait_for(|state| *state == State::Unknown)
            .await;
    }
}

struct Entry {
    signal: Signal,
    covered: Option<CoveredSend>,
}

/// A token belongs to the blocking Apple Event sender, not the async task
/// waiting for its reply. Dropping the async task cannot end the handoff.
#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
pub(crate) struct Token(Arc<Entry>);

#[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
impl Drop for Token {
    fn drop(&mut self) {
        self.0.signal.0.send_if_modified(|state| {
            if *state != State::InFlight {
                return false;
            }
            *state = State::Finished;
            true
        });
    }
}

#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<String, Vec<Weak<Entry>>>>);

impl Registry {
    #[cfg(any(mail_command_worker, all(test, app_commands_reviewed)))]
    pub(crate) fn register(
        &self,
        agent: &str,
        signal: Signal,
        covered: Option<CoveredSend>,
    ) -> Token {
        let entry = Arc::new(Entry { signal, covered });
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
                .covered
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
            entry.covered.as_ref().is_some_and(|send| {
                replaced_allow.is_some_and(|id| send.relies_on(id))
                    || created.iter().any(|rule| send.blocked_by(rule))
            })
        })
    }

    pub(crate) fn covered(&self) -> Drain {
        self.snapshot(None, |entry| entry.covered.is_some())
    }

    // Capture only handoffs already admitted, while still holding the guard
    // that published the permission change. A later grant can admit new work
    // without extending this wait.
    fn snapshot(&self, agent: Option<&str>, matches: impl Fn(&Entry) -> bool) -> Drain {
        let agents = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let signals = agents
            .iter()
            .filter(|(id, _)| agent.is_none_or(|agent| *id == agent))
            .flat_map(|(_, entries)| entries)
            .filter_map(Weak::upgrade)
            .filter(|entry| matches(entry))
            .map(|entry| entry.signal.clone())
            .collect();
        Drain {
            signals,
            cutoff: Instant::now() + WAIT,
        }
    }
}

pub(crate) struct Drain {
    signals: Vec<Signal>,
    cutoff: Instant,
}

impl Drain {
    pub(crate) async fn wait(self) {
        if self.signals.is_empty() {
            return;
        }
        let settled = async {
            for signal in &self.signals {
                let _ = signal
                    .0
                    .subscribe()
                    .wait_for(|state| *state != State::InFlight)
                    .await;
            }
        };
        if tokio::time::timeout_at(self.cutoff, settled).await.is_err() {
            for signal in &self.signals {
                signal.0.send_if_modified(|state| {
                    if *state != State::InFlight {
                        return false;
                    }
                    *state = State::Unknown;
                    true
                });
            }
        }
    }
}
