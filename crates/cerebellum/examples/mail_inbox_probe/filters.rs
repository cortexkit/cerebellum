//! Which mails a filter should name, and whether Mail named exactly these.
//! Nothing here asks Mail.

use std::collections::HashSet;

use crate::decode::{int, shape, Reply, Value};
use crate::describe::four_letters;

/// An address and a Message-ID that no generated mail has.
pub const NOBODY: &str = "nobody@example.com";
pub const NO_MESSAGE: &str = "no-such-mail@example.com";
/// About 8 in 100 generated mails have this address in To and 4 in 100 have it
/// in Cc. No generated address is rarer than that by much.
pub const RARE: &str = "list@example.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    To,
    Cc,
    Any,
}

/// What Mail says about one mail when it is asked by the mail's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    pub id: i32,
    pub message_id: String,
    /// Seconds since 1904 in local time.
    pub received: i64,
    pub to: Vec<String>,
    pub cc: Vec<String>,
}

impl Mail {
    fn any_address(&self, field: Field, fits: impl Fn(&str) -> bool) -> bool {
        let to = self.to.iter().filter(|_| field != Field::Cc);
        let cc = self.cc.iter().filter(|_| field != Field::To);
        to.chain(cc).any(|address| fits(address))
    }

    /// Mail servers treat an address as the same in any letter case, and the
    /// generated mails write the account's own in three ways.
    pub fn has(&self, field: Field, wanted: &str) -> bool {
        self.any_address(field, |address| address.eq_ignore_ascii_case(wanted))
    }
}

/// The conditions a mail must meet for a filter to name it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Wanted<'a> {
    pub received_after: Option<i64>,
    pub message_id: Option<&'a str>,
    pub address: Option<(Field, &'a str)>,
}

impl Wanted<'_> {
    pub fn fits(&self, mail: &Mail) -> bool {
        self.received_after.is_none_or(|date| mail.received > date)
            && self.message_id.is_none_or(|id| mail.message_id == id)
            && self
                .address
                .is_none_or(|(field, address)| mail.has(field, address))
    }

    /// Whether the mail has the address only in another letter case.
    fn fits_by_other_case(&self, mail: &Mail) -> bool {
        self.address
            .is_some_and(|(field, wanted)| !mail.any_address(field, |address| address == wanted))
    }
}

/// The date after which exactly `matches` of these were received. Fewer are
/// left when there are not enough dates or when two are the same.
pub fn date_for(dates: impl Iterator<Item = i64>, matches: usize) -> Option<i64> {
    let mut dates: Vec<_> = dates.collect();
    dates.sort_unstable_by(|one, two| two.cmp(one));
    dates.get(matches).or(dates.last()).copied()
}

/// What an answer consists of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Ids,
    /// Recipients as objects, each of which says which mail it is in.
    Objects,
    /// Addresses of recipients, which don't say which mail they are from.
    Addresses,
    Count,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    /// In rising order, with a mail as often as the answer names it.
    Mails(Vec<i32>),
    Number(usize),
}

impl Named {
    pub fn number(&self) -> usize {
        match self {
            Self::Mails(ids) => ids.len(),
            Self::Number(number) => *number,
        }
    }
}

/// The single values of an answer. A filter inside a filter may answer with
/// one list for each mail.
fn leaves<'a>(reply: &'a Reply, found: &mut Vec<&'a Reply>) {
    if &reply.kind == b"list" {
        reply.items.iter().for_each(|item| leaves(item, found));
    } else if reply.value() != Value::Missing {
        found.push(reply);
    }
}

fn id(value: &Value) -> Option<i32> {
    int(value).and_then(|id| id.try_into().ok())
}

/// The id of the mail that an object is or belongs to. A mail named in another
/// way than by its id is unknown.
pub fn mail_of(object: &Reply) -> Option<i32> {
    let mut object = object;
    while let (b"obj ", [want, form, key, container]) = (&object.kind, &object.items[..]) {
        if four_letters(want) == Some(*b"mssg") {
            let by_id = four_letters(form) == Some(*b"ID  ");
            return by_id.then(|| id(&key.value())).flatten();
        }
        object = container;
    }
    None
}

