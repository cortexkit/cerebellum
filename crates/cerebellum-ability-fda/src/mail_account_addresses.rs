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
use mail_membership::{LabelRows, SPARSE_LABEL_LIMIT};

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
            || !indexed(&reader, manifest::MAIL_ACCOUNT_INBOX, Plan::Direct)?
            || !indexed(&reader, manifest::MAIL_ACCOUNT_RECIPIENTS, Plan::Recipients)?
        {
            return Ok(());
        }
        let labelled = manifest::has_mail_labels(&reader).map_err(sql_error)?;
        let sparse =
            labelled && indexed(&reader, manifest::MAIL_LABEL_PAGE, Plan::Sparse).unwrap_or(false);
        let dense = labelled
            && indexed(&reader, manifest::MAIL_ACCOUNT_LABEL, Plan::Dense).unwrap_or(false);
        let boxes = account_mailboxes(&reader, keys)?;
        for (key, boxes) in boxes {
            if now() >= deadline {
                break;
            }
            let mut homes: Vec<_> = if sparse || dense {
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
            homes.sort_unstable();
            let sample = Sample {
                reader: &reader,
                homes: &homes,
                sparse,
                dense,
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

#[derive(Clone, Copy)]
enum Plan {
    Direct,
    Recipients,
    Dense,
    Sparse,
    ByIds,
}

fn indexed(reader: &SqliteReader, sql: &str, plan: Plan) -> Result<bool> {
    // Inferring account names must not scan or sort messages or recipients
    // before applying a sample limit. Scanning the narrow label links is fine
    // when the count says there are few matching messages to look up.
    let (alias, prefix) = match plan {
        Plan::Direct | Plan::Dense => ("m", "mailbox=?"),
        Plan::Recipients => ("r", "message=?"),
        Plan::Sparse | Plan::ByIds => ("m", "rowid=?"),
    };
    let mut found = false;
    let mut pair = false;
    let mut scan_or_sort = false;
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    let visit = |row: &SqliteRow<'_>| {
        let detail = borrowed_text(row, 3)?.unwrap_or_default();
        let scan_labels = matches!(plan, Plan::Sparse)
            && (detail == "SCAN l" || detail.starts_with("SCAN l USING "));
        scan_or_sort |=
            (detail.starts_with("SCAN ") && !scan_labels) || detail.contains("TEMP B-TREE");
        found |= mail_membership::seeks(detail, alias, prefix);
        pair |= mail_membership::pair_seeks(detail);
        Ok(())
    };
    match plan {
        Plan::Direct | Plan::Recipients => reader.query(&explain, [0_i64, 1], visit),
        Plan::Dense => reader.query(&explain, [0_i64, 1, 2], visit),
        Plan::Sparse => reader.query(&explain, [0_i64], visit),
        Plan::ByIds => reader.query(&explain, [], visit),
    }
    .map_err(sql_error)?;
    Ok(found && (!matches!(plan, Plan::Dense) || pair) && !scan_or_sort)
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

#[derive(Clone, Copy)]
enum Folder {
    Inbox,
    Sent,
    Other,
}

struct Sample<'a> {
    reader: &'a SqliteReader,
    homes: &'a [i64],
    sparse: bool,
    dense: bool,
}

impl Sample<'_> {
    fn recent(&self, mailbox: i64, limit: i64, folder: Folder) -> Result<Vec<SampleRow>> {
        let mut rows = Vec::new();
        self.reader
            .query(manifest::MAIL_ACCOUNT_INBOX, (mailbox, limit), |row| {
                push_sample(&mut rows, row, folder)
            })
            .map_err(sql_error)?;
        // Messages filed in other folders can corroborate an account name,
        // but probing every folder's labels would spend the lookup budget on archives.
        if matches!(folder, Folder::Other) || self.homes.len() <= 1 {
            return Ok(rows);
        }
        match mail_membership::label_rows(self.reader, mailbox, SPARSE_LABEL_LIMIT)? {
            LabelRows::Sparse if self.sparse => {
                self.sparse_rows(mailbox, limit, folder, &mut rows)?;
                keep_recent(&mut rows, limit);
            }
            LabelRows::Dense if self.dense => {
                // Each home supplies an indexed, date-ordered stream. Merge
                // bounded samples rather than sorting the entire label.
                for &home in self.homes.iter().filter(|&&id| id != mailbox) {
                    self.reader
                        .query(
                            manifest::MAIL_ACCOUNT_LABEL,
                            (home, limit, mailbox),
                            |row| push_sample(&mut rows, row, folder),
                        )
                        .map_err(sql_error)?;
                    keep_recent(&mut rows, limit);
                }
            }
            _ => (),
        }
        Ok(rows)
    }

    fn sparse_rows(
        &self,
        mailbox: i64,
        limit: i64,
        folder: Folder,
        rows: &mut Vec<SampleRow>,
    ) -> Result<()> {
        // Sort only the bounded set of label hits, and copy address text only
        // for the messages that can make the sample.
        let mut keys: Vec<(Option<i64>, i64)> = Vec::new();
        self.reader
            .query(manifest::MAIL_LABEL_PAGE, [mailbox], |row| {
                let home: Option<i64> = row.get(2)?;
                if home.is_some_and(|id| id != mailbox && self.homes.binary_search(&id).is_ok()) {
                    keys.push((row.get(1)?, row.get(0)?));
                }
                Ok(())
            })
            .map_err(sql_error)?;
        keys.sort_unstable_by(|a, b| b.cmp(a));
        keys.dedup();
        keys.truncate(limit as usize);
        if !keys.is_empty() {
            let ids: Vec<_> = keys.into_iter().map(|(_, id)| id).collect();
            let sql = manifest::mail_account_by_ids(&ids);
            if indexed(self.reader, &sql, Plan::ByIds).unwrap_or(false) {
                self.reader
                    .query(&sql, [], |row| push_sample(rows, row, folder))
                    .map_err(sql_error)?;
            }
        }
        Ok(())
    }
}

fn push_sample(rows: &mut Vec<SampleRow>, row: &SqliteRow<'_>, folder: Folder) -> SqliteResult<()> {
    let sender = if matches!(folder, Folder::Inbox) {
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
}

fn keep_recent(rows: &mut Vec<SampleRow>, limit: i64) {
    rows.sort_unstable_by(|a, b| b.cmp(a));
    rows.truncate(limit as usize);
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
        inbox.extend(sample.recent(*mailbox, INBOX_MESSAGES, Folder::Inbox)?);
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
    let sent = sample_senders(sample, &boxes.sent, Folder::Sent)?;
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
    let senders = sample_senders(sample, &boxes.other, Folder::Other)?;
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

fn sample_senders(
    sample: &Sample<'_>,
    mailboxes: &[i64],
    folder: Folder,
) -> Result<SenderEvidence> {
    let mut evidence = SenderEvidence::default();
    for mailbox in mailboxes {
        let rows = sample.recent(*mailbox, SENDER_MESSAGES_PER_MAILBOX, folder)?;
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
