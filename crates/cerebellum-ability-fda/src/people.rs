//! People for the Messages reader.
//!
//! The person picks either every chat or the chats with people they choose. A
//! person is a Contacts card with at least one phone number or email address
//! that appears as a chat participant, labelled with the card's name. A
//! participant that matches no card is a person of its own, labelled with its
//! number or address. Picks are resolved again on every read: a chat is
//! readable when each of its other participants belongs to a picked person, so
//! a new chat with a picked person is included and a group chat is included
//! only when everyone else in it was picked.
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

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cerebellum_ability::{ids::MAX_ID_BYTES, page::ScopeChoice};

/// The pick that covers every chat. The Messages token declares the same id
/// as its covering-scope `all`.
pub(crate) const ALL_CHATS: &str = "all";
const ALL_CHATS_LABEL: &str = "All chats";
/// A picked Contacts card, by its `ZUNIQUEID`.
const PERSON: &str = "p:";
/// A picked participant that matched no card, by its handle id.
const HANDLE: &str = "h:";
/// The pick list holds at most 1,000 options, "All chats" included.
pub(crate) const MAX_PEOPLE: usize = 999;

/// One Contacts card, with the phone numbers and email addresses written on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Card {
    pub(crate) uid: String,
    pub(crate) name: Option<String>,
    pub(crate) addresses: Vec<String>,
    /// More than one Contacts record has this card's id. Which one a pick
    /// means is unknown, so the card is neither offered nor resolved.
    pub(crate) ambiguous: bool,
}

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
    fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.contains('@') {
            Self::Email(text.to_ascii_lowercase())
        } else if let Some(number) = phone_number(text) {
            Self::Phone(number)
        } else {
            Self::Other(text.to_owned())
        }
    }
}

/// One participant handle of chat.db with the latest message date among its chats.
pub(crate) struct Participant {
    pub(crate) handle: String,
    pub(crate) last_date: Option<i64>,
}

struct Person {
    id: String,
    label: String,
    detail: BTreeSet<String>,
    last_date: Option<i64>,
}

/// For one card: the addresses on it that are participants, those
/// participants' handles, and their latest activity.
type CardMatches<'a> = (BTreeSet<&'a str>, BTreeSet<String>, Option<i64>);

/// The pick list: "All chats", then one option per person. When there are
/// more than `MAX_PEOPLE` people, the most recently active are kept.
pub(crate) fn choices(cards: &[Card], participants: Vec<Participant>) -> Vec<ScopeChoice> {
    let mut book: HashMap<Address, Vec<(&str, usize)>> = HashMap::new();
    for (index, card) in cards.iter().enumerate().filter(|(_, card)| !card.ambiguous) {
        for written in &card.addresses {
            book.entry(Address::parse(written))
                .or_default()
                .push((written, index));
        }
    }
    let mut matched: BTreeMap<usize, CardMatches<'_>> = BTreeMap::new();
    let mut people = Vec::new();
    for Participant { handle, last_date } in participants {
        let owners = book.get(&Address::parse(&handle));
        for &(written, card) in owners.into_iter().flatten() {
            let entry = matched.entry(card).or_default();
            entry.0.insert(written);
            entry.1.insert(handle.clone());
            entry.2 = entry.2.max(last_date);
        }
        if owners.is_none() {
            people.push(Person {
                id: format!("{HANDLE}{handle}"),
                label: handle,
                detail: BTreeSet::new(),
                last_date,
            });
        }
    }
    // Copies of one person, such as the same card in two accounts, have the
    // same name and the same chats; offer them once, under the smallest id.
    let mut twins: BTreeMap<(String, BTreeSet<String>), Person> = BTreeMap::new();
    for (card, (written, handles, last_date)) in matched {
        let card = &cards[card];
        let label = card
            .name
            .clone()
            .or_else(|| written.iter().next().map(|first| (*first).to_owned()))
            .unwrap_or_default();
        let id = format!("{PERSON}{}", card.uid);
        let person = twins
            .entry((label.clone(), handles))
            .or_insert_with(|| Person {
                id: id.clone(),
                label,
                detail: BTreeSet::new(),
                last_date,
            });
        if id.as_bytes() < person.id.as_bytes() {
            person.id = id;
        }
        person.detail.extend(written.into_iter().map(str::to_owned));
    }
    people.extend(twins.into_values());
    people.retain(|person| person.id.len() <= MAX_ID_BYTES);
    if people.len() > MAX_PEOPLE {
        people.sort_by(|a, b| {
            b.last_date
                .cmp(&a.last_date)
                .then_with(|| a.id.as_bytes().cmp(b.id.as_bytes()))
        });
        people.truncate(MAX_PEOPLE);
    }
    people.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.id.as_bytes().cmp(b.id.as_bytes()))
    });
    let all = ScopeChoice {
        id: ALL_CHATS.to_owned(),
        label: ALL_CHATS_LABEL.to_owned(),
        account: None,
        kind: None,
        detail: None,
    };
    std::iter::once(all)
        .chain(people.into_iter().map(|person| {
            ScopeChoice {
                id: person.id,
                label: person.label,
                account: None,
                kind: None,
                detail: (!person.detail.is_empty())
                    .then(|| person.detail.into_iter().collect::<Vec<_>>().join(", ")),
            }
        }))
        .collect()
}

