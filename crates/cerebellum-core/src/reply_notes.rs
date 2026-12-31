//! Reply facts shared by the dispatcher and its call planes.

use std::{cell::Cell, sync::Arc};

use crate::identity::AcceptedBindFacts;

pub const STATE_TEXT_FIELD: &str = "state_text";
pub const COMPUTER_USE: &str = "computer_use";

/// A raw image handle must fit in one reply with room for its envelope.
pub const IMAGE_HANDLE_MAX_BYTES: usize = 4 * 1024 * 1024 - 64 * 1024;

tokio::task_local! {
    pub static RESULT_BIND: Option<(String, AcceptedBindFacts)>;
    /// Set after a `keys` or `type` post returns, not when Select All changes
    /// the selection directly through accessibility without posting a key.
    pub static INPUT_POSTED: InputPosted;
    /// Set when an earlier read of the same tab already explained that page
    /// settlement is unconfirmed. The dispatcher scopes this with `false`.
    pub static SETTLEMENT_NOTE_OMITTED: Cell<bool>;
    /// Updates the dispatcher-owned display and records when a call names a site.
    pub static CHROME_ORIGIN_RECEIVER: fn(&str);
}

/// Leave the repeated settlement notice out of the reply text, not its fields.
pub fn omit_settlement_note() {
    let _ = SETTLEMENT_NOTE_OMITTED.try_with(|omitted| omitted.set(true));
}

pub fn record_chrome_origin(origin: &str) {
    let _ = CHROME_ORIGIN_RECEIVER.try_with(|record| record(origin));
}

/// What a call sent to an app with the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Posted {
    Keys,
    Text,
}

/// Shared with the call's observation: the reply is recorded outside the task
/// that posts the input, and a repeat of the call is answered from that record
/// in a task that posts nothing.
pub type InputPosted = Arc<std::sync::OnceLock<Posted>>;

pub fn record_input_posted(what: Posted) {
    let _ = INPUT_POSTED.try_with(|posted| posted.set(what));
}
