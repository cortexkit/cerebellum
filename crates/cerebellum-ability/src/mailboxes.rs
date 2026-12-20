//! Apple Mail mailbox URLs: which account a mailbox belongs to, and which
//! mailboxes are never readable.
//!
//! A grant for the built-in Mail reader names accounts, not mailboxes. A
//! mailbox belongs to the account named by its URL authority: Mail writes
//! `imap://<account id>/INBOX`, where the account id is the account's
//! identifier in `~/Library/Accounts/Accounts4.sqlite`. So a picked account
//! covers every mailbox it has now and every mailbox it gains later.
//!
//! Junk, spam and trash mailboxes are never readable, even inside a picked
//! account and even by a message's direct id. Mail's own marker for these
//! mailboxes (its per-account Junk and Trash settings) has not been located
//! in a store the reader may open, so they are recognised by name: see
//! [`EXCLUDED_NAMES`]. A Junk or Trash folder the person renamed to something
//! outside that list is therefore not excluded; reading Mail's own marker
//! would close that gap and can be added in [`is_excluded`].
//!
//! Other sources that serve the Mail token (Outlook on Windows) use opaque
//! folder ids, not URLs. Their ids never parse here, so for them a scope id
//! still names one mailbox exactly.

use std::{collections::BTreeSet, sync::OnceLock};

use sha2::{Digest, Sha256};

const MAC_MAIL_PICK_PREFIX: &str = "mac-mail:v1:";
const MAC_MAIL_PICK_DOMAIN: &[u8] = b"cerebellum/mac-mail-pick/v1\0";

/// A syntactically valid Apple Mail pick. Filtering can use its UUID, but
/// authorization requires rebuilding the entire pick from verified metadata.
pub struct MacMailPick<'a> {
    account_uuid: &'a str,
}

impl<'a> MacMailPick<'a> {
    pub fn parse(id: &'a str) -> Option<Self> {
        let (account_uuid, digest) = id.strip_prefix(MAC_MAIL_PICK_PREFIX)?.split_once(':')?;
        (is_uuid(account_uuid)
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then_some(Self { account_uuid })
    }

    pub fn account_uuid(&self) -> &'a str {
        self.account_uuid
    }

    /// Encode the exact verified account fields without putting the name or
    /// address into the pick. Lengths count UTF-8 bytes, not characters.
    pub fn encode(uuid: &str, name: &str, address: &str) -> Option<String> {
        if !is_uuid(uuid) {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(MAC_MAIL_PICK_DOMAIN);
        for field in [uuid, name, address] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
        Some(format!(
            "{MAC_MAIL_PICK_PREFIX}{uuid}:{:x}",
            hash.finalize()
        ))
    }
}

pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// The parts of a mailbox URL the reader uses. Query and fragment are
/// dropped; the path stays percent-encoded.
pub struct MailboxUrl<'a> {
    pub scheme: &'a str,
    pub authority: &'a str,
    pub path: &'a str,
}

impl MailboxUrl<'_> {
    /// The account the mailbox belongs to. Mail's mailboxes carry the account
    /// identifier as their authority. A URL without one (seen only on old
    /// local mailboxes) is grouped under `<scheme>://`, which cannot collide
    /// with an authority because an authority never contains `/`.
    pub fn account(&self) -> String {
        if self.authority.is_empty() {
            format!("{}://", self.scheme)
        } else {
            self.authority.to_owned()
        }
    }

    /// The decoded path segments, or `None` when a segment does not decode
    /// to UTF-8. An encoded `/` inside a segment splits it too, so a name is
    /// never hidden inside a longer segment.
    pub fn segments(&self) -> Option<Vec<String>> {
        let mut segments = Vec::new();
        for part in self.path.split('/') {
            let decoded = percent_decode(part)?;
            segments.extend(
                decoded
                    .split('/')
                    .filter(|segment| !segment.is_empty())
                    .map(str::to_owned),
            );
        }
        Some(segments)
    }
}

/// Split `scheme://authority/path`. Anything without a valid scheme followed
/// by `://` is not a mailbox URL.
pub fn parse(url: &str) -> Option<MailboxUrl<'_>> {
    let (scheme, tail) = url.split_once("://")?;
    let mut scheme_bytes = scheme.bytes();
    if !scheme_bytes.next()?.is_ascii_alphabetic()
        || !scheme_bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let tail = tail.split(['?', '#']).next()?;
    let (authority, path) = tail.split_once('/').unwrap_or((tail, ""));
    Some(MailboxUrl {
        scheme,
        authority,
        path,
    })
}

/// Decode `%XX` escapes; `None` for a malformed escape or a result that is
/// not UTF-8.
pub fn percent_decode(text: &str) -> Option<String> {
    let mut input = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = input.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(input.next()?).to_digit(16)?;
            let low = char::from(input.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            byte
        });
    }
    String::from_utf8(decoded).ok()
}

/// The account a readable mailbox belongs to. `None` when `id` is not a
/// mailbox URL, or when the mailbox is never readable (see [`is_excluded`]).
pub fn readable_account(id: &str) -> Option<String> {
    let url = parse(id)?;
    (!excluded(&url)).then(|| url.account())
}

