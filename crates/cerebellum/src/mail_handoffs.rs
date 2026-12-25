//! Wait for the Apple Events admitted before a Mail permission was withdrawn.
//!
//! The person's rule is that a withdrawal is confirmed only after a draft or
//! email in its final step has been handed to Apple Mail. The rule covers the
//! Save of `create_draft` and the Send of `send` and of a reply, the events that
//! carry out what the person allowed. Each holds a [`Token`] from its last permission check until its native call
//! returns. A withdrawal waits for those tokens for a bounded time. If one is
//! still held then, the withdrawal is saved and refuses new calls, but nothing
//! may report it as complete, because that event can still go out.
//!
//! A native call that times out has returned, but Mail may still act on the
//! event it was given. Each withdrawal that was waiting for that call is
//! reported as unconfirmed once. A later one finds nothing left to wait for and
//! is confirmed.
//!
//! The events that build the message hold no token, and neither does the Save
//! with which `send` keeps Mail from leaving a draft of a sent email. They
//! recheck the ability grant before each write instead, so a withdrawal doesn't
//! wait for them. When the grant is gone, no more of them are sent, but Mail may
//! already have saved the unfinished message as a draft, and nothing can remove
//! it. The call's refusal says so.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{sync::watch, time::Instant};

use crate::email_rules::{matching::SendHandoff, shared::SharedAllow, Rule};

// Save and Send allow 600 ms for the Apple Event reply. Leave an extra 100 ms
// for the blocking thread to report the result.
const WAIT: Duration = Duration::from_millis(700);

#[cfg(target_os = "macos")]
const _: () = {
    use cerebellum_macos::apple_mail::{SAVE_TIMEOUT, SEND_TIMEOUT};
    assert!(SAVE_TIMEOUT.as_millis() + 100 <= WAIT.as_millis());
    assert!(SEND_TIMEOUT.as_millis() + 100 <= WAIT.as_millis());
};

/// The settings reply for an ability withdrawal that is saved but not settled.
pub(crate) fn unconfirmed_withdrawal() -> Value {
    json!({"outcome": "save_unconfirmed", "message": ACCESS_IS_OFF})
}

/// Said by an unsettled ability withdrawal, and beside the Mail row for as long
/// as the call is outstanding, so an app opened later shows the same sentence.
pub(crate) const ACCESS_IS_OFF: &str =
    "Access is off. Apple Mail may still finish an email or draft that was already handed to it.";

/// The settings reply for a saved rule that is not settled. The person added a
/// "Don't allow" rule or narrowed an Allow, so some access may still be on.
pub(crate) fn unconfirmed_rule() -> Value {
    json!({
        "outcome": "save_unconfirmed",
        "message": "The rule is saved. Apple Mail may still finish an email or draft that was already handed to it.",
    })
}

/// The `permissions.revoke` reply for a removed rule that is not settled.
/// Another rule may still allow the same email, so it doesn't say that access
/// is off.
pub(crate) fn unconfirmed_rule_removal() -> Value {
    json!({
        "outcome": "save_unconfirmed",
        "message": "The rule is removed. Apple Mail may still finish an email or draft that was already handed to it.",
    })
}

/// Whether the agent's call has been told that its Save or Send is uncertain.
/// This ends only the wait for a reply. It says nothing about whether the
/// native call returned, so a withdrawal must never treat it as settled.
#[derive(Clone)]
pub(crate) struct Signal(watch::Sender<bool>);

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
impl Default for Signal {
    fn default() -> Self {
        Self(watch::channel(false).0)
    }
}

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
impl Signal {
    pub(crate) fn is_unknown(&self) -> bool {
        *self.0.borrow()
    }

    pub(crate) async fn unknown(&self) {
        let _ = self.0.subscribe().wait_for(|unknown| *unknown).await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeCall {
    Outstanding,
    /// It gave up waiting for Mail's answer.
    TimedOut,
    /// It returned with an answer or any other error.
    #[cfg_attr(
        not(any(mail_command_worker, all(test, mail_reviewed))),
        allow(dead_code, reason = "only a build that can call Mail ends a call")
    )]
    Returned,
}