/// Whether resolving `ids` needs the Contacts cards.
pub(crate) fn needs_cards(ids: &BTreeSet<String>) -> bool {
    !ids.contains(ALL_CHATS) && ids.iter().any(|id| id.starts_with(PERSON))
}

/// The bound picks, resolved against the current cards.
pub(crate) enum Rule {
    All,
    /// Each picked id for each address it stands for.
    People(HashMap<Address, BTreeSet<String>>),
}

/// Why bound picks can't be resolved.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unresolved {
    /// A picked card is gone or no longer has one record, or a pick has a
    /// form this reader doesn't make; picking again fixes it.
    Stale,
    /// "All chats" was bound together with other picks, which a grant never
    /// saves.
    Mixed,
}

impl Rule {
    pub(crate) fn resolve(ids: &BTreeSet<String>, cards: &[Card]) -> Result<Self, Unresolved> {
        if ids.contains(ALL_CHATS) {
            return if ids.len() == 1 {
                Ok(Self::All)
            } else {
                Err(Unresolved::Mixed)
            };
        }
        let mut by_uid: HashMap<&str, Option<&Card>> = HashMap::new();
        for card in cards {
            // Two cards under one id are as ambiguous as one marked so.
            by_uid
                .entry(card.uid.as_str())
                .and_modify(|seen| *seen = None)
                .or_insert((!card.ambiguous).then_some(card));
        }
        let mut addresses: HashMap<Address, BTreeSet<String>> = HashMap::new();
        for id in ids {
            let picked: Vec<&str> = if let Some(uid) = id.strip_prefix(PERSON) {
                let card = by_uid
                    .get(uid)
                    .copied()
                    .flatten()
                    .ok_or(Unresolved::Stale)?;
                card.addresses.iter().map(String::as_str).collect()
            } else if let Some(handle) = id.strip_prefix(HANDLE) {
                vec![handle]
            } else {
                return Err(Unresolved::Stale);
            };
            for address in picked {
                addresses
                    .entry(Address::parse(address))
                    .or_default()
                    .insert(id.clone());
            }
        }
        Ok(Self::People(addresses))
    }

    /// The smallest bound id covering a handle, if any. Every handle is
    /// covered by "All chats".
    pub(crate) fn covering_handle(&self, handle: &str) -> Option<&str> {
        match self {
            Self::All => Some(ALL_CHATS),
            Self::People(addresses) => addresses
                .get(&Address::parse(handle))
                .and_then(|ids| ids.first())
                .map(String::as_str),
        }
    }

    /// The bound id covering a chat with these other participants, if the
    /// rule covers it: for picked people, every participant must be covered.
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
