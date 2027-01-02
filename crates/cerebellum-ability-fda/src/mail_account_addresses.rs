//! Optional account labels from address evidence in the Envelope Index.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    time::Instant,
};

use cerebellum_ability::{
    caps::ENTRY_BYTES,
    label::clean_mail_label,
    mailboxes::{covering_account, parse, percent_decode},
    Token,
};
use cerebellum_macos::ability_store::{SqlitePreflight, SqliteReader, StoreDirectory};

use super::{
    borrowed_text, in_snapshot, manifest, row_limit, sql_error, Result, ENVELOPE_INDEX, FAILED,
    MAX_LISTED_ROWS,
};

const INBOX_MESSAGES: i64 = 200;
const RECIPIENT_ROWS_PER_MESSAGE: i64 = 128;

#[derive(Default)]
struct Mailboxes {
    inbox: Vec<i64>,
    other: Vec<i64>,
}

pub(super) fn lookup<'a>(
    mail_root: &StoreDirectory,
    keys: impl Iterator<Item = &'a String>,
    deadline: Instant,
) -> BTreeMap<String, String> {
    let mut keys = keys.peekable();
    if keys.peek().is_none() || Instant::now() >= deadline {
        return BTreeMap::new();
    }
    // Accounts4 and the index cannot be open together in the private SQLite
    // VFS. Reuse the directory selected by the primary listing, not a new
    // discovery, and read the optional evidence in a checked snapshot.
    let Ok(preflight) = SqlitePreflight::read(mail_root, Path::new(ENVELOPE_INDEX)) else {
        return BTreeMap::new();
    };
    let Ok(reader) = preflight.open_read_only(deadline) else {
        return BTreeMap::new();
    };
    in_snapshot(&reader, || {
        if !manifest::recognizes(&reader, Token::Mail).map_err(sql_error)? || !indexed(&reader)? {
            return Ok(BTreeMap::new());
        }
        let boxes = account_mailboxes(&reader, keys)?;
        let mut addresses = BTreeMap::new();
        for (key, boxes) in boxes {
            if let Some(address) = own_address(&reader, &boxes)? {
                if let Some(address) =
                    clean_mail_label(&address).filter(|address| !address.eq_ignore_ascii_case(key))
                {
                    addresses.insert(key.clone(), address);
                }
            }
        }
        Ok(addresses)
    })
    .unwrap_or_default()
}

fn indexed(reader: &SqliteReader) -> Result<bool> {
    // The Envelope Index has mailbox-leading and message-leading indexes, but
    // their names and trailing columns can vary. A different schema or query
    // plan must not turn optional labels into a whole-table scan.
    fn seeks(
        reader: &SqliteReader,
        sql: &str,
        params: (&str, &str),
        alias: &str,
        prefix: &str,
    ) -> Result<bool> {
        let mut found = false;
        let seek = format!("SEARCH {alias} USING ");
        reader
            .query(&format!("EXPLAIN QUERY PLAN {sql}"), params, |row| {
                let detail = borrowed_text(row, 3)?.unwrap_or_default();
                found |= detail.starts_with(&seek)
                    && detail
                        .rsplit_once(" (")
                        .is_some_and(|(_, constraints)| constraints.starts_with(prefix));
                Ok(())
            })
            .map_err(sql_error)?;
        Ok(found)
    }
    Ok(seeks(
        reader,
        manifest::MAIL_ACCOUNT_INBOX,
        ("0", "1"),
        "m",
        "mailbox=?",
    )? && seeks(
        reader,
        manifest::MAIL_ACCOUNT_RECIPIENTS,
        ("0", "1"),
        "r",
        "message=?",
    )? && seeks(
        reader,
        manifest::MAIL_ACCOUNT_SENDER,
        ("0", "a"),
        "m",
        "mailbox=?",
    )?)
}

