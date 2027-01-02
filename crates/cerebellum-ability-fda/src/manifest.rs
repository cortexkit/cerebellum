//! The parts of the public, reverse-engineered chat.db and Envelope Index
//! schemas that the reader uses. Additional tables and columns are immaterial.
//! Sources: github.com/johnlarkin1/imessage-schema, the Envelope Index schema
//! at kb.macfor.io/docs/communication/mail/envelope-index, and the on-disk
//! layout in redpop/apple-mail-mcp's docs/architecture.md (Reading a body).

use std::path::PathBuf;

use cerebellum_ability::{ids::apple_nanoseconds_to_unix_ms, Token};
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
// the SQLite row ids, not the public ids. A store without one of these columns
// is not recognized, and nothing in it is read. That includes a macOS version
// without `item_type` or `other_handle`: there a removed group member could go
// unnoticed.
const MESSAGES: &[Table] = &[
    table!(chat: ROWID, guid, display_name, chat_identifier, service_name),
    table!(handle: ROWID, id),
    table!(chat_handle_join: chat_id, handle_id),
    table!(message: ROWID, guid, date, is_from_me, handle_id, text, attributedBody,
        associated_message_type, item_type, other_handle),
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

// Gmail files a message under its home mailbox and records other mailbox
// memberships separately. Older indexes need not have this table at all.
const LABELS: Table = table!(labels: message_id, mailbox_id);

pub(crate) fn has_mail_labels(reader: &SqliteReader) -> SqliteResult<bool> {
    has_table_columns(reader, &LABELS)
}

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
/// `Sources/<id>/` below it. Only a card's name parts, phone numbers and email
/// addresses are read. Phone and email rows point at
/// their card's `Z_PK` through `ZOWNER`. Source: the schema as read by
/// github.com/nbramia/LifeOS scripts/apple_data_export.py.
pub(crate) const CONTACTS: &[Table] = &[
    table!(ZABCDRECORD: Z_PK, ZFIRSTNAME, ZLASTNAME, ZORGANIZATION),
    table!(ZABCDPHONENUMBER: ZOWNER, ZFULLNUMBER),
    table!(ZABCDEMAILADDRESS: ZOWNER, ZADDRESS),
];

/// The Contacts store's file name, at the AddressBook root and in each source.
pub(crate) const CONTACTS_DATABASE: &str = "AddressBook-v22.abcddb";

/// Each phone number and email address with its card. Rows of a card that is
/// not a person (a group) never own an address, so the join leaves them out.
/// ?1 is one more than the most rows the reader accepts.
pub(crate) const CONTACT_ADDRESSES: &str =
    "SELECT r.ZFIRSTNAME, r.ZLASTNAME, r.ZORGANIZATION, v.address
    FROM (SELECT ZOWNER AS owner, ZFULLNUMBER AS address FROM main.ZABCDPHONENUMBER
        UNION ALL SELECT ZOWNER, ZADDRESS FROM main.ZABCDEMAILADDRESS) v
    JOIN main.ZABCDRECORD r ON r.Z_PK = v.owner
    WHERE v.address IS NOT NULL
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
        if !has_table_columns(reader, table)? {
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

fn has_table_columns(reader: &SqliteReader, table: &Table) -> SqliteResult<bool> {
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
    Ok(table.columns.iter().all(|required| {
        columns
            .iter()
            .any(|present| present.eq_ignore_ascii_case(required))
    }))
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

/// One row per chat and membership row: the chat's row id, guid, title,
/// the member's handle id, the last-message date, and whether a
/// membership row is present (a chat without members still has one row,
/// with no membership row).
macro_rules! chats {
    ($last_date:expr, $join:expr, $where:expr) => {
        concat!(
            "SELECT c.ROWID, c.guid, c.display_name, h.id, ",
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
/// Resolve a public guid (?1) and its members; a message page needs no last
/// date. Like the chat list, read one more row (?2) than the reader accepts.
pub(crate) const CHAT_BY_GUID: &str = concat!(
    chats!("NULL", "", "WHERE c.guid = ?1 COLLATE BINARY"),
    " LIMIT ?2"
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
pub(crate) const MAILBOX_CHOICES: &str = "SELECT url FROM main.mailboxes LIMIT ?1";
pub(crate) const MAILBOX_BY_URL_BATCH: &str =
    "SELECT url FROM main.mailboxes WHERE url COLLATE BINARY IN
     (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)";
pub(crate) const MAILBOX_OF_MESSAGE: &str =
    "SELECT b.url FROM main.messages m JOIN main.mailboxes b ON b.ROWID = m.mailbox
     WHERE m.ROWID = ?1 AND (m.deleted IS NULL OR m.deleted = 0)";

/// The largest `attributedBody` a Messages page reads. The reader's SQLite
/// length limit is 256 KiB per value and per sort record; this leaves room in
/// the record for the message's other columns.
pub(crate) const MAX_BODY_BYTES: i64 = 192 * 1024;

/// One page of a chat's messages, ordered and cut in SQL so a long chat is
/// never loaded whole. Every expression mirrors `build_page`, which still runs
/// on the rows returned:
/// - `sort_ms` is `chat_date_ms`: floor division of the nanoseconds, zero and
///   NULL absent. Rows order by it descending with absent last, then by guid
///   bytes, the order `sort_items` uses for messages.
/// - ?1 is the row id of the uniquely resolved chat.
/// - ?2 is `since_ms` (NULL when absent): only rows with a date at or after it.
/// - ?3 is 1 when a cursor resumes the list, with its last key in ?4 (time,
///   NULL when absent) and ?5 (id); only rows strictly after that key follow.
/// - ?6 is one more than the page limit, so the page knows a next one exists.
/// - ?7 is `MAX_BODY_BYTES`, the largest `attributedBody` the page reads.
///
/// The reader's SQLite refuses any value, and any sort record, longer than
/// its length limit, and that refusal fails the whole statement. So one large
/// message must not be read whole:
/// - `body` is NULL when the message has `text` (the reader then ignores the
///   body), when it is not a blob, or when it is longer than ?7. `typeof` and
///   `length` of a blob read only the record header, never the value.
/// - `body_unread` is 1 when the reader needs the body but `body` left it out
///   because it is not a blob or is too long; the message is undecodable.
/// - `text` itself is still selected whole: SQLite has no function the reader
///   allows that measures a text value without loading it, so a `text` value
///   longer than the limit still refuses the page.
///
/// `VISIBLE` is replaced by the condition, if any, that limits the chat's
/// messages to the ones the picks let the reader return (see
/// `messages_page_in_chat`). Rows it hides are never read or counted.
const MESSAGES_PAGE_IN_CHAT: &str =
    "SELECT guid, date, is_from_me, handle, text, body, chat, body_unread FROM (
    SELECT m.guid AS guid, m.date AS date, m.is_from_me AS is_from_me, h.id AS handle,
        m.text AS text, c.guid AS chat,
        CASE WHEN typeof(m.text) <> 'null' THEN NULL
            WHEN typeof(m.attributedBody) <> 'blob' THEN NULL
            WHEN length(m.attributedBody) > ?7 THEN NULL
            ELSE m.attributedBody END AS body,
        CASE WHEN typeof(m.text) <> 'null' THEN 0
            WHEN typeof(m.attributedBody) = 'null' THEN 0
            WHEN typeof(m.attributedBody) <> 'blob' THEN 1
            WHEN length(m.attributedBody) > ?7 THEN 1
            ELSE 0 END AS body_unread,
        CASE WHEN m.date IS NULL OR m.date = 0 THEN NULL
            ELSE m.date / 1000000 - (m.date % 1000000 < 0) + 978307200000 END AS sort_ms
    FROM main.chat c
    JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
    JOIN main.message m ON m.ROWID = cm.message_id
    LEFT JOIN main.handle h ON h.ROWID = m.handle_id
    WHERE c.ROWID = ?1 VISIBLE)
  WHERE (?2 IS NULL OR (sort_ms IS NOT NULL AND sort_ms >= ?2))
    AND (?3 = 0
      OR (?4 IS NOT NULL AND (sort_ms < ?4 OR sort_ms IS NULL
        OR (sort_ms = ?4 AND guid > ?5 COLLATE BINARY)))
      OR (?4 IS NULL AND sort_ms IS NULL AND guid > ?5 COLLATE BINARY))
  ORDER BY sort_ms IS NULL, sort_ms DESC, guid COLLATE BINARY
  LIMIT ?6";

/// The placeholder in a chat query for the visible-messages condition.
const VISIBLE: &str = "VISIBLE";

/// The `associated_message_type` values of ordinary messages: 0 for most, and
/// 2 and 3 for iMessage app messages. Every other value ties the row to another
/// message: 2000 to 2007 add a reaction, 3000 to 3007 remove one, and 1000
/// places a sticker. A reaction's own text repeats the text of the message it
/// is about, as in `Loved "..."`. Apple doesn't document these numbers; they
/// are the ones github.com/ReagentX/imessage-exporter reads
/// (imessage-database/src/tables/messages/message.rs).
const ORDINARY_MESSAGE_TYPES: &str = "0, 2, 3";

/// The visible-messages condition for message rows `m` when a chat's readers
/// may see only some senders: the person's own messages and messages whose
/// sender handle row is one of `senders`. A message with no sender row is
/// hidden. So is every reaction, the person's own included, because it can
/// repeat a hidden message, and every row of a type not known to be an ordinary
/// message.
pub(crate) fn visible_condition(senders: &[i64]) -> String {
    let list: Vec<_> = senders.iter().map(i64::to_string).collect();
    format!(
        "AND (m.is_from_me = 1 OR m.handle_id IN ({}))
        AND (m.associated_message_type IS NULL
            OR m.associated_message_type IN ({ORDINARY_MESSAGE_TYPES}))",
        list.join(", ")
    )
}

/// `MESSAGES_PAGE_IN_CHAT` with a condition from `visible_condition`.
pub(crate) fn messages_page_in_chat(visible: &str) -> String {
    MESSAGES_PAGE_IN_CHAT.replace(VISIBLE, visible)
}

/// The latest dated message of one chat (?1, its row id) among those a
/// condition from `visible_condition` shows.
pub(crate) fn chat_last_visible_date(visible: &str) -> String {
    "SELECT max(m.date) FROM main.chat c
    JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
    JOIN main.message m ON m.ROWID = cm.message_id
    WHERE c.ROWID = ?1 AND m.date <> 0 VISIBLE"
        .replace(VISIBLE, visible)
}

/// The `item_type` of a message row that records a membership change of a
/// group. Its `other_handle` is the handle row of the person it is about, and
/// `handle_id` that of the person who made the change. `group_action_type` says
/// which change (0 added, 1 removed); an unknown one still names someone the
/// group once held. Someone who leaves by themselves is recorded with another
/// `item_type` and is that row's sender. Apple doesn't document these columns;
/// this is how github.com/ReagentX/imessage-exporter reads them
/// (imessage-database/src/tables/messages/message.rs and
/// models/group_action.rs beside it).
const MEMBERSHIP_CHANGE: &str = "1";

/// Each handle row a chat's (?1, its row id) messages name, with the handle's
/// id: the senders of messages other than the person's own, and the people
/// membership changes are about, whoever made the change. This includes people
/// who have since left the chat, and each handle row is returned once even if
/// it is named both ways. ?2 is one more than the most rows the reader accepts.
pub(crate) fn chat_people() -> String {
    format!(
        "SELECT p.handle_id, h.id FROM (
            SELECT m.handle_id AS handle_id FROM main.chat c
                JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
                JOIN main.message m ON m.ROWID = cm.message_id
                WHERE c.ROWID = ?1 AND m.is_from_me IS NOT 1
            UNION SELECT m.other_handle FROM main.chat c
                JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
                JOIN main.message m ON m.ROWID = cm.message_id
                WHERE c.ROWID = ?1 AND m.item_type = {MEMBERSHIP_CHANGE}) p
        LEFT JOIN main.handle h ON h.ROWID = p.handle_id
        LIMIT ?2"
    )
}

// Rows the index flags as deleted are awaiting expunge, not mail the person
// keeps. The column comes from the reverse-engineered schema; a NULL is read as
// not deleted.
macro_rules! mail_summaries {
    ($where:literal) => {
        concat!(
            "SELECT m.ROWID, b.url, m.date_received,
        a.address, a.comment, s.subject, m.read, m.flagged
    FROM main.messages m
    JOIN main.mailboxes b ON b.ROWID = m.mailbox
    LEFT JOIN main.addresses a ON a.ROWID = m.sender
    LEFT JOIN main.subjects s ON s.ROWID = m.subject
    WHERE b.url = ?1 COLLATE BINARY AND (m.deleted IS NULL OR m.deleted = 0)",
            $where
        )
    };
}

pub(crate) const MAIL_BY_ID_IN_MAILBOX: &str = mail_summaries!(" AND m.ROWID = ?2");

// The first eight columns match MAIL_BY_ID_IN_MAILBOX. Each message repeats
// once per retained recipient, in recipient order. Limit To and Cc separately,
// with one extra row to mark truncation.
macro_rules! mail_page {
    ($page:literal, $recipient_limit:literal) => {
        concat!(
            "SELECT p.message_rowid, p.url, p.date_received, p.address, p.comment, p.subject, p.read,
        p.flagged, r.type, ra.address, ra.comment FROM (", $page, ") p
     CROSS JOIN (SELECT 0 AS kind UNION ALL SELECT 1) k
     LEFT JOIN main.recipients r ON r.ROWID IN (
         SELECT candidate.ROWID FROM main.recipients candidate
         JOIN main.addresses a ON a.ROWID = candidate.address AND a.address IS NOT NULL
         WHERE candidate.message = p.message_rowid AND candidate.type = k.kind
         ORDER BY candidate.position, candidate.ROWID LIMIT ", $recipient_limit, ")
     LEFT JOIN main.addresses ra ON ra.ROWID = r.address
     ORDER BY p.sort_ms IS NULL, p.sort_ms DESC, p.sort_id COLLATE BINARY,
         k.kind, r.position, r.ROWID"
        )
    };
}

/// A page of directly filed messages. The parameters and order follow
/// `MESSAGES_PAGE_IN_CHAT`; `sort_ms` is `mail_date_ms` and ties order by the
/// decimal ID's bytes. ?7 is the recipient limit per type.
pub(crate) const MAIL_PAGE_IN_MAILBOX: &str = mail_page!(
    "SELECT * FROM (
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
       LIMIT ?6",
    "?7"
);

/// Project the already selected page, using its requested mailbox URL and the
/// same recipient limits and order as a page of directly filed messages.
pub(crate) fn mail_page_by_ids(ids: &[i64]) -> String {
    mail_page!(
        "SELECT m.ROWID AS message_rowid, ?1 AS url, m.date_received AS date_received,
            a.address AS address, a.comment AS comment, s.subject AS subject,
            m.read AS read, m.flagged AS flagged,
            CASE WHEN m.date_received BETWEEN -9223372036854775 AND 9223372036854775
                AND m.date_received <> 0 THEN m.date_received * 1000 END AS sort_ms,
            CAST(m.ROWID AS TEXT) AS sort_id
         FROM main.messages m
         LEFT JOIN main.addresses a ON a.ROWID = m.sender
         LEFT JOIN main.subjects s ON s.ROWID = m.subject
         WHERE m.ROWID IN (PAGE_IDS) AND (m.deleted IS NULL OR m.deleted = 0)",
        "?2"
    )
    .replace("PAGE_IDS", &integer_list(ids))
}

pub(crate) fn integer_list(values: &[i64]) -> String {
    values
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

// Recipient type 0 is To, 1 is Cc. No Bcc data is returned by the reader.
pub const MAIL_RECIPIENTS: &str = "SELECT r.type, a.address, a.comment FROM main.recipients r
    JOIN main.addresses a ON a.ROWID = r.address
    WHERE r.message = ?1 AND r.type IN (0, 1) ORDER BY r.type, r.position";

pub(crate) const MAIL_ACCOUNT_MAILBOXES: &str = "SELECT ROWID, url FROM main.mailboxes LIMIT ?1";

pub(crate) const MAIL_LABEL_PAGE: &str = "SELECT m.ROWID, m.date_received, m.mailbox
    FROM main.labels l CROSS JOIN main.messages m ON m.ROWID = l.message_id
    WHERE l.mailbox_id = ?1 AND (m.deleted IS NULL OR m.deleted = 0)";

// For display-name inference only. Mail's index has no index on the mailbox
// alone: (mailbox, date_received) is the one that hands out a mailbox's newest
// messages without sorting all of them (seen on macOS 27).
macro_rules! mail_label_match {
    ($target:literal) => {
        concat!(
            "AND EXISTS (SELECT 1 FROM main.labels l
            WHERE l.message_id = m.ROWID AND l.mailbox_id = ",
            $target,
            ")"
        )
    };
}

pub(crate) const MAIL_LABEL_MATCH: &str = mail_label_match!("?2");

macro_rules! mail_account_sample {
    ($membership:expr) => {
        concat!(
            "SELECT m.date_received, m.ROWID, a.address
    FROM main.messages m LEFT JOIN main.addresses a ON a.ROWID = m.sender
    WHERE m.mailbox = ?1 AND (m.deleted IS NULL OR m.deleted = 0) ",
            $membership,
            " ORDER BY m.date_received DESC, m.ROWID DESC LIMIT ?2"
        )
    };
}

pub(crate) const MAIL_ACCOUNT_INBOX: &str = mail_account_sample!("");
pub(crate) const MAIL_ACCOUNT_LABEL: &str = mail_account_sample!(mail_label_match!("?3"));

pub(crate) fn mail_account_by_ids(ids: &[i64]) -> String {
    format!(
        "SELECT m.date_received, m.ROWID, a.address FROM main.messages m
         LEFT JOIN main.addresses a ON a.ROWID = m.sender
         WHERE m.ROWID IN ({})",
        integer_list(ids)
    )
}

pub(crate) const MAIL_ACCOUNT_RECIPIENTS: &str = "SELECT a.address FROM main.recipients r
    CROSS JOIN main.addresses a ON a.ROWID = r.address
    WHERE r.message = ?1 AND r.type IN (0, 1) LIMIT ?2";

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

struct MailboxUrl<'a> {
    scheme: &'a str,
    authority: &'a str,
    path: &'a str,
}

fn mailbox_url(url: &str) -> Option<MailboxUrl<'_>> {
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

/// The mailbox path and the lookup key for its account. Local mailboxes have
/// no account in macOS's accounts database. The key is not a display label.
pub(crate) fn mailbox_label_parts(url: &str) -> Option<(String, Option<String>)> {
    let url = mailbox_url(url)?;
    let account =
        (!url.scheme.eq_ignore_ascii_case("local")).then(|| url.authority.to_ascii_lowercase());
    Some((percent_decode(url.path)?, account))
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
        let url = mailbox_url(url)?;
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
        if store.len() != 36
            || !store.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
        {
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
    let decoded = percent_decode(value)?;
    (!matches!(decoded.as_str(), "" | "." | "..") && !decoded.contains(['/', '\0']))
        .then_some(decoded)
}

fn percent_decode(text: &str) -> Option<String> {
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
