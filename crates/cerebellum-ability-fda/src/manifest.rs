//! The parts of the public, reverse-engineered chat.db, Envelope Index and
//! Accounts4 schemas that the reader uses. Additional tables and columns are
//! immaterial. Sources: github.com/johnlarkin1/imessage-schema, the Envelope
//! Index schema at kb.macfor.io/docs/communication/mail/envelope-index, the
//! on-disk layout in redpop/apple-mail-mcp's docs/architecture.md (Reading a
//! body), and the same document's Account names section for Accounts4.

use std::path::PathBuf;

use cerebellum_ability::{
    ids::apple_nanoseconds_to_unix_ms,
    mailboxes::{self, MailboxUrl},
    Token,
};
use cerebellum_macos::ability_store::{SqliteReader, SqliteResult};

pub(crate) struct Table {
    pub(crate) columns: &'static [&'static str],
    pub(crate) info: &'static str,
    pub(crate) name: &'static str,
}

macro_rules! table {
    ($name:ident: $($column:ident),+ $(,)?) => {
        Table {
            columns: &[$(stringify!($column)),+],
            info: concat!("PRAGMA main.table_info(", stringify!($name), ")"),
            name: stringify!($name),
        }
    };
}

// Message id = message.guid, conversation id = chat.guid. Foreign keys use
// the SQLite row ids, not the public ids.
const MESSAGES: &[Table] = &[
    table!(chat: ROWID, guid, display_name, chat_identifier, service_name),
    table!(handle: ROWID, id),
    table!(chat_handle_join: chat_id, handle_id),
    table!(message: ROWID, guid, date, is_from_me, handle_id, text, attributedBody),
    table!(chat_message_join: chat_id, message_id),
];

// Mailbox id = mailboxes.url, message id = messages.ROWID in decimal. The
// latter names the .emlx file and is distinct from the RFC Message-ID.
const MAIL: &[Table] = &[
    table!(mailboxes: ROWID, url),
    table!(messages: ROWID, mailbox, date_received, sender, subject, read, flagged, deleted),
    table!(addresses: ROWID, address, comment),
    table!(subjects: ROWID, subject),
    RECIPIENTS,
];

// The mail page query also selects these rows by ROWID, without declaring it.
const RECIPIENTS: Table = table!(recipients: message, address, type, position);

/// `~/Library/Accounts/Accounts4.sqlite`, read only to name Mail's accounts.
/// A mailbox URL's authority is the account's `ZIDENTIFIER`.
/// `ZACCOUNTDESCRIPTION` is the name Mail shows, `ZUSERNAME` the address, and
/// `ZPARENTACCOUNT` the `Z_PK` of the account whose name a nameless Mail
/// account (such as an iCloud or Google mail child account) is shown under.
pub(crate) const ACCOUNTS: &[Table] = &[table!(ZACCOUNT:
    Z_PK, ZIDENTIFIER, ZACCOUNTDESCRIPTION, ZUSERNAME, ZPARENTACCOUNT)];

pub(crate) fn tables(token: Token) -> Option<&'static [Table]> {
    match token {
        Token::Messages => Some(MESSAGES),
        Token::Mail => Some(MAIL),
        _ => None,
    }
}

/// Contacts, read only to name the people the person has chats with:
/// `AddressBook-v22.abcddb`, the Core Data store the Contacts app keeps in
/// `~/Library/Application Support/AddressBook/` and in each account folder
/// `Sources/<id>/` below it. A card's id and name parts, and its phone numbers
/// and email addresses, are the only values read. Phone and email rows point at
/// their card's `Z_PK` through `ZOWNER`. Source: the schema as read by
/// github.com/nbramia/LifeOS scripts/apple_data_export.py.
pub(crate) const CONTACTS: &[Table] = &[
    table!(ZABCDRECORD: Z_PK, ZUNIQUEID, ZFIRSTNAME, ZLASTNAME, ZORGANIZATION),
    table!(ZABCDPHONENUMBER: ZOWNER, ZFULLNUMBER),
    table!(ZABCDEMAILADDRESS: ZOWNER, ZADDRESS),
];

/// The Contacts store's file name, at the AddressBook root and in each source.
pub(crate) const CONTACTS_DATABASE: &str = "AddressBook-v22.abcddb";