fn account_mailboxes<'a>(
    reader: &SqliteReader,
    keys: impl Iterator<Item = &'a String>,
) -> Result<BTreeMap<&'a String, Mailboxes>> {
    let mut boxes: BTreeMap<_, _> = keys.map(|key| (key, Mailboxes::default())).collect();
    let mut listed = 0;
    // The account label is also shown on an individually picked mailbox. Use
    // evidence from the whole account, even if its Inbox was not picked. Only
    // the inferred address can leave this lookup, not the underlying mail.
    reader
        .query(manifest::MAIL_ACCOUNT_MAILBOXES, [row_limit()], |row| {
            listed += 1;
            let Some(url) = borrowed_text(row, 1)? else {
                return Ok(());
            };
            let Some(parts) = parse(url) else {
                return Ok(());
            };
            let key = parts.authority.to_ascii_lowercase();
            let Some(mailboxes) = boxes.get_mut(&key) else {
                return Ok(());
            };
            if parts.scheme.eq_ignore_ascii_case("local") || covering_account(url).is_none() {
                return Ok(());
            }
            let leaf = parts.path.rsplit('/').next().and_then(percent_decode);
            if leaf.is_some_and(|name| name.eq_ignore_ascii_case("INBOX")) {
                mailboxes.inbox.push(row.get(0)?);
            } else {
                mailboxes.other.push(row.get(0)?);
            }
            Ok(())
        })
        .map_err(sql_error)?;
    if listed > MAX_LISTED_ROWS {
        return Err(FAILED);
    }
    Ok(boxes)
}

#[derive(Default)]
struct Candidate {
    messages: usize,
    spellings: HashMap<String, usize>,
}

impl Candidate {
    fn preferred_spelling(&self) -> Option<String> {
        self.spellings
            .iter()
            .min_by(|(left, a), (right, b)| b.cmp(a).then_with(|| left.cmp(right)))
            .map(|(spelling, _)| spelling.clone())
    }
}

fn own_address(reader: &SqliteReader, boxes: &Mailboxes) -> Result<Option<String>> {
    let mut inbox: Vec<(Option<i64>, i64)> = Vec::new();
    for mailbox in &boxes.inbox {
        reader
            .query(
                manifest::MAIL_ACCOUNT_INBOX,
                (*mailbox, INBOX_MESSAGES),
                |row| {
                    inbox.push((row.get(1)?, row.get(0)?));
                    Ok(())
                },
            )
            .map_err(sql_error)?;
        inbox.sort_unstable_by(|a, b| b.cmp(a));
        inbox.truncate(INBOX_MESSAGES as usize);
    }
    let mut candidates: HashMap<String, Candidate> = HashMap::new();
    for (_, id) in &inbox {
        let mut rows = 0;
        let mut recipients = HashSet::new();
        reader
            .query(
                manifest::MAIL_ACCOUNT_RECIPIENTS,
                (*id, RECIPIENT_ROWS_PER_MESSAGE + 1),
                |row| {
                    rows += 1;
                    if let Some(address) = borrowed_text(row, 0)?.filter(|text| {
                        !text.is_empty() && text.len() <= ENTRY_BYTES && !text.contains('\0')
                    }) {
                        recipients.insert(address.to_owned());
                    }
                    Ok(())
                },
            )
            .map_err(sql_error)?;
        // A partial header could change the winner. Leave this account unnamed
        // rather than count only the first recipients of an oversized message.
        if rows > RECIPIENT_ROWS_PER_MESSAGE {
            return Ok(None);
        }
        let mut counted = HashSet::new();
        for spelling in recipients {
            let key = spelling.to_ascii_lowercase();
            let candidate = candidates.entry(key.clone()).or_default();
            candidate.messages += usize::from(counted.insert(key));
            *candidate.spellings.entry(spelling).or_default() += 1;
        }
    }
    let mut ranked: Vec<_> = candidates.into_iter().collect();
    ranked.sort_unstable_by(|(left, a), (right, b)| {
        b.messages.cmp(&a.messages).then_with(|| left.cmp(right))
    });
    for (address, candidate) in &ranked {
        for mailbox in &boxes.other {
            let mut sent = false;
            reader
                .query(
                    manifest::MAIL_ACCOUNT_SENDER,
                    (*mailbox, address.as_str()),
                    |_| {
                        sent = true;
                        Ok(())
                    },
                )
                .map_err(sql_error)?;
            if sent {
                return Ok(candidate.preferred_spelling());
            }
        }
    }
    Ok(ranked.first().and_then(|(_, candidate)| {
        (candidate.messages >= 5 && candidate.messages * 5 >= inbox.len() * 3)
            .then(|| candidate.preferred_spelling())
            .flatten()
    }))
}
