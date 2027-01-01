//! The text of one mail.

use std::time::Instant;

use cerebellum_ability::{items::BodyState, mime};

/// Mail took 2 seconds for the source of a mail with 20 MB, all the time that
/// one event about a mail may take.
pub(super) const MAX_SOURCE_BYTES: i64 = 4 * 1024 * 1024;

/// None for a source that isn't one character for each byte, or that the
/// parser refuses or can't finish in time.
pub(super) fn parsed(source: &str, until: Instant) -> Option<Option<String>> {
    let bytes: Option<Vec<u8>> = source
        .chars()
        .map(|character| u8::try_from(character).ok())
        .collect();
    let message = mime::parse_uncut(&bytes?, Some(until)).ok()?;
    // Mail knows more ways to write a text than the parser does.
    (message.body_state != BodyState::Undecodable).then_some(message.body)
}
