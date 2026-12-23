//! What happens when the screen locks while a call is already running.
//!
//! `serve` refuses a call that starts on a locked screen, but the person can
//! lock it at any moment after that, and a locked screen can hide every
//! application's interface. So a running call looks again at the boundaries it
//! already has: before each input it sends (its dispatch gate) and before it
//! uses what it read. There is no timer or subscription; between two
//! boundaries nothing is sent, so nothing needs to notice the lock sooner.
//!
//! A state that cannot be read never counts as locked here, as at the start
//! of a call. Windows' own reader already answers "locked" for a console
//! session it cannot read, so that system stays fail-closed.
//!
//! What one check costs: on macOS one short round trip to the window server;
//! on Windows two calls inside this process and one query to the session
//! service; on Linux a non-blocking look at the reading that the call's last
//! session check published, because every Linux read and post already asks the
//! session manager itself.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cerebellum_computer::audit::ComputerCapability;
use cerebellum_computer::dispatch::MutationGate;
use serde_json::{json, Value};

use super::{screen_locked_reply, SCREEN_LOCKED_REMEDY, STATE_TEXT_FIELD};

/// Reads the platform's screen-lock state now; `None` when it is unknown.
pub(super) type LockReader = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

/// One call's view of the screen lock. Clones share what they saw.
#[derive(Clone, Default)]
pub(crate) struct ScreenWatch {
    /// `None` for work served outside a call, which has no plane to ask.
    read: Option<LockReader>,
    /// Kept once a check finds the screen locked: a call that crossed a lock
    /// stops even if the person unlocks again at once, because what it read
    /// before the lock may no longer be what is there.
    seen: Arc<AtomicBool>,
    /// Set when one of this call's gates let a mutation begin. An action
    /// passes its gate right before the journal records it as sent, so while
    /// this is unset nothing can have reached an application.
    mutation_begun: Arc<AtomicBool>,
}

impl ScreenWatch {
    pub(super) fn new(read: LockReader) -> Self {
        Self {
            read: Some(read),
            seen: Arc::default(),
            mutation_begun: Arc::default(),
        }
    }

    /// Whether the screen is locked now, or was at an earlier check of this
    /// call.
    pub(super) fn locked(&self) -> bool {
        if self.seen() {
            return true;
        }
        let locked = self.read.as_ref().is_some_and(|read| read() == Some(true));
        if locked {
            self.seen.store(true, Ordering::SeqCst);
        }
        locked
    }

    /// Whether any check of this call found the screen locked, without
    /// asking the platform again.
    pub(super) fn seen(&self) -> bool {
        self.seen.load(Ordering::SeqCst)
    }

    /// `gate`, closed as well while the screen is locked.
    pub(super) fn guard(&self, gate: Arc<dyn MutationGate>) -> Arc<dyn MutationGate> {
        if self.read.is_none() {
            return gate;
        }
        Arc::new(LockGate {
            call: gate,
            screen: self.clone(),
        })
    }
}

/// A call's dispatch gate that also refuses once the screen is locked. Every
/// action asks its gate before each mutation and between the posts of a
/// sequence, and stops there exactly as a cancelled action does, releasing
/// any key or button it holds.
struct LockGate {
    call: Arc<dyn MutationGate>,
    screen: ScreenWatch,
}

impl MutationGate for LockGate {
    fn begin_mutation(&self) -> bool {
        // Asked first: the inner gate records that a mutation may have begun,
        // which would be untrue of one the lock stops.
        let begun = !self.screen.locked() && self.call.begin_mutation();
        if begun {
            self.screen.mutation_begun.store(true, Ordering::SeqCst);
        }
        begun
    }

    fn stopped(&self) -> bool {
        self.call.stopped() || self.screen.locked()
    }
}

/// Outcomes that stay as they are when the screen locked during the call:
/// they already say what reached the application, or something the person has
/// to be told first.
const STANDING_OUTCOMES: [&str; 11] = [
    "completed",
    "delivery_unconfirmed",
    "restore_failed",
    "held_state_unknown",
    "audit_unavailable",
    "dispatch_outcome_unknown",
    "launched",
    "launched_no_window",
    "already_running",
    "user_seized_control",
    "state_changed_by_person",
];

/// Refusals that can come from nothing more than reading or posting to an
/// application whose interface the locked screen hides. One of these is worth
/// a last look at the lock before it is given as the reason.
const REFUSED_BY_READING: [&str; 6] = [
    "stale_element",
    "secure_field_refused",
    "targets_unreadable",
    "target_not_frontmost",
    "observer_unavailable",
    "dispatch_failed",
];

const LOCKED_BEFORE_SENDING: &str = "The screen locked before anything was sent, so nothing was \
     done.";
const LOCKED_WHILE_RUNNING: &str = "The screen locked while this action was running, so it \
     stopped. Some input may already have reached the app; read its state once the screen is \
     unlocked, before trying again.";