struct Entry {
    /// The ability whose permission let the call go ahead.
    ability: String,
    signal: Signal,
    /// Leaves `Outstanding` only when the native call has returned.
    call: watch::Sender<NativeCall>,
    /// What a Send is allowed to do. Saving a draft has no rule scope.
    send: Option<SendHandoff>,
    removed: Mutex<Removed>,
}

/// What a Send relies on and was removed while it is outstanding. Permissions
/// lists it until the call has returned.
#[derive(Clone, Default)]
struct Removed {
    rules: Vec<Rule>,
    /// Permissions that count on several computers.
    shared: Vec<SharedAllow>,
}

/// A token belongs to the blocking Apple Event sender, not the async task
/// waiting for its reply. Dropping the async task cannot end the handoff.
#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
pub(crate) struct Token(Arc<Entry>);

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
impl Token {
    /// End the handoff of a native call whose own result was a timeout.
    pub(crate) fn timed_out(self) {
        self.0.call.send_replace(NativeCall::TimedOut);
    }
}

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
impl Drop for Token {
    fn drop(&mut self) {
        self.0.call.send_if_modified(|call| {
            let outstanding = *call == NativeCall::Outstanding;
            if outstanding {
                *call = NativeCall::Returned;
            }
            outstanding
        });
    }
}

impl Entry {
    fn outstanding(&self) -> bool {
        *self.call.borrow() == NativeCall::Outstanding
    }
}

#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<String, Vec<Weak<Entry>>>>);

impl Registry {
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    pub(crate) fn register_for(
        &self,
        ability: &str,
        agent: &str,
        signal: Signal,
        send: Option<SendHandoff>,
    ) -> Token {
        let entry = Arc::new(Entry {
            ability: ability.into(),
            signal,
            call: watch::channel(NativeCall::Outstanding).0,
            send,
            removed: Mutex::default(),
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

    /// Register a call of the Mail commands.
    #[cfg(any(
        all(test, any(mail_command_worker, app_commands_reviewed)),
        all(feature = "desk-probe", target_os = "macos")
    ))]
    pub(crate) fn register(&self, agent: &str, signal: Signal, send: Option<SendHandoff>) -> Token {
        self.register_for(crate::ability::MAIL_DRAFTS, agent, signal, send)
    }

    /// Everything that the end of the agent itself waits for.
    pub(crate) fn for_agent(&self, agent: &str) -> Drain {
        self.snapshot(Some(agent), |_| true)
    }

    /// The calls that a withdrawal of this ability from the agent waits for.
    pub(crate) fn for_ability(&self, agent: &str, ability: &str) -> Drain {
        self.snapshot(Some(agent), |entry| entry.ability == ability)
    }

    #[cfg(all(test, app_commands_reviewed))]
    pub(crate) fn outstanding(&self, agent: &str) -> bool {
        !self.for_agent(agent).entries.is_empty()
    }

    /// Whether a Save or Send that this ability let the agent do hasn't returned
    /// yet.
    pub(crate) fn outstanding_for(&self, agent: &str, ability: &str) -> bool {
        !self.for_ability(agent, ability).entries.is_empty()
    }

    pub(crate) fn for_allow(&self, rule_id: &str) -> Drain {
        self.snapshot(None, |entry| {
            entry
                .send
                .as_ref()
                .is_some_and(|send| send.relies_on(rule_id))
        })
    }

    /// Keep a removed rule for [`Self::removed_rules`] until every outstanding
    /// Send that relies on it has returned. Returns whether there is one. The
    /// rule authorizes nothing: sends are only checked against stored rules.
    pub(crate) fn keep_listed(&self, rule: &Rule) -> bool {
        self.note_removed(&rule.rule_id, |removed| removed.rules.push(rule.clone()))
    }

    /// The same for a permission that counts on several computers.
    pub(crate) fn keep_shared_listed(&self, allow: &SharedAllow) -> bool {
        self.note_removed(&allow.id, |removed| removed.shared.push(allow.clone()))
    }

