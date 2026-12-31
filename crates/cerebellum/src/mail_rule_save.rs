//! What the reply to a Mail send says about the rule its card saved.
//!
//! The rule outlives the call. So once it may be saved, every reply says so,
//! also when a stop chooses the reply instead of the Mail worker. The state
//! belongs to the call's arbiter, which is the one place both kinds of reply
//! can read.

use std::sync::{Mutex, PoisonError};

use serde_json::{json, Value};

const SAVED_NOT_SENT: &str = "The rule was saved, but the email wasn't sent.";
const SAVED_UNCERTAIN: &str = "The rule was saved, but it isn't certain that the email was sent.";
pub(crate) const NOT_SAVED: &str = "Not sent. The rule couldn't be saved.";
pub(crate) const UNCONFIRMED: &str =
    "Not sent. It isn't certain that the rule was saved. Check Permissions before trying again.";
/// Added to the reason why an email wasn't sent.
const SIGNED: &str =
    "The person's lasting permission for this address was signed and still counts.";
/// The start of the refusal that says a draft may be left. The rule's own
/// sentence replaces it.
pub(crate) const NO_EMAIL: &str = "No email was sent. ";
/// What the Mail worker says about a send that may have happened. The rule's own
/// sentence replaces it.
pub(crate) const MAY_HAVE_GONE: &str = "The email may have gone out from Apple Mail.";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    None,
    /// The write has begun and didn't report its end.
    Unconfirmed,
    Saved,
    /// The person's device signed the permission, but it can't count yet. The email goes by
    /// the answer itself.
    Pending,
    /// The person's device signed the permission, and the email isn't sent for another
    /// reason.
    Signed,
}

#[derive(Default)]
pub(crate) struct RuleSave(Mutex<State>);

#[derive(Clone, Copy)]
pub(crate) struct RuleDisclosure(State);

impl RuleSave {
    fn set(&self, state: State) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = state;
    }

    /// Call right before the last check and the write.
    pub(crate) fn begin(&self) {
        self.set(State::Unconfirmed);
    }

    /// The rule isn't there.
    pub(crate) fn failed(&self) {
        self.set(State::None);
    }

    pub(crate) fn saved(&self) {
        self.set(State::Saved);
    }

    pub(crate) fn pending(&self) {
        self.set(State::Pending);
    }

    pub(crate) fn signed(&self) {
        self.set(State::Signed);
    }

    /// The person took the permission back before it could count.
    pub(crate) fn taken_back(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == State::Pending {
            *state = State::None;
        }
    }

    pub(crate) fn disclosure(&self) -> RuleDisclosure {
        RuleDisclosure(*self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl RuleDisclosure {
    pub(crate) fn disclose(self, reply: &mut Value) {
        let uncertain = reply["effect_status"] == "effect_indeterminate";
        match self.0 {
            State::None => {}
            // Once the Send event is reserved, an unconfirmed rule write
            // cannot prove that Mail didn't send the email.
            State::Unconfirmed if uncertain => {}
            State::Unconfirmed => {
                let rest = rest_after(UNCONFIRMED, reply);
                reply["message"] = json!(format!("{UNCONFIRMED}{rest}"));
            }
            State::Saved => {
                reply["rule_saved"] = json!(true);
                if uncertain {
                    let rest = rest_after(MAY_HAVE_GONE, reply);
                    reply["message"] = json!(format!("{SAVED_UNCERTAIN}{rest}"));
                } else if reply.get("result").is_none() {
                    let rest = reply["message"].as_str().unwrap_or_default();
                    let rest = rest.strip_prefix(NO_EMAIL).unwrap_or(rest);
                    let message = format!("{SAVED_NOT_SENT} {rest}");
                    reply["message"] = json!(message.trim_end());
                }
            }
            State::Pending => {
                reply["rule_pending"] = json!(true);
                add_signed(reply);
            }
            State::Signed => add_signed(reply),
        }
        if (self.0 != State::None || reply["residual_message"] == true)
            && reply.get("outcome").is_some()
        {
            if let Some(object) = reply.as_object_mut() {
                object.remove("retryable");
                object.remove("remedy");
            }
        }
    }
}

/// An email that wasn't sent doesn't undo what the person signed.
fn add_signed(reply: &mut Value) {
    let may_have_gone = reply["effect_status"] == "effect_indeterminate";
    if reply.get("result").is_none() && !may_have_gone {
        let reason = reply["message"].as_str().unwrap_or_default();
        let message = format!("{reason} {SIGNED}");
        reply["message"] = json!(message.trim_start());
    }
}

/// What the worker's message says after `sentence`, for example that the email's
/// text may still be among Mail's signatures. Empty for any other message, such as
/// the one of a cancel or a deadline that answered in place of the worker.
fn rest_after(sentence: &str, reply: &Value) -> String {
    let message = reply["message"].as_str().unwrap_or_default();
    message
        .strip_prefix(sentence)
        .unwrap_or_default()
        .to_owned()
}