const LOCKED_AFTERWARDS: &str = "The screen locked while this action was running; nothing more \
     was sent or read after that.";
const LOCKED_WHILE_OPENING: &str = "The screen locked while the app was opening, so whether it \
     has a window yet may not be known.";
const LOCKED_WHILE_WAITING: &str = "The screen locked while this wait was running, so the wait \
     stopped and what it last read was not used.";

/// The reply of a wait that the screen lock ended. It carries no reading and
/// no predicate, so nothing taken across the lock is passed on.
pub(super) fn wait_reply(attempts: u64) -> Value {
    let mut reply = screen_locked_reply();
    reply["attempts"] = json!(attempts);
    reply["remedy"] = json!(format!("{LOCKED_WHILE_WAITING} {SCREEN_LOCKED_REMEDY}"));
    reply
}

/// Make the reply of a call the screen lock interrupted say so.
///
/// A result that stands gets one line about the lock. A refusal that the lock
/// caused becomes `screen_locked`, and says whether anything was sent before
/// it: only a reply that is certain nothing was posted says that nothing was
/// done.
pub(super) fn settle_reply(
    capability: ComputerCapability,
    screen: &ScreenWatch,
    reply: &mut Value,
) {
    let outcome = reply["outcome"].as_str().unwrap_or_default().to_owned();
    if outcome != "screen_locked" {
        if STANDING_OUTCOMES.contains(&outcome.as_str()) {
            if screen.seen() {
                add_note(capability, reply);
            }
            return;
        }
        let reported = reply["reason"] == "screen_locked";
        let caused = reported
            || screen.seen()
            || (REFUSED_BY_READING.contains(&outcome.as_str()) && screen.locked());
        if !caused {
            return;
        }
        convert(capability, screen, &outcome, reply);
    }
    say_which_steps_ran(reply);
}

fn add_note(capability: ComputerCapability, reply: &mut Value) {
    let note = if capability == ComputerCapability::OpenApp {
        LOCKED_WHILE_OPENING
    } else {
        LOCKED_AFTERWARDS
    };
    // Settled once where the action ends and once where the call does.
    let field = if reply[STATE_TEXT_FIELD].is_string() {
        STATE_TEXT_FIELD
    } else {
        "remedy"
    };
    let text = reply[field].as_str().unwrap_or_default();
    if text.contains(note) {
        return;
    }
    reply[field] = json!(match (text.is_empty(), field == STATE_TEXT_FIELD) {
        (true, true) => format!("{note}\n"),
        (true, false) => note.to_owned(),
        (false, true) => format!("{}\n{note}\n", text.trim_end_matches('\n')),
        (false, false) => format!("{text} {note}"),
    });
}

/// Whether it is certain that a refused call sent nothing.
///
/// The outcome word alone doesn't show it. An application can close the
/// window of the button it was asked to press and then answer that the
/// element is gone, and a post that failed after it started can still have
/// gone out. Such a refusal counts only when no action of the call had begun.
fn sent_nothing(
    capability: ComputerCapability,
    screen: &ScreenWatch,
    outcome: &str,
    reply: &Value,
) -> bool {
    // Set by the layer that stopped, which knows how far it got.
    if reply["effect_status"] == "not_dispatched" || reply["detail"]["dispatched"] == false {
        return true;
    }
    // Reads pass the gate too, to front an application or take a picture,
    // but they have no input to send.
    let only_reads = matches!(
        capability,
        ComputerCapability::ReadState | ComputerCapability::ListApps | ComputerCapability::Wait
    );
    if !only_reads && screen.mutation_begun.load(Ordering::SeqCst) {
        return false;
    }
    (outcome == "cancelled" && reply["posts_returned"] == 0)
        || matches!(
            outcome,
            "stale_element" | "secure_field_refused" | "targets_unreadable"
        )
}

fn convert(capability: ComputerCapability, screen: &ScreenWatch, outcome: &str, reply: &mut Value) {
    let held = match (
        reply["reason"].as_str(),
        reply["detail"]["held_state"].as_str(),
    ) {
        (Some("caller_interrupted_held_input_released"), _) | (_, Some("released")) => {
            " Any key or button it was holding was released."
        }
        (Some("caller_interrupted_held_state_unknown"), _) | (_, Some("unknown")) => {
            " A key or button it was holding may still be down."
        }
        _ => "",
    };
    let posts = reply["posts_returned"].as_u64();
    let nothing_sent = sent_nothing(capability, screen, outcome, reply)
        && held.is_empty()
        && posts.unwrap_or(0) == 0;
    // A shortcut that was already pressed names its keys; keep that.
    let keys_sent = reply["remedy"]
        .as_str()
        .and_then(super::keystrokes::keys_sent_in)
        .map(|sent| format!("{sent} "))
        .unwrap_or_default();
    let said = if nothing_sent {
        LOCKED_BEFORE_SENDING
    } else {
        LOCKED_WHILE_RUNNING
    };
    reply["remedy"] = json!(format!("{keys_sent}{said}{held} {SCREEN_LOCKED_REMEDY}"));
    reply["outcome"] = json!("screen_locked");
    reply["reason"] = json!("screen_locked");
    if reply["detail"]["reason"].is_string() {
        reply["detail"]["reason"] = json!("screen_locked");
    }
}