    fn note_removed(&self, id: &str, note: impl Fn(&mut Removed)) -> bool {
        let sends = self.for_allow(id).entries;
        for send in &sends {
            note(&mut send.removed.lock().unwrap_or_else(|e| e.into_inner()));
        }
        !sends.is_empty()
    }

    /// The removed rules that an outstanding Send relies on. Several Sends can
    /// name the same rule.
    pub(crate) fn removed_rules(&self) -> Vec<Rule> {
        let removed = self.removed().into_iter();
        removed.flat_map(|removed| removed.rules).collect()
    }

    pub(crate) fn removed_shared(&self) -> Vec<SharedAllow> {
        let removed = self.removed().into_iter();
        removed.flat_map(|removed| removed.shared).collect()
    }

    fn removed(&self) -> Vec<Removed> {
        let sends = self.snapshot(None, |_| true).entries;
        let removed = |send: &Arc<Entry>| {
            send.removed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        };
        sends.iter().map(removed).collect()
    }

    /// The Sends that `matches` picks by what they are allowed to do.
    pub(crate) fn sends(&self, matches: impl Fn(&SendHandoff) -> bool) -> Drain {
        self.snapshot(None, |entry| entry.send.as_ref().is_some_and(&matches))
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
            // Another withdrawal's wait can keep the entry of an ended call.
            .filter(|entry| entry.outstanding() && matches(entry))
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
    /// Every captured native call has returned, none of them by timing out.
    Settled,
    /// The wait ran out with a native call still outstanding, or a captured
    /// call timed out. Mail may still act on that event, so this withdrawal
    /// cannot be reported as complete.
    Unsettled,
}

pub(crate) struct Drain {
    entries: Vec<Arc<Entry>>,
    cutoff: Instant,
}

/// Whether any of the calls timed out, once all of them have returned.
async fn any_timed_out(entries: Vec<Arc<Entry>>) -> bool {
    let mut timed_out = false;
    for entry in entries {
        timed_out |= entry
            .call
            .subscribe()
            .wait_for(|call| *call != NativeCall::Outstanding)
            .await
            .is_ok_and(|call| *call == NativeCall::TimedOut);
    }
    timed_out
}

impl Drain {
    /// Resolves once every captured call has returned, however long that
    /// takes. `None` when nothing was captured.
    pub(crate) fn returned(&self) -> Option<impl Future<Output = ()> + Send + 'static> {
        let ended = (!self.entries.is_empty()).then(|| any_timed_out(self.entries.clone()))?;
        Some(async move {
            ended.await;
        })
    }

    /// Wait up to the cutoff. When it passes, each affected agent's call is
    /// told its result is uncertain, but the call itself stays outstanding: a
    /// later withdrawal waits for it again.
    pub(crate) async fn wait(self) -> Settlement {
        if self.entries.is_empty() {
            return Settlement::Settled;
        }
        let ended = any_timed_out(self.entries.clone());
        match tokio::time::timeout_at(self.cutoff, ended).await {
            Ok(false) => return Settlement::Settled,
            Ok(true) => return Settlement::Unsettled,
            Err(_) => {}
        }
        for entry in &self.entries {
            if entry.outstanding() {
                entry.signal.0.send_replace(true);
            }
        }
        Settlement::Unsettled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Approvals drops a message that breaks one of these rules, and the
    /// person then sees none.
    #[test]
    fn every_unconfirmed_message_is_one_that_approvals_passes_on() {
        let bidirectional = |c: char| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        for reply in [
            unconfirmed_rule_removal(),
            unconfirmed_withdrawal(),
            unconfirmed_rule(),
        ] {
            let message = reply["message"].as_str().unwrap();
            assert!((1..=200).contains(&message.chars().count()), "{message}");
            assert_eq!(message.trim(), message);
            let refused = |c: char| {
                c.is_control() || bidirectional(c) || matches!(c, '\u{2028}' | '\u{2029}')
            };
            assert!(!message.contains(refused), "{message}");
        }
    }
}