/// Whether a mailbox URL names a junk, spam or trash mailbox, or a mailbox
/// inside one. A path that does not decode is excluded too: its name cannot
/// be checked, so it fails closed. An id that is not a mailbox URL is never
/// excluded here.
pub fn is_excluded(id: &str) -> bool {
    parse(id).is_some_and(|url| excluded(&url))
}

fn excluded(url: &MailboxUrl<'_>) -> bool {
    let Some(segments) = url.segments() else {
        return true;
    };
    let names = excluded_names();
    // A folder inside Junk or Trash is excluded with it, or a subfolder would
    // stay readable after its parent was hidden.
    segments
        .iter()
        .any(|segment| names.contains(&fold(segment)))
}

/// Mailbox names that mark junk, spam or trash, compared after [`fold`].
/// Each group says where the names come from.
pub const EXCLUDED_NAMES: &[&str] = &[
    // English. "Junk" and "Trash" are Mail's own local mailboxes and the names
    // it creates on IMAP servers; "Deleted Messages" is Mail's IMAP trash.
    // "Junk E-mail", "Junk Email" and "Deleted Items" are Exchange and
    // Outlook.com; "Spam", "Bin" and "Trash" are Gmail's ([Gmail]/Spam,
    // [Gmail]/Bin, [Gmail]/Trash); "Bulk" and "Bulk Mail" are Yahoo's spam
    // folder; "Junk Mail" is used by several IMAP hosts.
    "Junk",
    "Junk E-mail",
    "Junk Email",
    "Junk Mail",
    "Spam",
    "Bulk",
    "Bulk Mail",
    "Trash",
    "Bin",
    "Deleted Items",
    "Deleted Messages",
    // Exchange's malware quarantine. It holds mail the server judged harmful,
    // so it is withheld like junk, beyond the three kinds the rule names.
    "Infected Items",
    // Turkish: Mail's own Junk ("Gereksiz") and Trash ("Çöp Kutusu"), and
    // the Turkish Outlook, Gmail and common server folder names.
    "Gereksiz",
    "Gereksiz E-posta",
    "Önemsiz E-posta",
    "İstenmeyen",
    "Çöp Kutusu",
    "Çöp",
    "Silinmiş Öğeler",
    "Silinmiş Mesajlar",
    // German, French, Spanish, Italian and Dutch server and Outlook names,
    // from the localized role lists of the open-source apple-mail-mcp reader
    // (github.com/redpop/apple-mail-mcp, src/mailboxes.ts). Its generic words
    // that are also common personal folder names ("Werbung", "Deleted",
    // "Eliminados", "Verwijderd") are left out.
    "Junk-E-Mail",
    "Papierkorb",
    "Gelöschte Objekte",
    "Gelöschte Elemente",
    "Gelöschte Nachrichten",
    "Courrier indésirable",
    "Indésirables",
    "Pourriel",
    "Corbeille",
    "Éléments supprimés",
    "Messages supprimés",
    "Correo no deseado",
    "No deseado",
    "Correo basura",
    "Papelera",
    "Elementos eliminados",
    "Elementos borrados",
    "Posta indesiderata",
    "Indesiderata",
    "Posta indesiderati",
    "Cestino",
    "Posta eliminata",
    "Elementi eliminati",
    "Ongewenst",
    "Ongewenste e-mail",
    "Ongewenste post",
    "Prullenbak",
    "Verwijderde items",
];

fn excluded_names() -> &'static BTreeSet<String> {
    static NAMES: OnceLock<BTreeSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| EXCLUDED_NAMES.iter().map(|name| fold(name)).collect())
}

/// Case-fold a mailbox name for comparison with [`EXCLUDED_NAMES`].
///
/// Letters are lowercased, the Turkish dotted and dotless capitals and small
/// letters all fold to `i`, and a letter followed by a combining accent is
/// composed into the single accented letter (Unicode NFC for the letters the
/// list uses), so "Çöp" written with combining marks still matches. Mail on
/// macOS often stores decomposed names.
pub fn fold(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            'İ' | 'ı' => folded.push('i'),
            _ => folded.extend(c.to_lowercase()),
        }
    }
    compose(&folded)
}

