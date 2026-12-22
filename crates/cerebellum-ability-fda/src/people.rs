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
//!   parentheses and bidirectional text marks. Every digit is kept,
//!   a leading `0` or `00` included, and no country is inferred, so
//!   `(555) 123-4567` matches only a handle `5551234567`, never
//!   `+15551234567`. A card should hold the number as Messages stores it.
//! - Anything else, such as a number with an extension or `*`, `#`, `,` or
//!   `;`, or a business chat id, matches only exactly the same text.
//!
//! A participant no card matches exactly is offered by its handle.

use std::collections::{BTreeSet, HashMap, HashSet};

use cerebellum_ability::{
    ids::MAX_ID_BYTES,
    label::{clean_label, is_address_label},
    page::ScopeChoice,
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
/// Names are the person's own text, so each part is cleaned to one readable
/// line first, and a part with nothing left counts as missing.
pub(crate) fn card_name(
    first: Option<&str>,
    last: Option<&str>,
    organization: Option<&str>,
) -> Option<String> {
    let parts: Vec<_> = [first, last]
        .into_iter()
        .flatten()
        .filter_map(clean_label)
        .collect();
    if parts.is_empty() {
        organization.and_then(clean_label)
    } else {
        clean_label(&parts.join(" "))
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

/// Whether an address is shown exactly as it is, and so can be offered. A cut
/// or cleaned address, or one with an invisible character, can look like a
/// different address even though its hidden id would grant the original.
fn is_offerable(address: &Address) -> bool {
    let canonical = address.canonical();
    is_address_label(canonical) && HANDLE.len() + canonical.len() <= MAX_ID_BYTES
}

/// "All chats", then one option per distinct address: every address in `saved`
/// (the ids already granted), whether or not a chat still names it, then the
/// most recently active ones up to the list cap. The latest activity across all
/// handles for an address counts.
pub(crate) fn choices(
    names: &ContactNames,
    participants: Vec<Participant>,
    saved: &[String],
) -> Vec<ScopeChoice> {
    let saved: HashSet<_> = saved
        .iter()
        .filter_map(|id| id.strip_prefix(HANDLE))
        .map(Address::parse)
        .filter(is_offerable)
        .collect();
    let mut activity: HashMap<_, _> = saved
        .iter()
        .map(|address| (address.clone(), None))
        .collect();
    for Participant { handle, last_date } in participants {
        let address = Address::parse(&handle);
        if !is_offerable(&address) {
            continue;
        }
        let date = activity.entry(address).or_insert(last_date);
        *date = (*date).max(last_date);
    }
    let mut addresses: Vec<_> = activity.into_iter().collect();
    if addresses.len() > MAX_PEOPLE {
        addresses.sort_unstable_by(|(a, date_a), (b, date_b)| {
            saved
                .contains(b)
                .cmp(&saved.contains(a))
                .then_with(|| date_b.cmp(date_a))
                .then_with(|| a.canonical().cmp(b.canonical()))
        });
        addresses.truncate(MAX_PEOPLE);
    }
    let mut choices: Vec<_> = addresses
        .into_iter()
        .map(|(address, _)| {
            let canonical = address.canonical();
            let owners = names.get(&address);
            let label = owners
                .and_then(|names| {
                    let names: Vec<_> = names.iter().map(String::as_str).collect();
                    clean_label(&names.join(", "))
                })
                .unwrap_or_else(|| canonical.to_owned());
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

/// Marks the addresses in `choices` that no card matched as open, for when not
/// all of Contacts could be read. A choice without a detail means that no card
/// has the address, and the host says so. An empty detail means that a card may
/// have it, and the host says nothing.
pub(crate) fn leave_unmatched_open(choices: &mut [ScopeChoice]) {
    for choice in choices.iter_mut().filter(|choice| choice.id != ALL_CHATS) {
        if choice.detail.is_none() {
            choice.detail = Some(String::new());
        }
    }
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
            let address = Address::parse(handle);
            // A saved address that can't be offered, such as a blank one or
            // one with an invisible character, grants nothing: the settings
            // page could not show that it does. Other picks in the same grant
            // stay valid.
            if !is_offerable(&address) {
                continue;
            }
            // Legacy raw spellings can resolve to the same address. Keep the
            // first saved id (in sorted order) as the id covering that address.
            addresses.entry(address).or_insert_with(|| id.clone());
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
