//! Reply facts shared by the dispatcher and its call planes.

use std::sync::Arc;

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