/// Each phone number and email address with its card. Rows of a card that is
/// not a person (a group) never own an address, so the join leaves them out.
/// ?1 is one more than the most rows the reader accepts.
pub(crate) const CONTACT_ADDRESSES: &str =
    "SELECT r.ZUNIQUEID, r.ZFIRSTNAME, r.ZLASTNAME, r.ZORGANIZATION, v.address, r.Z_PK
    FROM (SELECT ZOWNER AS owner, ZFULLNUMBER AS address FROM main.ZABCDPHONENUMBER
        UNION ALL SELECT ZOWNER, ZADDRESS FROM main.ZABCDEMAILADDRESS) v
    JOIN main.ZABCDRECORD r ON r.Z_PK = v.owner
    WHERE v.address IS NOT NULL AND r.ZUNIQUEID IS NOT NULL
    LIMIT ?1";

pub(crate) fn recognizes(reader: &SqliteReader, token: Token) -> SqliteResult<bool> {
    match tables(token) {
        Some(tables) => recognizes_tables(reader, tables),
        None => Ok(false),
    }
}

pub(crate) fn recognizes_tables(reader: &SqliteReader, tables: &[Table]) -> SqliteResult<bool> {
    // SQLite's BINARY collation compares in the database's encoding. Page
    // seek and sort must use the same UTF-8 byte order as the Rust cursor.
    let mut utf8 = false;
    reader.query("PRAGMA main.encoding", [], |row| {
        utf8 = row.get::<_, String>(0)? == "UTF-8";
        Ok(())
    })?;
    if !utf8 {
        return Ok(false);
    }
    for table in tables {
        let mut exists = false;
        reader.query(
            "SELECT name FROM main.sqlite_schema WHERE type = 'table' AND name = ?1 COLLATE NOCASE",
            [table.name],
            |_| {
                exists = true;
                Ok(())
            },
        )?;
        if !exists {
            return Ok(false);
        }
        let mut columns = Vec::new();
        reader.query(table.info, [], |row| {
            columns.push(row.get::<_, String>(1)?);
            Ok(())
        })?;
        if !table.columns.iter().all(|required| {
            columns
                .iter()
                .any(|present| present.eq_ignore_ascii_case(required))
        }) {
            return Ok(false);
        }
        // The queries join every table with a declared ROWID, and recipients,
        // by ROWID.
        let joined_by_rowid = table.columns.contains(&"ROWID") || table.name == RECIPIENTS.name;
        if joined_by_rowid && !has_unique_rowids(reader, table.name)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A join on `ROWID` matches at most one row only if the table's `ROWID` is
/// the implicit rowid or an alias of it. A declared column of that name
/// shadows the implicit key and may repeat or be NULL, which would repeat
/// joined rows and make a page look longer than it is.
///
/// `PRAGMA table_list` needs SQLite 3.37. An older system SQLite ignores it
/// and returns no rows, so the store is not recognized.
fn has_unique_rowids(reader: &SqliteReader, table: &'static str) -> SqliteResult<bool> {
    // PRAGMA arguments cannot be bound; `table` is one of the manifest's own
    // literal table names.
    let mut rowid_table = false;
    reader.query(&format!("PRAGMA main.table_list('{table}')"), [], |row| {
        // type and wr (WITHOUT ROWID) in SQLite's table list.
        rowid_table = row.get::<_, String>(2)? == "table" && row.get::<_, i64>(4)? == 0;
        Ok(())
    })?;
    if !rowid_table {
        return Ok(false);
    }

    let mut declared_alias = None;
    let mut key_columns = 0;
    // table_xinfo includes generated columns, which can also shadow ROWID.
    reader.query(&format!("PRAGMA main.table_xinfo('{table}')"), [], |row| {
        let key = row.get::<_, i64>(5)?;
        if key > 0 {
            key_columns += 1;
        }
        if row.get::<_, String>(1)?.eq_ignore_ascii_case("rowid") {
            let integer = row.get::<_, String>(2)?.eq_ignore_ascii_case("INTEGER");
            let ordinary = row.get::<_, i64>(6)? == 0;
            declared_alias = Some(key == 1 && integer && ordinary);
        }
        Ok(())
    })?;
    let Some(alias_candidate) = declared_alias else {
        return Ok(true);
    };
    if !alias_candidate || key_columns != 1 {
        return Ok(false);
    }

    // A real alias uses the rowid B-tree, not a separate primary-key index.
    // In particular, SQLite's column-level INTEGER PRIMARY KEY DESC is not
    // an alias even though table_xinfo shows INTEGER and a single key column.
    let mut separate_key = false;
    reader.query(&format!("PRAGMA main.index_list('{table}')"), [], |row| {
        separate_key |= row.get::<_, String>(3)? == "pk";
        Ok(())
    })?;
    Ok(!separate_key)
}

/// One row per chat and membership row: the chat's guid, title, identifier,
/// service, the member's handle id, the last-message date, and whether a
/// membership row is present (a chat without members still has one row,
/// with no membership row).
macro_rules! chats {
    ($last_date:expr, $join:expr, $where:expr) => {
        concat!(
            "SELECT c.guid, c.display_name, c.chat_identifier, c.service_name, h.id, ",
            $last_date,
            ", ch.chat_id IS NOT NULL FROM main.chat c
              LEFT JOIN main.chat_handle_join ch ON ch.chat_id = c.ROWID
              LEFT JOIN main.handle h ON h.ROWID = ch.handle_id ",
            $join,
            $where,
            " ORDER BY c.ROWID"
        )
    };
}

/// The latest dated message of every chat, computed once for all chats.
macro_rules! chat_last_dates {
    () => {
        "(SELECT cm.chat_id AS chat_id, max(m.date) AS last FROM main.chat_message_join cm
            JOIN main.message m ON m.ROWID = cm.message_id
            WHERE m.date <> 0 GROUP BY cm.chat_id)"
    };
}

/// Every chat with its participants, one row per participant. ?1 is one more
/// than the most rows the reader accepts.
pub(crate) const CHAT_LIST: &str = concat!(
    chats!(
        "d.last",
        concat!(
            "LEFT JOIN ",
            chat_last_dates!(),
            " d ON d.chat_id = c.ROWID "
        ),
        ""
    ),
    " LIMIT ?1"
);
pub(crate) const CHAT_BY_GUID: &str = chats!(
    "(SELECT max(m.date) FROM main.chat_message_join cm
        JOIN main.message m ON m.ROWID = cm.message_id
        WHERE cm.chat_id = c.ROWID AND m.date <> 0)",
    "",
    "WHERE c.guid = ?1 COLLATE BINARY"
);
/// Each chat participant once, with the latest dated message among the chats
/// they are in. ?1 is one more than the most rows the reader accepts.
pub(crate) const CHAT_PARTICIPANTS: &str = concat!(
    "SELECT h.id, max(d.last) FROM main.chat_handle_join ch
    JOIN main.handle h ON h.ROWID = ch.handle_id
    LEFT JOIN ",
    chat_last_dates!(),
    " d ON d.chat_id = ch.chat_id
    WHERE h.id IS NOT NULL AND h.id <> ''
    GROUP BY h.id COLLATE BINARY LIMIT ?1"
);
pub(crate) const MAILBOX_CHOICES: &str = "SELECT url FROM main.mailboxes";
pub(crate) const MAILBOX_BY_URL: &str =
    "SELECT url FROM main.mailboxes WHERE url = ?1 COLLATE BINARY";