/// A batch of presses that the lock stopped part-way must not read as though
/// nothing was pressed: its own `steps` list the presses that were made.
fn say_which_steps_ran(reply: &mut Value) {
    let done = reply["steps"].as_array().map_or(0, |steps| {
        steps
            .iter()
            .filter(|step| step["outcome"] == "completed")
            .count()
    });
    if done > 0 {
        let steps = if done == 1 { "step was" } else { "steps were" };
        reply["remedy"] = json!(format!(
            "The screen locked after {done} {steps} done, so the batch stopped. Read the app's \
             state once the screen is unlocked, before pressing the rest. {SCREEN_LOCKED_REMEDY}"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A watch whose platform answers `states` in turn, then the last again.
    fn watch(states: &'static [Option<bool>]) -> (ScreenWatch, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let read = move || {
            let index = counted.fetch_add(1, Ordering::SeqCst);
            states[index.min(states.len() - 1)]
        };
        (ScreenWatch::new(Arc::new(read)), reads)
    }

    fn locked_watch() -> ScreenWatch {
        let (watch, _) = watch(&[Some(true)]);
        assert!(watch.locked());
        watch
    }

    #[test]
    fn an_unknown_state_is_not_a_lock_and_a_lock_is_remembered() {
        let (watch, reads) = watch(&[None, Some(false), Some(true), Some(false)]);
        assert!(!watch.locked());
        assert!(!watch.locked());
        assert!(!watch.seen());
        assert!(watch.locked());
        assert!(watch.locked(), "an unlock does not restart a stopped call");
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_gate_the_lock_closes_never_records_a_mutation() {
        struct Counting(AtomicUsize);
        impl MutationGate for Counting {
            fn begin_mutation(&self) -> bool {
                self.0.fetch_add(1, Ordering::SeqCst);
                true
            }
            fn stopped(&self) -> bool {
                false
            }
        }
        let (watch, _) = watch(&[Some(false), Some(false), Some(true)]);
        let call = Arc::new(Counting(AtomicUsize::new(0)));
        let gate = watch.guard(call.clone());
        assert!(gate.begin_mutation());
        assert!(!gate.stopped());
        assert!(gate.stopped());
        assert!(!gate.begin_mutation());
        assert_eq!(call.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_a_reply_certain_of_it_says_that_nothing_was_sent() {
        for (mut reply, sent) in [
            (
                json!({"outcome": "cancelled", "posts_returned": 0,
                    "reason": "caller_interrupted_none_held"}),
                false,
            ),
            (
                json!({"outcome": "action_deadline_exceeded",
                    "detail": {"dispatched": false, "step": "dispatch"}}),
                false,
            ),
            (json!({"outcome": "stale_element"}), false),
            (
                json!({"outcome": "cancelled", "posts_returned": 3,
                    "reason": "caller_interrupted_none_held"}),
                true,
            ),
            (json!({"outcome": "synthetic_unavailable"}), true),
        ] {
            settle_reply(ComputerCapability::Keys, &locked_watch(), &mut reply);
            assert_eq!(reply["outcome"], "screen_locked", "{reply}");
            assert_eq!(reply["reason"], "screen_locked", "{reply}");
            let remedy = reply["remedy"].as_str().unwrap();
            assert_eq!(remedy.contains("nothing was done"), !sent, "{reply}");
            assert_eq!(remedy.contains("may already have reached"), sent, "{reply}");
        }
    }

    #[test]
    fn a_refusal_after_the_action_was_sent_never_says_that_nothing_was_done() {
        let refusals = || {
            [
                // An app that closed the pressed button's window can answer
                // that the element is gone.
                json!({"outcome": "stale_element"}),
                // A Linux key post that failed after it started.
                json!({"outcome": "secure_field_refused", "reason": "focus_unreadable",
                    "posts_returned": 0, "effect_status": "effect_indeterminate",
                    "detail": {"held_state": "none_held"}}),
                json!({"outcome": "targets_unreadable"}),
                json!({"outcome": "cancelled", "posts_returned": 0}),
            ]
        };
        for sent in [false, true] {
            for mut reply in refusals() {
                let (watch, _) = watch(&[Some(false), Some(true)]);
                if sent {
                    let gate = watch.guard(Arc::new(super::super::quarantine::ArbiterGate(None)));
                    assert!(gate.begin_mutation());
                }
                while !watch.locked() {}
                settle_reply(ComputerCapability::PressElement, &watch, &mut reply);
                let remedy = reply["remedy"].as_str().unwrap();
                assert_eq!(remedy.contains("nothing was done"), !sent, "{reply}");
                assert_eq!(
                    remedy.contains("read its state once the screen is unlocked"),
                    sent,
                    "{reply}"
                );
            }
        }
    }

    /// Reading an application can pass the gate without sending it anything.
    #[test]
    fn a_read_that_passed_the_gate_still_sent_nothing() {
        let (watch, _) = watch(&[Some(false), Some(true)]);
        let gate = watch.guard(Arc::new(super::super::quarantine::ArbiterGate(None)));
        assert!(gate.begin_mutation());
        assert!(!gate.begin_mutation());
        let mut reply = json!({"outcome": "targets_unreadable"});
        settle_reply(ComputerCapability::ReadState, &watch, &mut reply);
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains("nothing was done"), "{reply}");
    }

    #[test]
    fn released_and_unknown_held_input_is_said() {
        for (reason, said) in [
            ("caller_interrupted_held_input_released", "was released"),
            ("caller_interrupted_held_state_unknown", "may still be down"),
        ] {
            let mut reply = json!({"outcome": "cancelled", "posts_returned": 1, "reason": reason});
            settle_reply(
                ComputerCapability::TakeoverDrag,
                &locked_watch(),
                &mut reply,
            );
            assert!(reply["remedy"].as_str().unwrap().contains(said), "{reply}");
        }
    }

    #[test]
    fn a_result_that_stands_gets_one_line_however_often_it_is_settled() {
        for mut reply in [
            json!({"outcome": "completed", "state_text": "No change seen.\n"}),
            json!({"outcome": "completed"}),
            json!({"outcome": "restore_failed", "remedy": "Tell the person."}),
        ] {
            let outcome = reply["outcome"].clone();
            settle_reply(ComputerCapability::Type, &locked_watch(), &mut reply);
            settle_reply(ComputerCapability::Type, &locked_watch(), &mut reply);
            assert_eq!(reply["outcome"], outcome);
            assert_eq!(reply.to_string().matches("The screen locked").count(), 1);
        }
    }

    #[test]
    fn an_unlocked_screen_changes_no_reply() {
        for reply in [
            json!({"outcome": "completed", "state_text": "No change seen.\n"}),
            json!({"outcome": "stale_element", "remedy": "read again"}),
            json!({"outcome": "cancelled", "posts_returned": 0}),
        ] {
            let mut settled = reply.clone();
            let (watch, _) = watch(&[Some(false)]);
            settle_reply(ComputerCapability::Type, &watch, &mut settled);
            assert_eq!(settled, reply);
        }
    }

    /// The native Linux and Windows input paths stop on a locked screen by
    /// themselves, naming the check that failed rather than the lock.
    #[test]
    fn a_refusal_that_can_come_from_a_hidden_interface_is_checked_against_the_lock() {
        for refusal in [
            json!({"outcome": "dispatch_failed", "reason": "pointer_recipient_unverifiable",
                "posts_returned": 1, "detail": {"held_state": "released"}}),
            json!({"outcome": "observer_unavailable"}),
        ] {
            let mut reply = refusal.clone();
            let (unlocked, _) = watch(&[Some(false)]);
            settle_reply(ComputerCapability::TakeoverDrag, &unlocked, &mut reply);
            assert_eq!(reply, refusal);

            let (locked, _) = watch(&[Some(true)]);
            settle_reply(ComputerCapability::TakeoverDrag, &locked, &mut reply);
            assert_eq!(reply["outcome"], "screen_locked", "{reply}");
            let remedy = reply["remedy"].as_str().unwrap();
            assert!(remedy.contains("may already have reached"), "{reply}");
        }
    }

    #[test]
    fn a_refusal_unrelated_to_reading_does_not_blame_a_later_lock() {
        let mut reply = json!({"outcome": "invalid_request", "field": "text"});
        let before = reply.clone();
        let (watch, reads) = watch(&[Some(true)]);
        settle_reply(ComputerCapability::Type, &watch, &mut reply);
        assert_eq!(reply, before);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_batch_the_lock_stops_names_the_steps_that_ran() {
        let mut reply = json!({
            "outcome": "action_deadline_exceeded",
            "detail": {"dispatched": false, "step": "dispatch"},
            "steps": [{"step": 1, "outcome": "completed"}],
        });
        settle_reply(
            ComputerCapability::PressElement,
            &locked_watch(),
            &mut reply,
        );
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains("after 1 step was done"), "{reply}");
        assert!(!remedy.contains("nothing was done"), "{reply}");
    }
}
