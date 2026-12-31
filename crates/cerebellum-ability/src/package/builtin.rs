use crate::Token;

#[path = "builtin/host.rs"]
pub(super) mod host;
#[path = "builtin/mail_address_texts.rs"]
pub mod mail_address_texts;
#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
#[path = "builtin/notes_changes.rs"]
mod notes_changes;
#[cfg(any(organizer_changes_reviewed, test))]
#[path = "builtin/organizer_changes.rs"]
mod organizer_changes;
#[cfg(any(organizer_changes_reviewed, test))]
pub(super) use organizer_changes::is_organizer_changes_manifest;
#[cfg(any(organizer_changes_reviewed, test))]
pub use organizer_changes::{builtin_organizer_changes_guide, builtin_organizer_changes_manifest};

/// The compiled-in package manifest for a personal-store reader.
pub fn builtin_manifest(token: Token) -> &'static [u8] {
    match token {
        Token::Calendar => include_bytes!("builtin/calendar.json"),
        Token::Reminders => include_bytes!("builtin/reminders.json"),
        Token::Contacts => include_bytes!("builtin/contacts.json"),
        Token::Messages => include_bytes!("builtin/messages.json"),
        Token::Mail => include_bytes!("builtin/mail.json"),
        Token::Notes => include_bytes!("builtin/notes.json"),
    }
}

/// The compiled-in manifest for the separate Apple Mail command ability.
pub fn builtin_mail_drafts_manifest() -> &'static [u8] {
    host::MAIL_DRAFTS_BUILTIN.manifest
}

/// The compiled-in guide for a personal-store reader, written for a model
/// that calls the ability from a codemode program.
pub fn builtin_guide(token: Token) -> &'static str {
    match token {
        Token::Calendar => include_str!("builtin/calendar.md"),
        Token::Reminders => include_str!("builtin/reminders.md"),
        Token::Contacts => include_str!("builtin/contacts.md"),
        Token::Messages => include_str!("builtin/messages.md"),
        Token::Mail => include_str!("builtin/mail.md"),
        Token::Notes => include_str!("builtin/notes.md"),
    }
}

#[cfg(test)]
#[path = "builtin/tests.rs"]
mod tests;