/// One Mail account's name, address and parent account name, by the account
/// id in a mailbox URL. Up to two rows, so a repeated identifier is seen as
/// ambiguous. The parent name counts only when exactly one row has that key.
pub(crate) const ACCOUNT_BY_IDENTIFIER: &str = "SELECT a.ZACCOUNTDESCRIPTION, a.ZUSERNAME,
        (SELECT CASE WHEN count(*) = 1 THEN max(p.ZACCOUNTDESCRIPTION) END
            FROM main.ZACCOUNT p WHERE p.Z_PK = a.ZPARENTACCOUNT)
    FROM main.ZACCOUNT a WHERE a.ZIDENTIFIER = ?1 COLLATE BINARY LIMIT 2";

/// One page of a chat's messages, ordered and cut in SQL so a long chat is
/// never loaded whole. Every expression mirrors `build_page`, which still runs
/// on the rows returned:
/// - `sort_ms` is `chat_date_ms`: floor division of the nanoseconds, zero and
///   NULL absent. Rows order by it descending with absent last, then by guid
///   bytes, the order `sort_items` uses for messages.
/// - ?2 is `since_ms` (NULL when absent): only rows with a date at or after it.
/// - ?3 is 1 when a cursor resumes the list, with its last key in ?4 (time,
///   NULL when absent) and ?5 (id); only rows strictly after that key follow.
/// - ?6 is one more than the page limit, so the page knows a next one exists.
///
/// `VISIBLE` is replaced by the condition, if any, that limits the chat's
/// messages to the ones the picks let the reader return (see
/// `messages_page_in_chat`). Rows it hides are never read or counted.
const MESSAGES_PAGE_IN_CHAT: &str = "SELECT guid, date, is_from_me, handle, text, body, chat FROM (
    SELECT m.guid AS guid, m.date AS date, m.is_from_me AS is_from_me, h.id AS handle,
        m.text AS text, m.attributedBody AS body, c.guid AS chat,
        CASE WHEN m.date IS NULL OR m.date = 0 THEN NULL
            ELSE m.date / 1000000 - (m.date % 1000000 < 0) + 978307200000 END AS sort_ms
    FROM main.chat c
    JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
    JOIN main.message m ON m.ROWID = cm.message_id
    LEFT JOIN main.handle h ON h.ROWID = m.handle_id
    WHERE c.guid = ?1 COLLATE BINARY VISIBLE)
  WHERE (?2 IS NULL OR (sort_ms IS NOT NULL AND sort_ms >= ?2))
    AND (?3 = 0
      OR (?4 IS NOT NULL AND (sort_ms < ?4 OR sort_ms IS NULL
        OR (sort_ms = ?4 AND guid > ?5 COLLATE BINARY)))
      OR (?4 IS NULL AND sort_ms IS NULL AND guid > ?5 COLLATE BINARY))
  ORDER BY sort_ms IS NULL, sort_ms DESC, guid COLLATE BINARY
  LIMIT ?6";

