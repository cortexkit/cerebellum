use std::sync::Mutex;

use serde_json::Value;

/// The reply prepared for use if the original payload is no longer authorized.
#[allow(
    dead_code,
    reason = "the reply handoff will choose typed withholding or redaction"
)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SafeReply {
    Withheld(Value),
    Redacted(Value),
}

#[derive(Default)]
pub(super) struct DeliveryDecision(Mutex<Option<SafeReply>>);

impl DeliveryDecision {
    /// An expiry or drop may choose the reply without waiting for the store.
    /// The same choice belongs to the call for as long as it is retained.
    pub(super) fn choose(&self, reply: SafeReply) -> SafeReply {
        self.0.lock().unwrap().get_or_insert(reply).clone()
    }

    pub(super) fn safe(&self) -> Option<SafeReply> {
        self.0.lock().unwrap().clone()
    }

    /// Called only with the store locked and a queue place already available.
    /// Neither callback may wait. Sending a full reply does not latch a choice.
    pub(super) fn enqueue<T, R>(
        &self,
        full: T,
        send: impl FnOnce(Result<T, &SafeReply>) -> R,
    ) -> R {
        let decision = self.0.lock().unwrap();
        match decision.as_ref() {
            Some(safe) => send(Err(safe)),
            None => send(Ok(full)),
        }
    }
}
