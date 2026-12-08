use crate::Token;

/// The compiled-in package manifest for a personal-store reader.
pub fn builtin_manifest(token: Token) -> &'static [u8] {
    match token {
        Token::Calendar => include_bytes!("builtin/calendar.json"),
        Token::Reminders => include_bytes!("builtin/reminders.json"),
        Token::Contacts => include_bytes!("builtin/contacts.json"),
        Token::Messages => include_bytes!("builtin/messages.json"),
        Token::Mail => include_bytes!("builtin/mail.json"),
    }
}

#[cfg(test)]
#[path = "builtin/tests.rs"]
mod tests;