/// The placeholder in a chat query for the visible-messages condition.
const VISIBLE: &str = "VISIBLE";

/// The visible-messages condition for message rows `m` when a chat's readers
/// may see only some senders: the person's own messages and messages whose
/// sender handle row is one of `senders`. A message with no sender row is
/// hidden. `None` shows every message.
pub(crate) fn visible_condition(senders: Option<&[i64]>) -> String {
    match senders {
        None => String::new(),
        Some(senders) => {
            let list: Vec<_> = senders.iter().map(i64::to_string).collect();
            format!(
                "AND (m.is_from_me = 1 OR m.handle_id IN ({}))",
                list.join(", ")
            )
        }
    }
}

/// `MESSAGES_PAGE_IN_CHAT` with a condition from `visible_condition`.
pub(crate) fn messages_page_in_chat(visible: &str) -> String {
    MESSAGES_PAGE_IN_CHAT.replace(VISIBLE, visible)
}

/// The latest dated message of one chat (?1, its guid) among those a
/// condition from `visible_condition` shows.
pub(crate) fn chat_last_visible_date(visible: &str) -> String {
    "SELECT max(m.date) FROM main.chat c
    JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
    JOIN main.message m ON m.ROWID = cm.message_id
    WHERE c.guid = ?1 COLLATE BINARY AND m.date <> 0 VISIBLE"
        .replace(VISIBLE, visible)
}

/// Each sender handle row of a chat's (?1, its guid) messages other than the
/// person's own, with the handle's id; this includes people who have since
/// left the chat. ?2 is one more than the most rows the reader accepts.
pub(crate) const CHAT_SENDERS: &str = "SELECT DISTINCT m.handle_id, h.id FROM main.chat c
    JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
    JOIN main.message m ON m.ROWID = cm.message_id
    LEFT JOIN main.handle h ON h.ROWID = m.handle_id
    WHERE c.guid = ?1 COLLATE BINARY AND m.is_from_me IS NOT 1
    LIMIT ?2";

