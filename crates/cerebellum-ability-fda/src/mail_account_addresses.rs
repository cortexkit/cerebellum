//! Optional account labels from address evidence in the Envelope Index.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    time::Instant,
};

use cerebellum_ability::{
    caps::ENTRY_BYTES,
    label::clean_mail_label,
    mailboxes::{covering_account, is_sent_folder, parse, percent_decode},
    Token,
};
use cerebellum_macos::ability_store::{
    SqlitePreflight, SqliteReader, SqliteResult, SqliteRow, StoreDirectory,
};

use super::{
    borrowed_text, in_snapshot, mail_membership, manifest, row_limit, sql_error, Result,
    ENVELOPE_INDEX, FAILED, MAX_LISTED_ROWS,
};

const INBOX_MESSAGES: i64 = 200;
const RECIPIENT_ROWS_PER_MESSAGE: i64 = 128;
const SENDER_MESSAGES_PER_MAILBOX: i64 = 1_000;

#[derive(Default)]
struct Mailboxes {
    inbox: Vec<i64>,
    sent: Vec<i64>,
    other: Vec<i64>,
}

pub(super) fn lookup<'a>(
    mail_root: &StoreDirectory,
    keys: impl Iterator<Item = &'a String>,
    deadline: Instant,
) -> BTreeMap<String, String> {
    lookup_with_clock(mail_root, keys, deadline, Instant::now)
}

pub(super) fn lookup_with_clock<'a>(
    mail_root: &StoreDirectory,
    keys: impl Iterator<Item = &'a String>,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
) -> BTreeMap<String, String> {
    let mut keys = keys.peekable();
    if now() >= deadline || keys.peek().is_none() {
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
    // Keep completed account labels even if a later read or closing the
    // snapshot reaches the deadline. Never publish a partial account sample.
    let mut addresses = BTreeMap::new();
    let _ = in_snapshot(&reader, || {
        if !manifest::recognizes(&reader, Token::Mail).map_err(sql_error)?
            || !indexed(
                &reader,
                manifest::MAIL_ACCOUNT_INBOX,
                "m",
                "mailbox=?",
                false,
            )?
            || !indexed(
                &reader,
                manifest::MAIL_ACCOUNT_RECIPIENTS,
                "r",
                "message=?",
                false,
            )?
        {
            return Ok(());
        }
        let labelled = manifest::has_mail_labels(&reader).map_err(sql_error)?;
        let can_sample_labels = !labelled
            || indexed(
                &reader,
                manifest::MAIL_ACCOUNT_LABEL,
                "m",
                "mailbox=?",
                true,
            )?;
        let boxes = account_mailboxes(&reader, keys)?;
        for (key, boxes) in boxes {
            if now() >= deadline {
                break;
            }
            let homes: Vec<_> = if labelled {
                boxes
                    .inbox
                    .iter()
                    .chain(&boxes.sent)
                    .chain(&boxes.other)
                    .copied()
                    .collect()
            } else {
                Vec::new()
            };
            if homes.len() > 1 && !can_sample_labels {
                continue;
            }
            let sample = Sample {
                reader: &reader,
                homes: &homes,
            };
            if let Some(address) = own_address(&sample, &boxes)? {
                if let Some(address) =
                    clean_mail_label(&address).filter(|address| !address.eq_ignore_ascii_case(key))
                {
                    addresses.insert(key.clone(), address);
                }
            }
        }
        Ok(())
    });
    addresses
}

fn indexed(
    reader: &SqliteReader,
    sql: &str,
    alias: &str,
    prefix: &str,
    labelled: bool,
) -> Result<bool> {
    // The Envelope Index has mailbox-leading and message-leading indexes, but
    // their names and trailing columns can vary. A different schema or query
    // plan must not make optional labels scan a whole table or sort a mailbox
    // before applying a sample limit.
    let mut found = false;
    let mut pair = false;
    let mut scan_or_sort = false;
    let plan = format!("EXPLAIN QUERY PLAN {sql}");
    let visit = |row: &SqliteRow<'_>| {
        let detail = borrowed_text(row, 3)?.unwrap_or_default();
        scan_or_sort |= detail.starts_with("SCAN ") || detail.contains("TEMP B-TREE");
        found |= mail_membership::seeks(detail, alias, prefix);
        pair |= mail_membership::pair_seeks(detail);
        Ok(())
    };
    if labelled {
        reader.query(&plan, (0_i64, 1_i64, 2_i64), visit)
    } else {
        reader.query(&plan, (0_i64, 1_i64), visit)
    }
    .map_err(sql_error)?;
    Ok(found && (!labelled || pair) && !scan_or_sort)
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
            let leaf = leaf.unwrap_or_default();
            if leaf.eq_ignore_ascii_case("INBOX") {
                mailboxes.inbox.push(row.get(0)?);
            } else if is_sent_folder(&leaf) {
                mailboxes.sent.push(row.get(0)?);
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
    /// Everybody else who wrote to this address, so that one sender can't
    /// name an account with a few mails.
    senders: HashSet<String>,
}

impl Candidate {
    fn preferred_spelling(&self) -> Option<String> {
        self.spellings
            .iter()
            .min_by(|(left, a), (right, b)| b.cmp(a).then_with(|| left.cmp(right)))
            .map(|(spelling, _)| spelling.clone())
    }
}

type SampleRow = (Option<i64>, i64, Option<String>);

struct Sample<'a> {
    reader: &'a SqliteReader,
    homes: &'a [i64],
}