pub fn named(content: Content, reply: &Reply) -> Result<Named, String> {
    let wrong = |what: &str| format!("{what}, got {}", shape(&reply.value()));
    if content == Content::Count {
        return int(&reply.value())
            .and_then(|count| usize::try_from(count).ok())
            .map(Named::Number)
            .ok_or_else(|| wrong("expected a count"));
    }
    let mut found = Vec::new();
    leaves(reply, &mut found);
    let mails = |read: fn(&Reply) -> Option<i32>| -> Option<Vec<i32>> {
        let mut ids: Vec<_> = found.iter().map(|item| read(item)).collect::<Option<_>>()?;
        ids.sort_unstable();
        Some(ids)
    };
    match content {
        Content::Ids => mails(|item| id(&item.value()))
            .map(Named::Mails)
            .ok_or_else(|| wrong("expected ids")),
        Content::Objects => mails(mail_of)
            .map(|mut ids| {
                // One mail can have the address twice.
                ids.dedup();
                Named::Mails(ids)
            })
            .ok_or_else(|| wrong("expected objects that name their mail by its id")),
        Content::Addresses | Content::Count => {
            let texts = found
                .iter()
                .all(|item| matches!(item.value(), Value::Text(_)));
            if texts {
                Ok(Named::Number(found.len()))
            } else {
                Err(wrong("expected addresses"))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// Mails that are missing, wrong or named twice.
    pub faults: usize,
    pub note: String,
}

/// Compare the mails that Mail named with what it says about each `known` mail.
pub fn judge(ids: &[i32], wanted: &Wanted<'_>, known: &[Mail]) -> Verdict {
    let named: HashSet<_> = ids.iter().copied().collect();
    let twice = ids.len() - named.len();
    let missing: Vec<_> = known
        .iter()
        .filter(|mail| wanted.fits(mail) && !named.contains(&mail.id))
        .collect();
    let other_case = missing
        .iter()
        .filter(|mail| wanted.fits_by_other_case(mail))
        .count();
    let of_known = known.iter().filter(|mail| named.contains(&mail.id));
    let (right, wrong): (Vec<_>, Vec<_>) = of_known.partition(|mail| wanted.fits(mail));
    let unchecked = named.len() - right.len() - wrong.len();

    let faults = missing.len() + wrong.len() + twice;
    let mut notes = vec![format!("named {}", ids.len())];
    if faults == 0 {
        notes.push("right".into());
    }
    for (number, what) in [
        (missing.len(), "MISSING"),
        (
            other_case,
            "of these with the address in another letter case",
        ),
        (wrong.len(), "WRONG"),
        (twice, "named twice"),
        (unchecked, "not checked"),
    ] {
        if number > 0 {
            notes.push(format!("{number} {what}"));
        }
    }
    Verdict {
        faults,
        note: notes.join(", "),
    }
}

/// Compare an answer that is only a number.
pub fn judge_number(number: usize, expected: Option<usize>) -> Verdict {
    let (faults, rest) = match expected {
        Some(expected) if expected == number => (0, "right".into()),
        Some(expected) => (
            number.abs_diff(expected),
            format!("WRONG, expected {expected}"),
        ),
        None => (0, "nothing to compare it with".into()),
    };
    Verdict {
        faults,
        note: format!("named {number}, {rest}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::ADDRESS;

    const LAB: &str = include_str!("../../../../scripts/desk/mail-speed/mail_lab.py");

    fn mail(id: i32, to: &[&str], cc: &[&str]) -> Mail {
        let owned = |list: &[&str]| list.iter().map(|text| (*text).to_owned()).collect();
        Mail {
            id,
            message_id: format!("small.{id:06}.s7@example.com"),
            received: 1000 + i64::from(id),
            to: owned(to),
            cc: owned(cc),
        }
    }

    fn item(kind: &[u8; 4], bytes: &[u8]) -> Reply {
        Reply {
            kind: *kind,
            bytes: bytes.to_vec(),
            items: Vec::new(),
        }
    }

    fn number(value: i32) -> Reply {
        item(b"long", &value.to_ne_bytes())
    }

    fn list(items: Vec<Reply>) -> Reply {
        Reply {
            kind: *b"list",
            bytes: Vec::new(),
            items,
        }
    }

    fn object(class: &[u8; 4], form: &[u8; 4], key: i32, container: Reply) -> Reply {
        let word = |kind, word: &[u8; 4]| item(kind, &u32::from_be_bytes(*word).to_ne_bytes());
        Reply {
            kind: *b"obj ",
            bytes: Vec::new(),
            items: vec![
                word(b"type", class),
                word(b"enum", form),
                number(key),
                container,
            ],
        }
    }

    #[test]
    fn the_addresses_are_those_of_the_made_up_mails() {
        let others = LAB.split_once("OTHERS = (\n").unwrap().1;
        assert!(others.split_once("\n)\n").unwrap().0.contains(RARE));
        assert!(!LAB.contains(NOBODY));
        assert!(!LAB.contains(NO_MESSAGE));
    }

    #[test]
    fn an_address_counts_in_its_field_and_in_any_letter_case() {
        let one = mail(1, &["Billing@Example.COM"], &["list@example.com"]);
        assert!(one.has(Field::To, ADDRESS) && one.has(Field::Any, ADDRESS));
        assert!(!one.has(Field::Cc, ADDRESS));
        assert!(one.has(Field::Cc, RARE) && one.has(Field::Any, RARE));
        assert!(!one.has(Field::To, RARE));
        // It holds the account's address, but it is somebody else's.
        assert!(!mail(2, &["xbilling@example.com"], &[]).has(Field::Any, ADDRESS));
    }

    #[test]
    fn a_date_leaves_as_many_mails_as_asked() {
        let dates = [30_i64, 10, 50, 40, 20];
        let left = |matches| {
            let date = date_for(dates.into_iter(), matches).unwrap();
            dates.iter().filter(|other| **other > date).count()
        };
        assert_eq!([0, 1, 3, 4].map(left), [0, 1, 3, 4]);
        assert_eq!(left(100), 4);
        assert_eq!(date_for(std::iter::empty(), 0), None);
    }

    #[test]
    fn ids_are_read_from_a_list_a_single_id_and_lists_in_a_list() {
        let ids = |reply| named(Content::Ids, &reply);
        let mails = |ids: &[i32]| Ok(Named::Mails(ids.to_vec()));
        assert_eq!(ids(list(vec![number(7), number(3)])), mails(&[3, 7]));
        assert_eq!(ids(number(7)), mails(&[7]));
        assert_eq!(ids(list(vec![])), mails(&[]));
        assert_eq!(ids(item(b"null", b"")), mails(&[]));
        let nested = list(vec![list(vec![number(7)]), list(vec![]), number(7)]);
        assert_eq!(ids(nested), mails(&[7, 7]));
        let problem = ids(item(b"utf8", b"ada@example.com")).unwrap_err();
        assert_eq!(problem, "expected ids, got a text");
    }

    #[test]
    fn a_recipient_object_gives_the_id_of_its_mail() {
        let root = || item(b"null", b"");
        let mailbox = || object(b"mbxp", b"ID  ", 99, root());
        let recipient = |mail| object(b"trcp", b"indx", 2, mail);
        let of = |id| recipient(object(b"mssg", b"ID  ", id, mailbox()));
        assert_eq!(mail_of(&of(12)), Some(12));
        for unknown in [
            recipient(object(b"mssg", b"indx", 12, mailbox())),
            recipient(mailbox()),
            recipient(root()),
            number(12),
        ] {
            assert_eq!(mail_of(&unknown), None);
        }
        assert_eq!(
            named(
                Content::Objects,
                &list(vec![list(vec![of(12), of(12)]), of(5)])
            ),
            Ok(Named::Mails(vec![5, 12]))
        );
        assert!(named(Content::Objects, &list(vec![recipient(root())])).is_err());
    }

    #[test]
    fn addresses_and_counts_give_only_a_number() {
        let text = || item(b"utf8", RARE.as_bytes());
        let addresses = list(vec![list(vec![text()]), list(vec![]), text()]);
        let addresses = named(Content::Addresses, &addresses).unwrap();
        assert_eq!((addresses.number(), addresses), (2, Named::Number(2)));
        assert_eq!(Named::Mails(vec![5, 12, 12]).number(), 3);
        assert!(named(Content::Addresses, &number(2)).is_err());
        assert_eq!(named(Content::Count, &number(20)), Ok(Named::Number(20)));
        assert!(named(Content::Count, &number(-1)).is_err());
        assert!(named(Content::Count, &list(vec![number(1)])).is_err());
        assert_eq!(judge_number(20, Some(20)).note, "named 20, right");
        let wrong = judge_number(19, Some(20));
        assert_eq!(
            (wrong.faults, &wrong.note[..]),
            (1, "named 19, WRONG, expected 20")
        );
        assert_eq!(judge_number(3, None).faults, 0);
    }

    #[test]
    fn an_answer_is_right_only_with_all_and_only_the_wanted_mails() {
        let known = [
            mail(1, &[ADDRESS], &[]),
            mail(2, &["BILLING@example.com"], &[]),
            mail(3, &["xbilling@example.com"], &[ADDRESS]),
            mail(4, &[RARE, ADDRESS], &[]),
        ];
        let wanted = Wanted {
            received_after: Some(1001),
            address: Some((Field::To, ADDRESS)),
            ..Wanted::default()
        };
        let note = |ids: &[i32]| judge(ids, &wanted, &known).note;
        assert_eq!(note(&[2, 4]), "named 2, right");
        // Mail 77 isn't among the known ones, so nothing says if it is right.
        assert_eq!(note(&[2, 4, 77]), "named 3, right, 1 not checked");
        assert_eq!(
            judge(&[3, 4, 4], &wanted, &known),
            Verdict {
                faults: 3,
                note: "named 3, 1 MISSING, 1 of these with the address in another letter case, \
                       1 WRONG, 1 named twice"
                    .into()
            }
        );
        // Received at the date itself, not after it.
        assert_eq!(judge(&[1, 2, 4], &wanted, &known).faults, 1);

        let by_id = Wanted {
            message_id: Some("small.000003.s7@example.com"),
            ..Wanted::default()
        };
        assert_eq!(judge(&[3], &by_id, &known).faults, 0);
        assert_eq!(judge(&[], &by_id, &known).note, "named 0, 1 MISSING");
    }
}