// Rows the index flags as deleted are awaiting expunge, not mail the person
// keeps. The column comes from the reverse-engineered schema; a NULL is read as
// not deleted. The caller checks that the row's mailbox is bound and readable.
pub(crate) const MAIL_BY_ID: &str = "SELECT m.ROWID, b.url, m.date_received,
        a.address, a.comment, s.subject, m.read, m.flagged
    FROM main.messages m
    JOIN main.mailboxes b ON b.ROWID = m.mailbox
    LEFT JOIN main.addresses a ON a.ROWID = m.sender
    LEFT JOIN main.subjects s ON s.ROWID = m.subject
    WHERE m.ROWID = ?1 AND (m.deleted IS NULL OR m.deleted = 0)";

/// One page of a mailbox's summaries with their To and Cc recipients, in one
/// statement (one snapshot, no query per message). The parameters and the
/// ordering follow `MESSAGES_PAGE_IN_CHAT`; `sort_ms` is `mail_date_ms` (zero,
/// NULL and seconds whose milliseconds overflow are absent) and ties order by
/// the decimal id's bytes. The first eight columns match `MAIL_BY_ID`;
/// each message repeats once per retained recipient, in recipient order. ?7
/// limits To and Cc independently, with one extra row to mark truncation.
pub(crate) const MAIL_PAGE_IN_MAILBOX: &str =
    "SELECT p.message_rowid, p.url, p.date_received, p.address, p.comment, p.subject, p.read,
        p.flagged, r.type, ra.address, ra.comment
    FROM (SELECT * FROM (
        SELECT m.ROWID AS message_rowid, b.url AS url, m.date_received AS date_received,
            a.address AS address, a.comment AS comment, s.subject AS subject,
            m.read AS read, m.flagged AS flagged,
            CASE WHEN m.date_received IS NULL OR m.date_received = 0
                OR m.date_received > 9223372036854775
                OR m.date_received < -9223372036854775 THEN NULL
                ELSE m.date_received * 1000 END AS sort_ms,
            CAST(m.ROWID AS TEXT) AS sort_id
        FROM main.messages m
        JOIN main.mailboxes b ON b.ROWID = m.mailbox
        LEFT JOIN main.addresses a ON a.ROWID = m.sender
        LEFT JOIN main.subjects s ON s.ROWID = m.subject
        WHERE b.url = ?1 COLLATE BINARY AND (m.deleted IS NULL OR m.deleted = 0))
      WHERE (?2 IS NULL OR (sort_ms IS NOT NULL AND sort_ms >= ?2))
        AND (?3 = 0
          OR (?4 IS NOT NULL AND (sort_ms < ?4 OR sort_ms IS NULL
            OR (sort_ms = ?4 AND sort_id > ?5 COLLATE BINARY)))
          OR (?4 IS NULL AND sort_ms IS NULL AND sort_id > ?5 COLLATE BINARY))
      ORDER BY sort_ms IS NULL, sort_ms DESC, sort_id COLLATE BINARY
      LIMIT ?6) p
    CROSS JOIN (SELECT 0 AS kind UNION ALL SELECT 1) k
    LEFT JOIN main.recipients r ON r.ROWID IN (
        SELECT candidate.ROWID FROM main.recipients candidate
        JOIN main.addresses a ON a.ROWID = candidate.address AND a.address IS NOT NULL
        WHERE candidate.message = p.message_rowid AND candidate.type = k.kind
        ORDER BY candidate.position, candidate.ROWID LIMIT ?7)
    LEFT JOIN main.addresses ra ON ra.ROWID = r.address
    ORDER BY p.sort_ms IS NULL, p.sort_ms DESC, p.sort_id COLLATE BINARY,
        k.kind, r.position, r.ROWID";

// Recipient type 0 is To, 1 is Cc. No Bcc data is returned by the reader.
pub const MAIL_RECIPIENTS: &str = "SELECT r.type, a.address, a.comment FROM main.recipients r
    JOIN main.addresses a ON a.ROWID = r.address
    WHERE r.message = ?1 AND r.type IN (0, 1) ORDER BY r.type, r.position";

/// chat.db dates are nanoseconds since 2001-01-01. Zero is absent.
pub fn chat_date_ms(raw: i64) -> Option<i64> {
    apple_nanoseconds_to_unix_ms(raw)
}