impl Sample<'_> {
    fn recent(&self, mailbox: i64, limit: i64, inbox: bool) -> Result<Vec<SampleRow>> {
        let mut rows = Vec::new();
        let visit = |rows: &mut Vec<SampleRow>, row: &SqliteRow<'_>| {
            let sender = if inbox {
                borrowed_text(row, 2)?
            } else {
                nonempty_address(row, 2)?
            };
            rows.push((
                row.get(0)?,
                row.get(1)?,
                sender.map(str::to_ascii_lowercase),
            ));
            Ok(())
        };
        self.reader
            .query(manifest::MAIL_ACCOUNT_INBOX, (mailbox, limit), |row| {
                visit(&mut rows, row)
            })
            .map_err(sql_error)?;
        // Each stream has indexed date order. Merge bounded samples rather
        // than sorting the label's whole contents in the Envelope Index.
        for &home in self.homes.iter().filter(|&&id| id != mailbox) {
            self.reader
                .query(
                    manifest::MAIL_ACCOUNT_LABEL,
                    (home, limit, mailbox),
                    |row| visit(&mut rows, row),
                )
                .map_err(sql_error)?;
            rows.sort_unstable_by(|a, b| b.cmp(a));
            rows.truncate(limit as usize);
        }
        Ok(rows)
    }
}