/// Compose a lowercase base letter and a following combining mark into one
/// letter. Only the pairs [`EXCLUDED_NAMES`] needs are listed: a name with any
/// other accented letter cannot match the list in either form, so leaving it
/// decomposed changes no result.
fn compose(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(base) = chars.next() {
        let composed = chars.peek().and_then(|&mark| {
            Some(match (base, mark) {
                ('e', '\u{301}') => 'é',
                ('o', '\u{308}') => 'ö',
                ('u', '\u{308}') => 'ü',
                ('c', '\u{327}') => 'ç',
                ('s', '\u{327}') => 'ş',
                ('g', '\u{306}') => 'ğ',
                // "İ" lowercases to "i" plus a combining dot above.
                ('i', '\u{307}') => 'i',
                _ => return None,
            })
        });
        match composed {
            Some(letter) => {
                chars.next();
                out.push(letter);
            }
            None => out.push(base),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_mail_pick_encodes_exact_utf8_fields_and_rejects_noncanonical_strings() {
        let uuid = "11111111-AAAA-4AAA-8AAA-111111111111";
        let address = "work@example.test";
        let id = MacMailPick::encode(uuid, "İş", address).unwrap();
        assert_eq!(
            id,
            concat!(
                "mac-mail:v1:11111111-AAAA-4AAA-8AAA-111111111111:",
                "3e8ce98ce0a456448f45245fb3294ac2a51aaa5701358ce766c44a9ec865853c"
            )
        );
        assert_eq!(MacMailPick::parse(&id).unwrap().account_uuid(), uuid);
        for (u, n, a) in [
            (uuid.to_ascii_lowercase(), "İş", address),
            (uuid.to_owned(), "İŞ", address),
            (uuid.to_owned(), "İş", "Work@example.test"),
        ] {
            assert_ne!(MacMailPick::encode(&u, n, a).unwrap(), id);
        }
        assert_ne!(
            MacMailPick::encode(uuid, "a", "bc"),
            MacMailPick::encode(uuid, "ab", "c"),
        );
        let (prefix, digest) = id.rsplit_once(':').unwrap();
        for malformed in [
            uuid.to_owned(),
            id.replace("v1:", "v2:"),
            id.replace("-AAAA-", "-ZZZZ-"),
            format!("{prefix}:{}", digest.to_ascii_uppercase()),
            format!("{prefix}:{}", &digest[..63]),
            format!("{id}:extra"),
        ] {
            assert!(MacMailPick::parse(&malformed).is_none(), "{malformed}");
        }
    }

    #[test]
    fn a_mailbox_belongs_to_the_account_in_its_authority() {
        assert_eq!(
            readable_account("imap://A1B2-UUID/INBOX").as_deref(),
            Some("A1B2-UUID")
        );
        assert_eq!(
            readable_account("ews://A1B2-UUID/Projects/2026").as_deref(),
            Some("A1B2-UUID")
        );
        assert_eq!(
            readable_account("local:///Archive").as_deref(),
            Some("local://")
        );
        // Opaque ids from other sources are not mailbox URLs.
        assert_eq!(readable_account("00AB12"), None);
        assert!(!is_excluded("00AB12"));
    }

    #[test]
    fn junk_spam_and_trash_are_excluded_by_name_with_their_subfolders() {
        for url in [
            "imap://acct/Junk",
            "imap://acct/JUNK",
            "imap://acct/Junk%20E-mail",
            "imap://acct/Deleted%20Messages",
            "imap://acct/Deleted%20Items/2024",
            "imap://acct/%5BGmail%5D/Spam",
            "imap://acct/%5BGmail%5D/Trash",
            "imap://acct/%5BGmail%5D/Bin",
            "imap://acct/Bulk%20Mail",
            "imap://acct/Infected%20Items",
            "imap://acct/Papierkorb",
            "imap://acct/Gereksiz",
            "imap://acct/%C3%87%C3%B6p%20Kutusu",
            // The same name with combining marks (C + U+0327, o + U+0308).
            "imap://acct/C%CC%A7o%CC%88p%20Kutusu",
            "imap://acct/%C4%B0stenmeyen",
            "imap://acct/istenmeyen",
            "imap://acct/S%C4%B0L%C4%B0NM%C4%B0%C5%9E%20%C3%96%C4%9EELER",
            "imap://acct/Inbox%2FJunk",
            // Undecodable paths fail closed.
            "imap://acct/%FF",
            "imap://acct/%G1",
        ] {
            assert!(is_excluded(url), "{url}");
            assert_eq!(readable_account(url), None, "{url}");
        }
        for url in [
            "imap://acct/INBOX",
            "imap://acct/Junkyard",
            "imap://acct/Sent%20Messages",
            "imap://acct/Archive/Trash%20talk",
            "imap://acct",
        ] {
            assert!(!is_excluded(url), "{url}");
            assert_eq!(readable_account(url).as_deref(), Some("acct"), "{url}");
        }
    }

    #[test]
    fn every_listed_name_folds_to_itself_in_either_unicode_form() {
        for name in EXCLUDED_NAMES {
            assert!(
                excluded_names().contains(&fold(&name.to_uppercase())),
                "{name}"
            );
            let decomposed: String = name
                .chars()
                .flat_map(|c| match c {
                    'é' => vec!['e', '\u{301}'],
                    'É' => vec!['E', '\u{301}'],
                    'ö' => vec!['o', '\u{308}'],
                    'Ö' => vec!['O', '\u{308}'],
                    'ü' => vec!['u', '\u{308}'],
                    'ç' => vec!['c', '\u{327}'],
                    'Ç' => vec!['C', '\u{327}'],
                    'ş' => vec!['s', '\u{327}'],
                    'ğ' => vec!['g', '\u{306}'],
                    'İ' => vec!['I', '\u{307}'],
                    other => vec![other],
                })
                .collect();
            assert!(excluded_names().contains(&fold(&decomposed)), "{name}");
        }
    }
}