/// Envelope Index dates are Unix seconds. Zero is absent.
pub fn mail_date_ms(raw: i64) -> Option<i64> {
    if raw == 0 {
        return None;
    }
    raw.checked_mul(1_000)
}

/// The mailbox's own name: its decoded path, `None` when it does not decode.
pub(crate) fn mailbox_title(url: &str) -> Option<String> {
    mailboxes::percent_decode(mailboxes::parse(url)?.path)
}

/// An account's row in Accounts4, read by `ACCOUNT_BY_IDENTIFIER`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AccountRow {
    pub description: Option<String>,
    pub username: Option<String>,
    pub parent_description: Option<String>,
}

/// The label and detail a Mail account is offered under. The label is the
/// name Mail shows (the account's description, else its parent account's),
/// and the detail is the account's address. Without a name the label comes
/// from the URL: its user name or host for an old `user@host` URL, else the
/// kind of account, never the account's internal identifier. Local
/// mailboxes are "On My Mac", as Mail calls them.
pub(crate) fn account_label(
    url: &MailboxUrl<'_>,
    row: Option<&AccountRow>,
) -> (String, Option<String>) {
    fn present(text: &Option<String>) -> Option<&str> {
        text.as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    }
    let row = row.cloned().unwrap_or_default();
    let label = present(&row.description)
        .or(present(&row.parent_description))
        .map(str::to_owned)
        .unwrap_or_else(|| fallback_account_label(url));
    let detail = present(&row.username)
        .filter(|username| *username != label)
        .map(str::to_owned);
    (label, detail)
}

fn fallback_account_label(url: &MailboxUrl<'_>) -> String {
    // RFC 5092: an IMAP URL's user part may carry ";AUTH=" and a password
    // after ":"; neither belongs in a label.
    let (user, host) = match url.authority.rsplit_once('@') {
        Some((user, host)) => (user.split([';', ':']).next(), host),
        None => (None, url.authority),
    };
    let host = host.split(':').next().unwrap_or_default();
    let named = user
        .and_then(mailboxes::percent_decode)
        .filter(|user| !user.trim().is_empty())
        .or_else(|| {
            mailboxes::percent_decode(host).filter(|host| host.contains('.') && !is_uuid(host))
        });
    if let Some(name) = named {
        return name.trim().to_owned();
    }
    match url.scheme.to_ascii_lowercase().as_str() {
        "local" => "On My Mac",
        "imap" => "IMAP account",
        "pop" => "POP account",
        "ews" => "Exchange account",
        _ => "Mail account",
    }
    .to_owned()
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// A route from one Envelope Index row, relative to the selected V<n> root.
/// Only `mailbox_dir` needs enumeration: its UUID children are the store
/// directories. None of the derived paths may be opened outside that root.
pub struct EmlxLocation {
    pub mailbox_dir: PathBuf,
    rowid: i64,
}

impl EmlxLocation {
    /// An empty authority does not identify a disk account. Never guess one
    /// by scanning the root or matching a mailbox name in another account.
    pub fn from_row(url: &str, rowid: i64) -> Option<Self> {
        let url = mailboxes::parse(url)?;
        if rowid <= 0 || url.path.is_empty() {
            return None;
        }
        let mut mailbox_dir = PathBuf::from(path_component(url.authority)?);
        for part in url.path.split('/') {
            mailbox_dir.push(format!("{}.mbox", path_component(part)?));
        }
        Some(Self { mailbox_dir, rowid })
    }

    /// The full and partial paths for a UUID entry of the exact mailbox.
    pub fn files_in_store(&self, store: &str) -> Option<(PathBuf, PathBuf)> {
        if !is_uuid(store) {
            return None;
        }
        let mut dir = self.mailbox_dir.join(store).join("Data");
        let partition = self.rowid / 1_000;
        if partition > 0 {
            dir.extend(partition.to_string().chars().rev().map(|c| c.to_string()));
        }
        dir.push("Messages");
        Some((
            dir.join(format!("{}.emlx", self.rowid)),
            dir.join(format!("{}.partial.emlx", self.rowid)),
        ))
    }
}

fn path_component(value: &str) -> Option<String> {
    let decoded = mailboxes::percent_decode(value)?;
    (!matches!(decoded.as_str(), "" | "." | "..") && !decoded.contains(['/', '\0']))
        .then_some(decoded)
}
