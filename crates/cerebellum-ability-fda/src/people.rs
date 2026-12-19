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
//! Matching addresses. An address with `@` is an email address, compared
//! without case. Anything else is a phone number when it has at least three
//! ASCII digits and no letters: every character other than a digit or one
//! leading `+` is a separator, and a leading `00` stands for `+`. Messages
//! stores most phone handles in E.164 (`+15551234567`), while a card may hold
//! a local form (`(555) 123-4567`, `07700 900123`). Two numbers match when:
//! - both are international and their digits are equal; or
//! - after dropping one leading trunk `0` from a local number, the digits are
//!   equal, or one is the other with a country code of one to three digits in
//!   front and the shorter has at least seven digits.
//!
//! Any other participant (for example a business chat id) matches only itself.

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
/// A phone number's last digits, enough to group candidates for matching.
const BUCKET_DIGITS: usize = 7;

/// One Contacts card, with the phone numbers and email addresses written on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Card {
    pub(crate) uid: String,
    pub(crate) name: Option<String>,
    pub(crate) addresses: Vec<String>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Phone {
    digits: String,
    international: bool,
}

impl Phone {
    fn parse(text: &str) -> Option<Self> {
        let mut digits = String::new();
        let mut plus = false;
        for c in text.chars() {
            if c.is_ascii_digit() {
                digits.push(c);
            } else if c == '+' && digits.is_empty() && !plus {
                plus = true;
            } else if c == '+' || c.is_alphanumeric() {
                return None;
            }
        }
        let (digits, international) = match digits.strip_prefix("00") {
            Some(rest) if !plus => (rest.to_owned(), true),
            _ => (digits, plus),
        };
        (digits.len() >= 3).then_some(Self {
            digits,
            international,
        })
    }

    /// The digits without a local trunk prefix (one leading `0`).
    fn national(&self) -> &str {
        if self.international {
            &self.digits
        } else {
            self.digits.strip_prefix('0').unwrap_or(&self.digits)
        }
    }

    fn matches(&self, other: &Self) -> bool {
        if self.international && other.international {
            return self.digits == other.digits;
        }
        let (a, b) = (self.national(), other.national());
        a == b || with_country_code(a, b) || with_country_code(b, a)
    }
}

/// `long` is `short` with a country code of one to three digits in front.
fn with_country_code(long: &str, short: &str) -> bool {
    short.len() >= BUCKET_DIGITS
        && long.len() > short.len()
        && long.len() - short.len() <= 3
        && long.ends_with(short)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Address {
    Email(String),
    Phone(Phone),
    Other(String),
}

impl Address {
    fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.contains('@') {
            Self::Email(text.to_lowercase())
        } else if let Some(phone) = Phone::parse(text) {
            Self::Phone(phone)
        } else {
            Self::Other(text.to_owned())
        }
    }

    /// Two matching addresses always share this key.
    fn bucket(&self) -> String {
        match self {
            Self::Email(address) => format!("e:{address}"),
            Self::Phone(phone) => {
                let national = phone.national();
                let tail = national.len().saturating_sub(BUCKET_DIGITS);
                format!("t:{}", &national[tail..])
            }
            Self::Other(text) => format!("o:{text}"),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Phone(a), Self::Phone(b)) => a.matches(b),
            (Self::Email(a), Self::Email(b)) | (Self::Other(a), Self::Other(b)) => a == b,
            _ => false,
        }
    }
}

/// Addresses grouped by `bucket`, so a participant is compared only with the
/// addresses that could match it.
struct Book<'a, T> {
    buckets: HashMap<String, Vec<(Address, &'a str, T)>>,
}

impl<'a, T: Copy> Book<'a, T> {
    fn new(entries: impl IntoIterator<Item = (&'a str, T)>) -> Self {
        let mut buckets: HashMap<_, Vec<_>> = HashMap::new();
        for (written, owner) in entries {
            let address = Address::parse(written);
            buckets
                .entry(address.bucket())
                .or_default()
                .push((address, written, owner));
        }
        Self { buckets }
    }

    /// Each entry matching `participant`, as written, with its owner.
    fn matching(&self, participant: &str) -> impl Iterator<Item = (&'a str, T)> + '_ {
        let address = Address::parse(participant);
        self.buckets
            .get(&address.bucket())
            .into_iter()
            .flatten()
            .filter(move |(candidate, _, _)| candidate.matches(&address))
            .map(|(_, written, owner)| (*written, *owner))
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
    let book = Book::new(cards.iter().enumerate().flat_map(|(index, card)| {
        card.addresses
            .iter()
            .map(move |address| (address.as_str(), index))
    }));
    let mut matched: BTreeMap<usize, CardMatches<'_>> = BTreeMap::new();
    let mut people = Vec::new();
    for Participant { handle, last_date } in participants {
        let mut found = false;
        for (written, card) in book.matching(&handle) {
            found = true;
            let entry = matched.entry(card).or_default();
            entry.0.insert(written);
            entry.1.insert(handle.clone());
            entry.2 = entry.2.max(last_date);
        }
        if !found {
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
            (b.last_date.is_some(), b.last_date)
                .cmp(&(a.last_date.is_some(), a.last_date))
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
    /// Each picked id with the addresses it stands for.
    People(Vec<(String, Address)>),
}

/// A picked card or pick form that no longer resolves.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Stale;

impl Rule {
    pub(crate) fn resolve(ids: &BTreeSet<String>, cards: &[Card]) -> Result<Self, Stale> {
        if ids.contains(ALL_CHATS) {
            return Ok(Self::All);
        }
        let by_uid: HashMap<_, _> = cards.iter().map(|card| (card.uid.as_str(), card)).collect();
        let mut addresses = Vec::new();
        for id in ids {
            if let Some(uid) = id.strip_prefix(PERSON) {
                let card = by_uid.get(uid).ok_or(Stale)?;
                addresses.extend(
                    card.addresses
                        .iter()
                        .map(|address| (id.clone(), Address::parse(address))),
                );
            } else if let Some(handle) = id.strip_prefix(HANDLE) {
                addresses.push((id.clone(), Address::parse(handle)));
            } else {
                return Err(Stale);
            }
        }
        Ok(Self::People(addresses))
    }

    /// The bound id covering a chat with these other participants, if the
    /// rule covers it: for picked people, every participant must be covered.
    pub(crate) fn covering(&self, participants: &[String]) -> Option<String> {
        let Self::People(addresses) = self else {
            return Some(ALL_CHATS.to_owned());
        };
        if participants.is_empty() {
            return None;
        }
        let mut covering: Option<&str> = None;
        for participant in participants {
            let participant = Address::parse(participant);
            let first = addresses
                .iter()
                .filter(|(_, address)| address.matches(&participant))
                .map(|(id, _)| id.as_str())
                .min()?;
            covering = Some(covering.map_or(first, |id| id.min(first)));
        }
        covering.map(str::to_owned)
    }
}

#[cfg(test)]
mod tests;
