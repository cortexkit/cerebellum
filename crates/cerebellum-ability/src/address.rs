//! The participant addresses that Messages picks name.
//!
//! Matching addresses is exact, because a match decides whose messages may be
//! read:
//! - An address with `@` is an email address, compared without ASCII case.
//! - A phone number is `+` (only as its first character) and ASCII digits,
//!   once the presentation separators are removed: spaces, hyphens, periods,
//!   parentheses and bidirectional text marks. Every digit is kept,
//!   a leading `0` or `00` included, and no country is inferred, so
//!   `(555) 123-4567` matches only a handle `5551234567`, never
//!   `+15551234567`. A card should hold the number as Messages stores it.
//! - Anything else, such as a number with an extension or `*`, `#`, `,` or
//!   `;`, or a business chat id, matches only exactly the same text.

/// What the saved id of an address pick starts with; the address follows.
/// Older picks hold the address as Messages stores it. Parsing it still gives
/// the same one address, while new picks store its canonical spelling.
pub const PICK_PREFIX: &str = "h:";

/// Whether two saved ids are picks of the same address, however it is spelled.
pub fn same_pick(a: &str, b: &str) -> bool {
    let address = |id: &str| id.strip_prefix(PICK_PREFIX).map(Address::parse);
    address(a).is_some_and(|a| address(b) == Some(a))
}

/// The spelling a new pick of the same address is saved in. An id that isn't
/// an address pick stays as it is.
pub fn canonical_pick(id: &str) -> String {
    id.strip_prefix(PICK_PREFIX).map_or_else(
        || id.to_owned(),
        |address| format!("{PICK_PREFIX}{}", Address::parse(address).canonical()),
    )
}

/// Characters that only lay out a phone number.
fn is_separator(c: char) -> bool {
    matches!(
        c,
        ' ' | '\u{a0}'
            | '\u{2007}'
            | '\u{202f}'
            | '-'
            | '\u{2010}'
            | '\u{2011}'
            | '.'
            | '('
            | ')'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// A phone number's `+` and digits, or `None` when `text` holds anything
/// but those and separators.
fn phone_number(text: &str) -> Option<String> {
    let mut number = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || (c == '+' && number.is_empty()) {
            number.push(c);
        } else if !is_separator(c) {
            return None;
        }
    }
    number.bytes().any(|b| b.is_ascii_digit()).then_some(number)
}

/// The exact matching key of a participant handle or a card's address.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Address {
    Email(String),
    Phone(String),
    Other(String),
}

impl Address {
    pub fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.contains('@') {
            Self::Email(text.to_ascii_lowercase())
        } else if let Some(number) = phone_number(text) {
            Self::Phone(number)
        } else {
            Self::Other(text.to_owned())
        }
    }

    /// The one spelling that new picks and labels use.
    pub fn canonical(&self) -> &str {
        // Parsing the canonical spelling recovers the key, including its type:
        // email has @, phone has only + and digits, and Other matches neither.
        match self {
            Self::Email(text) | Self::Phone(text) | Self::Other(text) => text,
        }
    }
}