/// The address that most of the Inbox was sent to, if something else agrees.
///
/// People tell their accounts apart by this name when they choose what a Fonso
/// may read, so a wrong one is worse than none: a colleague in copy, a mailing
/// list or a stranger must not become the name of somebody's account. Whenever
/// two addresses could be the account's own, it stays unnamed.
fn own_address(sample: &Sample<'_>, boxes: &Mailboxes) -> Result<Option<String>> {
    let mut inbox = Vec::new();
    for mailbox in &boxes.inbox {
        inbox.extend(sample.recent(*mailbox, INBOX_MESSAGES, true)?);
        inbox.sort_unstable_by(|a, b| b.cmp(a));
        inbox.dedup_by_key(|row| row.1);
        inbox.truncate(INBOX_MESSAGES as usize);
    }
    let mut candidates: HashMap<String, Candidate> = HashMap::new();
    for (_, id, sender) in &inbox {
        let mut rows = 0;
        let mut recipients = HashSet::new();
        sample
            .reader
            .query(
                manifest::MAIL_ACCOUNT_RECIPIENTS,
                (*id, RECIPIENT_ROWS_PER_MESSAGE + 1),
                |row| {
                    rows += 1;
                    if let Some(address) = nonempty_address(row, 0)? {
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
            if let Some(sender) = sender.as_ref().filter(|sender| **sender != key) {
                candidate.senders.insert(sender.clone());
            }
            candidate.messages += usize::from(counted.insert(key));
            *candidate.spellings.entry(spelling).or_default() += 1;
        }
    }
    // Whoever wrote most of the Sent folder owns the account.
    let sent = sample_senders(sample, &boxes.sent)?;
    let owners: Vec<_> = candidates
        .iter()
        .filter(|(address, _)| sent.most.contains(*address))
        .collect();
    if let [(_, owner)] = owners[..] {
        return Ok(owner.preferred_spelling());
    }
    if !owners.is_empty() {
        return Ok(None);
    }
    let share =
        |candidate: &Candidate| candidate.messages >= 3 && candidate.messages * 4 >= inbox.len();
    let most = candidates
        .values()
        .map(|candidate| candidate.messages)
        .max();
    let top: Vec<_> = candidates
        .iter()
        .filter(|(_, candidate)| Some(candidate.messages) == most && share(candidate))
        .collect();
    if top.is_empty() {
        return Ok(None);
    }
    let senders = sample_senders(sample, &boxes.other)?;
    let dominant = |address: &String| senders.dominant.contains(address);
    let among = |known: &HashSet<String>| {
        top.iter()
            .copied()
            .filter(|(address, _)| known.contains(*address))
            .collect::<Vec<_>>()
    };
    let confirmed = among(&senders.dominant);
    let found = if !confirmed.is_empty() {
        // Somebody else with a folder of their own only matters with a real
        // share of this Inbox.
        only(&confirmed).filter(|(own, _)| {
            !candidates
                .iter()
                .any(|(address, other)| address != *own && dominant(address) && share(other))
        })
    } else if candidates.keys().any(dominant) {
        // The person's sent mail under a name unknown here, or a colleague's
        // folder: nobody can tell.
        None
    } else {
        let observed = among(&senders.observed);
        if observed.is_empty() {
            only(&top).filter(|(_, candidate)| {
                candidate.messages >= 5
                    && candidate.messages * 5 >= inbox.len() * 3
                    && candidate.senders.len() >= 3
            })
        } else {
            only(&observed)
        }
    };
    Ok(found.and_then(|(_, candidate)| candidate.preferred_spelling()))
}

/// The one that was found, or nothing when there are several.
fn only<T: Copy>(found: &[T]) -> Option<T> {
    match found {
        [one] => Some(*one),
        _ => None,
    }
}

#[derive(Default)]
struct SenderEvidence {
    observed: HashSet<String>,
    /// Wrote at least half of a folder.
    most: HashSet<String>,
    /// The same, with at least three mails.
    dominant: HashSet<String>,
}

fn sample_senders(sample: &Sample<'_>, mailboxes: &[i64]) -> Result<SenderEvidence> {
    let mut evidence = SenderEvidence::default();
    for mailbox in mailboxes {
        let rows = sample.recent(*mailbox, SENDER_MESSAGES_PER_MAILBOX, false)?;
        let sampled = rows.len();
        let mut counts = HashMap::new();
        for (_, _, address) in rows {
            if let Some(address) = address {
                *counts.entry(address).or_insert(0) += 1;
            }
        }
        for (address, count) in counts {
            if count * 2 >= sampled {
                evidence.most.insert(address.clone());
                if count >= 3 {
                    evidence.dominant.insert(address.clone());
                }
            }
            evidence.observed.insert(address);
        }
    }
    Ok(evidence)
}

fn nonempty_address<'a>(row: &'a SqliteRow<'_>, column: usize) -> SqliteResult<Option<&'a str>> {
    Ok(borrowed_text(row, column)?
        .filter(|text| !text.is_empty() && text.len() <= ENTRY_BYTES && !text.contains('\0')))
}
