//! People for the Messages reader.
//!
//! The person picks either every chat or individual participant addresses.
//! Contacts names label the choices but never decide which chats are readable.
//! A new chat with a picked address is included, and a group chat is included
//! only when every other participant's address was picked.
//!
//! Matching addresses is exact, because a match decides whose messages may be
//! read:
//! - An address with `@` is an email address, compared without ASCII case.
//! - A phone number is `+` (only as its first character) and ASCII digits,
//!   once the presentation separators are removed: spaces, hyphens, periods,
//!   parentheses and bidirectional text marks. Every digit is kept, trunk
//!   zeros and a leading `00` included, and no country is inferred, so
//!   `(555) 123-4567` matches only a handle `5551234567`, never
//!   `+15551234567`. A card should hold the number as Messages stores it.
//! - Anything else, such as a number with an extension or `*`, `#`, `,` or
//!   `;`, or a business chat id, matches only exactly the same text.
//!
//! A participant no card matches exactly is offered by its handle.

use std::collections::{BTreeSet, HashMap};

use cerebellum_ability::{
    caps,
    ids::MAX_ID_BYTES,
    page::{ScopeChoice, CHOICE_LABEL_BYTES},
};

/// The pick that covers every chat. The Messages token declares the same id
/// as its covering-scope `all`.
pub(crate) const ALL_CHATS: &str = "all";
const ALL_CHATS_LABEL: &str = "All chats";
/// Older `h:` picks hold raw handles. Parsing them still gives the same one
/// address, while new picks store its canonical spelling.
const HANDLE: &str = "h:";
/// The pick list holds at most 1,000 options, "All chats" included.
pub(crate) const MAX_PEOPLE: usize = 999;

pub(crate) type ContactNames = HashMap<Address, BTreeSet<String>>;

/// The card's display name: given and family name, else its organization.
pub(crate) fn card_name(
    first: Option<&str>,
    last: Option<&str>,
    organization: Option<&str>,
) -> Option<String> {
    let parts: Vec<_> = [first, last]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        organization
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    } else {
        Some(parts.join(" "))
    }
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
pub(crate) enum Address {
    Email(String),
    Phone(String),
    Other(String),
}

impl Address {
    pub(crate) fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.contains('@') {
            Self::Email(text.to_ascii_lowercase())
        } else if let Some(number) = phone_number(text) {
            Self::Phone(number)
        } else {
            Self::Other(text.to_owned())
        }
    }

    fn canonical(&self) -> &str {
        // Parsing the canonical spelling recovers the key, including its type:
        // email has @, phone has only + and digits, and Other matches neither.
        match self {
            Self::Email(text) | Self::Phone(text) | Self::Other(text) => text,
        }
    }
}

/// One participant handle of chat.db with the latest message date among its chats.
pub(crate) struct Participant {
    pub(crate) handle: String,
    pub(crate) last_date: Option<i64>,
}

/// "All chats", then one option per distinct address. Keep the latest
/// activity across all handles for an address when applying the list cap.
pub(crate) fn choices(names: &ContactNames, participants: Vec<Participant>) -> Vec<ScopeChoice> {
    let mut activity = HashMap::new();
    for Participant { handle, last_date } in participants {
        let address = Address::parse(&handle);
        let canonical = address.canonical();
        // The entire address must fit on the card; a prefix can look like a
        // different address, even though its hidden id would grant the full one.
        if canonical.is_empty()
            || HANDLE.len() + canonical.len() > MAX_ID_BYTES
            || caps::serialized_string_bytes(canonical) > CHOICE_LABEL_BYTES
        {
            continue;
        }
        let date = activity.entry(address).or_insert(last_date);
        *date = (*date).max(last_date);
    }
    let mut addresses: Vec<_> = activity.into_iter().collect();
    if addresses.len() > MAX_PEOPLE {
        addresses.sort_unstable_by(|(a, date_a), (b, date_b)| {
            date_b
                .cmp(date_a)
                .then_with(|| a.canonical().cmp(b.canonical()))
        });
        addresses.truncate(MAX_PEOPLE);
    }
    let mut choices: Vec<_> = addresses
        .into_iter()
        .map(|(address, _)| {
            let canonical = address.canonical();
            let owners = names.get(&address);
            let mut label = owners.filter(|names| !names.is_empty()).map_or_else(
                || canonical.to_owned(),
                |names| {
                    names
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            );
            caps::cut_string(&mut label, CHOICE_LABEL_BYTES);
            ScopeChoice {
                id: format!("{HANDLE}{canonical}"),
                label,
                account: None,
                kind: None,
                detail: owners.map(|_| canonical.to_owned()),
            }
        })
        .collect();
    choices.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.id.as_bytes().cmp(b.id.as_bytes()))
    });
    let all = ScopeChoice {
        id: ALL_CHATS.to_owned(),
        label: ALL_CHATS_LABEL.to_owned(),
        account: None,
        kind: None,
        detail: None,
    };
    choices.insert(0, all);
    choices
}

/// Saved picks resolved without reading Contacts.
pub(crate) enum Rule {
    All,
    /// The smallest saved id for each picked address.
    Addresses(HashMap<Address, String>),
}

/// Why saved picks can't be resolved.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unresolved {
    /// An old Contacts card pick or an unrecognized id; picking again fixes it.
    Stale,
    /// "All chats" was combined with other picks, which a grant never
    /// saves.
    Mixed,
}

impl Rule {
    pub(crate) fn resolve(ids: &BTreeSet<String>) -> Result<Self, Unresolved> {
        if ids.contains(ALL_CHATS) {
            return if ids.len() == 1 {
                Ok(Self::All)
            } else {
                Err(Unresolved::Mixed)
            };
        }
        let mut addresses = HashMap::new();
        for id in ids {
            let handle = id.strip_prefix(HANDLE).ok_or(Unresolved::Stale)?;
            // A legacy blank pick grants nothing, just like a blank member in
            // chat.db, but does not invalidate other picks in the same grant.
            if handle.trim().is_empty() {
                continue;
            }
            // Legacy raw spellings can resolve to the same address. Keep the
            // first saved id (in sorted order) as the id covering that address.
            addresses
                .entry(Address::parse(handle))
                .or_insert_with(|| id.clone());
        }
        Ok(Self::Addresses(addresses))
    }

    /// The smallest saved id covering a handle, if any. Every handle is
    /// covered by "All chats".
    pub(crate) fn covering_handle(&self, handle: &str) -> Option<&str> {
        match self {
            Self::All => Some(ALL_CHATS),
            Self::Addresses(addresses) => {
                addresses.get(&Address::parse(handle)).map(String::as_str)
            }
        }
    }

    /// The saved id covering a chat with these other participants, if the
    /// rule covers it: with address picks, every participant must be covered.
    pub(crate) fn covering(&self, participants: &[String]) -> Option<String> {
        if matches!(self, Self::All) {
            return Some(ALL_CHATS.to_owned());
        }
        if participants.is_empty() {
            return None;
        }
        let mut covering: Option<&str> = None;
        for participant in participants {
            let id = self.covering_handle(participant)?;
            covering = Some(covering.map_or(id, |smallest| smallest.min(id)));
        }
        covering.map(str::to_owned)
    }
}

#[cfg(test)]
mod tests;
