//! Operations for the owner-run abilities desk check only. The crate compiles
//! this module only with the `desk-probe` feature, so an installed helper never
//! answers them. Every reply holds fixed enum names and integers only: never a
//! name, address, subject, path, mailbox, id or message text, so the desk
//! output stays safe to paste.

use std::{
    cell::Cell,
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};

use cerebellum_ability::{
    items::{BodyState, TextState},
    mime::TextPart,
    typedstream::{attributed_body_failure, decode_attributed_body, Undecodable},
    validate_scope, BoundScope, Token,
};
use cerebellum_macos::ability_store::{
    SqliteError, SqliteErrorCode, SqliteReader, SqliteResult, SqliteRow, SqliteValue,
    StoreDirectory,
};
use serde_json::{json, Map, Value};

use super::{
    bounded_id, highest_version, load_mail_body, mail_scope, manifest, messages_rule,
    readable_chat, sql_error, BodyMiss, FdaStore, ReadableChat, Result, FAILED, NOT_FOUND,
};

/// Counts a mailbox's message rows in the Envelope Index, deleted rows included.
pub(crate) const MAILBOX_COUNTS: &str = "desk.mailbox_counts";
/// Names the step at which reading one message's body stopped.
pub(crate) const MAIL_BODY_STEPS: &str = "desk.mail_body_steps";
/// Tallies why a conversation's newest messages carry no text.
pub(crate) const CONVERSATION_TEXT: &str = "desk.conversation_text_counts";

/// How many of a conversation's newest messages are classified: the desk
/// check reads one `messages.list` page, whose default limit is 100.
const EXAMINED_MESSAGES: i64 = 100;
/// Other `V<n>` folders probed for the same mailbox directory, at most.
const MAX_OTHER_VERSIONS: usize = 32;
/// The reader looks for the emlx length line's end within this many bytes.
const FRAME_HEAD_BYTES: u64 = 32;

#[derive(Clone, Copy)]
enum Op {
    MailboxCounts,
    MailBody,
    ConversationText,
}

/// The reply for a desk operation, or `None` when `op` is not one of them.
pub(super) fn call(
    store: &mut FdaStore,
    token: Token,
    op: &str,
    args: &Value,
    scope: &Value,
    deadline: Instant,
) -> Option<Result<Value>> {
    let op = match (token, op) {
        (Token::Mail, MAILBOX_COUNTS) => Op::MailboxCounts,
        (Token::Mail, MAIL_BODY_STEPS) => Op::MailBody,
        (Token::Messages, CONVERSATION_TEXT) => Op::ConversationText,
        _ => return None,
    };
    Some(run(store, token, op, args, scope, deadline))
}

fn run(
    store: &mut FdaStore,
    token: Token,
    op: Op,
    args: &Value,
    scope: &Value,
    deadline: Instant,
) -> Result<Value> {
    let args = args.as_object().ok_or(FAILED)?;
    let mut chat = "";
    let rowid = match op {
        Op::MailBody => {
            let id = args.get("id").and_then(Value::as_str).ok_or(FAILED)?;
            if args.len() != 1 {
                return Err(FAILED);
            }
            // The same decimal id rule as messages.get.
            let rowid: i64 = id.parse().map_err(|_| NOT_FOUND)?;
            if rowid.to_string() != id {
                return Err(NOT_FOUND);
            }
            rowid
        }
        // A Messages pick is an address or "All chats", so the call names the
        // chat, as messages.list does.
        Op::ConversationText => {
            chat = args
                .get("conversation")
                .and_then(Value::as_str)
                .filter(|_| args.len() == 1)
                .ok_or(FAILED)?;
            0
        }
        Op::MailboxCounts if args.is_empty() => 0,
        Op::MailboxCounts => return Err(FAILED),
    };
    let scope = validate_scope(token, scope).map_err(|_| FAILED)?;
    if scope.ids().len() != 1 {
        return Err(FAILED);
    }
    match op {
        Op::MailboxCounts => store.read(token, deadline, |_, reader| mailbox_count(reader, &scope)),
        Op::ConversationText => {
            LAST_SQL_FAILURE.with(|last| last.set(None));
            let read = store.read(token, deadline, |_, reader| {
                conversation_text(reader, &scope, chat)
            });
            // A read that SQLite refused answers with the fixed name of the
            // refusal, so the desk check can say why the conversation was
            // not diagnosed. Other failures keep their error code.
            match (read, LAST_SQL_FAILURE.with(Cell::take)) {
                (Err(_), Some(name)) => Ok(json!({ "unavailable": name })),
                (read, _) => read,
            }
        }
        Op::MailBody => {
            let (mut reply, location) = store.read(token, deadline, |root, reader| {
                mail_body_steps(root, reader, &scope, rowid)
            })?;
            let home = store.home.as_ref().ok_or(FAILED)?;
            versions(home, location.as_ref(), &mut reply);
            Ok(Value::Object(reply))
        }
    }
}

fn mailbox_count(reader: &SqliteReader, scope: &BoundScope) -> Result<Value> {
    let mut count = 0;
    for mailbox in mail_scope::readable_mailboxes(reader, scope)? {
        reader
            .query(
                "SELECT count(*) FROM main.messages m JOIN main.mailboxes b ON b.ROWID = m.mailbox
             WHERE b.url = ?1 COLLATE BINARY",
                [mailbox],
                |row| {
                    count += row.get::<_, u64>(0)?;
                    Ok(())
                },
            )
            .map_err(sql_error)?;
    }
    Ok(json!({"count": count}))
}

/// The reader's own body read, followed by probes that only report whether
/// a directory or file exists. The mailbox route is returned for the
/// data-version probes, never put in the reply.
fn mail_body_steps(
    root: &StoreDirectory,
    reader: &SqliteReader,
    scope: &BoundScope,
    rowid: i64,
) -> Result<(Map<String, Value>, Option<manifest::EmlxLocation>)> {
    let readable = mail_scope::readable_mailboxes(reader, scope)?;
    let mut mailbox = None;
    reader
        .query(manifest::MAILBOX_OF_MESSAGE, [rowid], |row| {
            mailbox = Some(bounded_id(row, 0)?);
            Ok(())
        })
        .map_err(sql_error)?;
    let mailbox = &mailbox
        .filter(|id| readable.contains(id))
        .ok_or(NOT_FOUND)?;
    let mut rows = 0;
    reader
        .query(manifest::MAIL_BY_ID_IN_MAILBOX, (mailbox, rowid), |_| {
            rows += 1;
            Ok(())
        })
        .map_err(sql_error)?;
    if rows != 1 {
        return Err(NOT_FOUND);
    }
    let read = load_mail_body(root, mailbox, rowid);
    let state = match &read {
        Ok(message) => message.body_state,
        Err(miss) => miss.state(),
    };
    let failure = read.as_ref().ok().and_then(|message| message.body_failure);
    let location = manifest::EmlxLocation::from_row(mailbox, rowid);
    let layout = location
        .as_ref()
        .map(|location| Layout::probe(root, location, rowid))
        .unwrap_or_default();
    let step = match read {
        Ok(message) => match message.body_state {
            BodyState::Ok => "ok",
            BodyState::Html => "html",
            BodyState::NoText => "no_text",
            BodyState::Undecodable => match failure.map(|failure| failure.part) {
                Some(TextPart::Html) => "html_undecodable",
                _ => "plain_undecodable",
            },
            BodyState::NotDownloaded => "not_downloaded",
        },
        Err(miss) => miss_name(miss),
    };
    let frame = if step == "frame_failed" {
        layout.frame
    } else {
        "not_checked"
    };
    let alternate = if state == BodyState::NotDownloaded {
        layout.alternate
    } else {
        "not_checked"
    };
    let mut reply = Map::new();
    reply.insert("state".into(), json!(state));
    reply.insert("step".into(), json!(step));
    reply.insert("account_dir".into(), json!(u8::from(layout.account_dir)));
    reply.insert("stores".into(), json!(layout.stores));
    reply.insert("other_entries".into(), json!(layout.other_entries));
    reply.insert("alternate".into(), json!(alternate));
    reply.insert("frame".into(), json!(frame));
    // Why a body part could not be decoded, as the decoder's fixed names:
    // the step, the declared charset and the transfer encoding.
    let not_checked = "not_checked";
    reply.insert(
        "decode_step".into(),
        json!(failure.map_or(not_checked, |failure| failure.step.name())),
    );
    reply.insert(
        "charset".into(),
        json!(failure.map_or(not_checked, |failure| failure.charset)),
    );
    reply.insert(
        "transfer".into(),
        json!(failure.map_or(not_checked, |failure| failure.transfer)),
    );
    Ok((reply, location))
}

fn miss_name(miss: BodyMiss) -> &'static str {
    match miss {
        BodyMiss::BadLocation => "bad_location",
        BodyMiss::MailboxDirMissing => "mailbox_dir_missing",
        BodyMiss::MailboxDirFailed => "mailbox_dir_failed",
        BodyMiss::EntriesFailed => "entries_failed",
        BodyMiss::NoStoreDir => "no_store_dir",
        BodyMiss::TooManyStores => "too_many_stores",
        BodyMiss::FileAbsent => "file_absent",
        BodyMiss::OpenFailed => "open_failed",
        BodyMiss::MultipleFull => "multiple_full",
        BodyMiss::MultiplePartial => "multiple_partial",
        BodyMiss::ReadFailed => "read_failed",
        BodyMiss::TooLarge => "too_large",
        BodyMiss::FrameFailed => "frame_failed",
        BodyMiss::MimeMalformed => "mime_malformed",
        BodyMiss::MimeTooDeep => "mime_too_deep",
        BodyMiss::MimeTooManyParts => "mime_too_many_parts",
    }
}

thread_local! {
    /// The fixed name of the last SQLite failure the reader turned into an
    /// error code on this thread, kept so the desk reply can say why a read
    /// failed. The helper serves each request on one thread.
    static LAST_SQL_FAILURE: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Every name a `desk.conversation_text_counts` reply gives in its
/// `unavailable` member. The desk check keeps the same list.
#[cfg(test)]
pub(crate) const UNAVAILABLE_NAMES: [&str; 14] = [
    "busy",
    "busy_recovery",
    "locked",
    "deadline",
    "wal_size",
    "wal_index",
    "io_read",
    "io_other",
    "cantopen",
    "protocol",
    "too_big",
    "read_only",
    "sqlite_other",
    "not_sqlite",
];

/// Records why SQLite refused a read; `sql_error` calls this.
pub(super) fn note_sql_failure(error: &SqliteError) {
    LAST_SQL_FAILURE.with(|last| last.set(Some(sql_failure_name(error))));
}

/// The fixed name for an SQLite failure, from its result code. The reader's
/// own file layer reports a WAL that grew past the read limit as an fstat
/// error, a refused wal-index (`-shm`) access as an SHM error, and the end of
/// the request's deadline as an interrupt.
pub(super) fn sql_failure_name(error: &SqliteError) -> &'static str {
    // Extended result codes from sqlite3.h.
    const BUSY_RECOVERY: i32 = 5 | (1 << 8);
    const IOERR_READ: i32 = 10 | (1 << 8);
    const IOERR_FSTAT: i32 = 10 | (7 << 8);
    const IOERR_SHMOPEN: i32 = 10 | (18 << 8);
    const IOERR_SHMSIZE: i32 = 10 | (19 << 8);
    const IOERR_SHMLOCK: i32 = 10 | (20 << 8);
    const IOERR_SHMMAP: i32 = 10 | (21 << 8);
    let Some(failure) = error.sqlite_error() else {
        return "not_sqlite";
    };
    match failure.code {
        SqliteErrorCode::DatabaseBusy if failure.extended_code == BUSY_RECOVERY => "busy_recovery",
        SqliteErrorCode::DatabaseBusy => "busy",
        SqliteErrorCode::DatabaseLocked => "locked",
        SqliteErrorCode::OperationInterrupted => "deadline",
        SqliteErrorCode::SystemIoFailure => match failure.extended_code {
            IOERR_FSTAT => "wal_size",
            IOERR_SHMOPEN | IOERR_SHMSIZE | IOERR_SHMLOCK | IOERR_SHMMAP => "wal_index",
            IOERR_READ => "io_read",
            _ => "io_other",
        },
        SqliteErrorCode::CannotOpen => "cantopen",
        SqliteErrorCode::FileLockingProtocolFailed => "protocol",
        SqliteErrorCode::TooBig => "too_big",
        SqliteErrorCode::ReadOnly => "read_only",
        _ => "sqlite_other",
    }
}

/// What the mailbox directory holds for one row, as counts and fixed names.
struct Layout {
    account_dir: bool,
    stores: usize,
    other_entries: usize,
    /// Where else the row's file exists when the reader's route has none.
    alternate: &'static str,
    /// The shape of the length line of the file the reader reads: the first
    /// full file, or the first partial file when no store has a full one.
    frame: &'static str,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            account_dir: false,
            stores: 0,
            other_entries: 0,
            alternate: "none",
            frame: "not_checked",
        }
    }
}

impl Layout {
    fn probe(root: &StoreDirectory, location: &manifest::EmlxLocation, rowid: i64) -> Self {
        let mut layout = Self {
            account_dir: location
                .mailbox_dir
                .components()
                .next()
                .is_some_and(|account| root.open_directory(Path::new(&account)).is_ok()),
            ..Self::default()
        };
        let Ok(mailbox) = root.open_directory(&location.mailbox_dir) else {
            return layout;
        };
        let entries = mailbox.entries().unwrap_or_default();
        let mut stores = Vec::new();
        for name in &entries {
            match name.to_str().and_then(|name| location.files_in_store(name)) {
                Some(files) => stores.push(files),
                None => layout.other_entries += 1,
            }
        }
        layout.stores = stores.len();
        let exists = |path: &Path| {
            path.strip_prefix(&location.mailbox_dir)
                .is_ok_and(|relative| mailbox.open_file(relative).is_ok())
        };
        let read = stores
            .iter()
            .map(|(full, _)| full)
            .find(|full| exists(full))
            .or_else(|| {
                stores
                    .iter()
                    .map(|(_, partial)| partial)
                    .find(|partial| exists(partial))
            });
        if let Some(file) = read {
            layout.frame = file
                .strip_prefix(&location.mailbox_dir)
                .ok()
                .and_then(|relative| mailbox.open_file(relative).ok())
                .map_or("unreadable", |file| {
                    let size = file.metadata().map_or(0, |meta| meta.len());
                    let mut head = Vec::new();
                    match file.take(FRAME_HEAD_BYTES).read_to_end(&mut head) {
                        Ok(_) => frame_shape(&head, size),
                        Err(_) => "unreadable",
                    }
                });
        }
        layout.alternate = alternate_route(&mailbox, &entries, location, rowid);
        layout
    }
}

/// Where the row's file sits when it is not at the reader's route: with the
/// partition digits in their natural order, directly under `Data/Messages`,
/// or in a `Messages` directory of the mailbox itself (no store directory).
fn alternate_route(
    mailbox: &StoreDirectory,
    entries: &[OsString],
    location: &manifest::EmlxLocation,
    rowid: i64,
) -> &'static str {
    let names = [format!("{rowid}.emlx"), format!("{rowid}.partial.emlx")];
    let found = |dir: PathBuf| {
        names
            .iter()
            .any(|name| mailbox.open_file(&dir.join(name)).is_ok())
    };
    let partition = rowid / 1_000;
    let digits = partition.to_string();
    let reversed: String = digits.chars().rev().collect();
    for name in entries {
        let Some(store) = name.to_str() else { continue };
        if location.files_in_store(store).is_none() {
            continue;
        }
        let data = PathBuf::from(store).join("Data");
        if partition > 0 && digits != reversed {
            let mut natural = data.clone();
            natural.extend(digits.chars().map(String::from));
            if found(natural.join("Messages")) {
                return "unreversed";
            }
        }
        if partition > 0 && found(data.join("Messages")) {
            return "flat";
        }
    }
    if found(PathBuf::from("Messages")) {
        return "no_store";
    }
    "none"
}

/// The emlx length line's shape, from the file's first bytes and its size.
pub(super) fn frame_shape(head: &[u8], size: u64) -> &'static str {
    let Some(end) = head.iter().position(|&b| b == b'\n') else {
        return "no_line_end";
    };
    let line = &head[..end];
    let digits = line.iter().take_while(|b| b.is_ascii_digit()).count();
    let rest = &line[digits..];
    if digits == 0 {
        return if line.first().is_some_and(|b| matches!(b, b' ' | b'\t')) {
            "leading_space"
        } else {
            "no_digits"
        };
    }
    if !rest.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r')) {
        return "other";
    }
    let declared = line[..digits].iter().try_fold(0u64, |n, d| {
        n.checked_mul(10)?.checked_add(u64::from(d - b'0'))
    });
    let available = size.saturating_sub(end as u64 + 1);
    // The reader accepts trailing spaces before an optional CR; a tab or a
    // CR before the padding is still refused.
    let padding = rest.strip_suffix(b"\r").unwrap_or(rest);
    match declared {
        None => "length_overflow",
        Some(0) => "zero_length",
        Some(declared) if declared > available => "length_exceeds_file",
        Some(_) if rest.is_empty() => "digits_lf",
        Some(_) if rest == b"\r" => "digits_crlf",
        Some(_) if padding.iter().all(|b| *b == b' ') => "digits_padded",
        Some(_) => "other",
    }
}

/// Adds the data-version folder counts. `versions` counts `V<digits>`
/// folders, `highest_version` is the number of the one the reader uses, and
/// `mailbox_dir_elsewhere` counts other version folders that hold the row's
/// mailbox directory.
fn versions(
    home: &StoreDirectory,
    location: Option<&manifest::EmlxLocation>,
    reply: &mut Map<String, Value>,
) {
    let mut folders = 0;
    let mut highest = 0u64;
    let mut elsewhere = 0;
    if let Ok(mail) = home.open_directory(Path::new("Library/Mail")) {
        let names = mail.entries().unwrap_or_default();
        let chosen = highest_version(&names);
        folders = names.iter().filter(|name| is_version(name)).count();
        highest = chosen
            .and_then(|name| name.to_str()?.strip_prefix('V')?.parse().ok())
            .unwrap_or(0);
        if let Some(location) = location {
            elsewhere = names
                .iter()
                .filter(|name| is_version(name) && Some(name.as_os_str()) != chosen)
                .take(MAX_OTHER_VERSIONS)
                .filter(|name| {
                    mail.open_directory(&Path::new(name).join(&location.mailbox_dir))
                        .is_ok()
                })
                .count();
        }
    }
    reply.insert("versions".into(), json!(folders));
    reply.insert("highest_version".into(), json!(highest));
    reply.insert("mailbox_dir_elsewhere".into(), json!(elsewhere));
}

fn is_version(name: &OsString) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix('V'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// One reason per examined message, in the order a reason is chosen: the
/// text the reader returns first, then why the reader returned none.
#[derive(Clone, Copy)]
enum Why {
    /// The `text` column has non-blank text.
    Text,
    /// `text` is NULL and `attributedBody` decodes to non-blank text.
    BodyText,
    /// `text` is blank but not NULL, so the reader returns it and never
    /// decodes the `attributedBody`, which holds non-blank text.
    BlankShadowsBody,
    /// `text` is NULL and the `attributedBody` cannot be decoded.
    BodyUndecodable,
    /// The `text` column is not readable as text.
    TextUnreadable,
    /// A reaction, edit or other message tied to another message
    /// (`associated_message_type` is not 0).
    Associated,
    /// Unsent by its sender (`date_retracted` is set).
    Retracted,
    /// A conversation event such as a rename (`item_type` is not 0).
    Event,
    /// Carries attachments and no text.
    AttachmentOnly,
    /// `text` is NULL and the `attributedBody` decodes to blank text.
    BodyEmpty,
    /// `text` is blank, with no `attributedBody` text behind it.
    TextBlank,
    /// Both columns are NULL.
    BothEmpty,
}

const WHY_NAMES: [&str; 12] = [
    "text",
    "body_text",
    "blank_shadows_body",
    "body_undecodable",
    "text_unreadable",
    "associated",
    "retracted",
    "event",
    "attachment_only",
    "body_empty",
    "text_blank",
    "both_empty",
];

/// Columns of a newer chat.db that explain a message without text. Each
/// is optional: when one is missing, its reason is never chosen.
const EXPLAINING_COLUMNS: [&str; 4] = [
    "associated_message_type",
    "date_retracted",
    "item_type",
    "cache_has_attachments",
];

/// Columns of a newer chat.db that may say what a message whose
/// `attributedBody` decodes to blank text is, when no reason above
/// explains it. Each is optional, like `EXPLAINING_COLUMNS`.
const EMPTY_BODY_COLUMNS: [&str; 9] = [
    "subject",
    "balloon_bundle_id",
    "payload_data",
    "message_summary_info",
    "date_edited",
    "expressive_send_style_id",
    "is_audio_message",
    "associated_message_guid",
    "is_empty",
];

/// The `EMPTY_BODY_COLUMNS` that hold blobs which can be large, such as a
/// link preview's payload with its image.
const LARGE_BLOB_COLUMNS: [&str; 2] = ["payload_data", "message_summary_info"];

/// For the messages counted as `body_empty`, how many have each of
/// `EMPTY_BODY_COLUMNS` set (non-NULL, non-zero, non-blank), how many have
/// rows in `message_attachment_join` though `cache_has_attachments` is not
/// set, and how many have none of these.
struct EmptyBodies {
    columns: [u64; EMPTY_BODY_COLUMNS.len()],
    attachment_rows: u64,
    none: u64,
    /// How many of the columns, and the attachment table, are missing.
    absent: u64,
}

impl EmptyBodies {
    /// Reads the columns from `first` on, then the attachment-row flag.
    fn add(&mut self, row: &SqliteRow<'_>, first: usize) -> SqliteResult<()> {
        let set = |index: usize| {
            row.get::<_, SqliteValue>(index).map(|value| match value {
                SqliteValue::Null => false,
                SqliteValue::Integer(number) => number != 0,
                SqliteValue::Real(number) => number != 0.0,
                SqliteValue::Text(text) => !text.trim().is_empty(),
                SqliteValue::Blob(bytes) => !bytes.is_empty(),
            })
        };
        let mut any = false;
        for (offset, count) in self.columns.iter_mut().enumerate() {
            if set(first + offset)? {
                *count += 1;
                any = true;
            }
        }
        if set(first + EMPTY_BODY_COLUMNS.len())? {
            self.attachment_rows += 1;
            any = true;
        }
        self.none += u64::from(!any);
        Ok(())
    }

    fn write(&self, reply: &mut Map<String, Value>) {
        for (name, count) in EMPTY_BODY_COLUMNS.iter().zip(self.columns) {
            reply.insert(format!("empty_{name}"), json!(count));
        }
        reply.insert("empty_attachment_rows".into(), json!(self.attachment_rows));
        reply.insert("empty_none".into(), json!(self.none));
        reply.insert("empty_absent_columns".into(), json!(self.absent));
    }
}

/// What the decoder made of each examined `attributedBody` the reader
/// decodes (those whose `text` is NULL), as counts only.
struct Decoding {
    /// Per refusal step, in `Undecodable::ALL` order, then one count for
    /// an `attributedBody` that is not a blob, which the reader also
    /// reports as undecodable.
    undecodable: [u64; Undecodable::ALL.len() + 1],
    /// Decoded to an empty string.
    zero_length: u64,
    /// Decoded to whitespace only.
    whitespace_only: u64,
    /// Decoded to U+FFFC object-replacement characters (the placeholder for
    /// an attachment), with or without whitespace. The reader returns such
    /// text, and the reasons above count it as `body_text`.
    replacement_only: u64,
}

impl Decoding {
    fn new() -> Self {
        Self {
            undecodable: [0; Undecodable::ALL.len() + 1],
            zero_length: 0,
            whitespace_only: 0,
            replacement_only: 0,
        }
    }

    fn body(&mut self, body: &[u8]) {
        if let Some(exit) = attributed_body_failure(body) {
            let index = Undecodable::ALL.iter().position(|step| *step == exit);
            self.undecodable[index.unwrap_or(Undecodable::ALL.len())] += 1;
            return;
        }
        let text = decode_attributed_body(body).text.unwrap_or_default();
        if text.is_empty() {
            self.zero_length += 1;
        } else if text.trim().is_empty() {
            self.whitespace_only += 1;
        } else if text.chars().all(|c| c == '\u{FFFC}' || c.is_whitespace()) {
            self.replacement_only += 1;
        }
    }

    fn not_blob(&mut self) {
        self.undecodable[Undecodable::ALL.len()] += 1;
    }

    fn write(&self, reply: &mut Map<String, Value>) {
        let names = Undecodable::ALL
            .iter()
            .map(|step| step.name())
            .chain(["not_blob"]);
        for (name, count) in names.zip(self.undecodable) {
            reply.insert(format!("undecodable_{name}"), json!(count));
        }
        reply.insert("decoded_zero_length".into(), json!(self.zero_length));
        reply.insert(
            "decoded_whitespace_only".into(),
            json!(self.whitespace_only),
        );
        reply.insert(
            "decoded_replacement_only".into(),
            json!(self.replacement_only),
        );
    }
}

/// Counts for the chat `id` names. The reasons cover the messages
/// `messages.list` returns under the call's pick; `joined`, `orphans` and
/// `recoverable` count the whole chat. A chat the pick does not cover is refused.
fn conversation_text(reader: &SqliteReader, scope: &BoundScope, id: &str) -> Result<Value> {
    let rule = messages_rule(scope)?;
    let ReadableChat {
        rowid: chat,
        visible,
        ..
    } = readable_chat(reader, id, &rule)?;
    let columns = table_columns(reader, "message")?;
    let mut absent_columns = 0;
    let explaining = EXPLAINING_COLUMNS.map(|name| {
        if columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case(name))
        {
            format!("m.{name}")
        } else {
            absent_columns += 1;
            "NULL".to_owned()
        }
    });
    let [associated, retracted, item, attachments] = &explaining;
    let mut empty = EmptyBodies {
        columns: [0; EMPTY_BODY_COLUMNS.len()],
        attachment_rows: 0,
        none: 0,
        absent: 0,
    };
    let mut empty_columns: Vec<String> = EMPTY_BODY_COLUMNS
        .iter()
        .map(|name| {
            if columns
                .iter()
                .any(|column| column.eq_ignore_ascii_case(name))
            {
                // Only whether a payload is set matters, and a payload can
                // be larger than the reader's SQLite value limit, which would
                // refuse the whole query. `length` of a blob is its size.
                if LARGE_BLOB_COLUMNS.contains(name) {
                    format!("length(m.{name})")
                } else {
                    format!("m.{name}")
                }
            } else {
                empty.absent += 1;
                "NULL".to_owned()
            }
        })
        .collect();
    let join = table_columns(reader, "message_attachment_join")?;
    empty_columns.push(
        if join
            .iter()
            .any(|column| column.eq_ignore_ascii_case("message_id"))
        {
            "EXISTS (SELECT 1 FROM main.message_attachment_join j WHERE j.message_id = m.ROWID)"
                .to_owned()
        } else {
            empty.absent += 1;
            "NULL".to_owned()
        },
    );
    let empty_columns = empty_columns.join(", ");
    // The page order of MESSAGES_PAGE_IN_CHAT, so the same newest messages
    // the desk check listed are the ones classified.
    let sql = format!(
        "SELECT m.text, m.attributedBody, {associated}, {retracted}, {item}, {attachments},
            CASE WHEN m.date IS NULL OR m.date = 0 THEN NULL
                ELSE m.date / 1000000 - (m.date % 1000000 < 0) END AS sort_ms,
            {empty_columns}
        FROM main.chat c
        JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
        JOIN main.message m ON m.ROWID = cm.message_id
        WHERE c.ROWID = ?1 {visible}
        ORDER BY sort_ms IS NULL, sort_ms DESC, m.guid COLLATE BINARY
        LIMIT {EXAMINED_MESSAGES}"
    );
    let mut counts = [0u64; WHY_NAMES.len()];
    let mut decoding = Decoding::new();
    reader
        .query(&sql, [chat], |row| {
            let reason = why(row, &mut decoding)?;
            if matches!(reason, Why::BodyEmpty) {
                // The columns after the seven `why` reads.
                empty.add(row, 7)?;
            }
            counts[reason as usize] += 1;
            Ok(())
        })
        .map_err(sql_error)?;

    let mut joined = 0u64;
    let mut orphans = 0u64;
    reader
        .query(
            "SELECT count(*), count(*) - count(m.ROWID) FROM main.chat c
            JOIN main.chat_message_join cm ON cm.chat_id = c.ROWID
            LEFT JOIN main.message m ON m.ROWID = cm.message_id
            WHERE c.ROWID = ?1",
            [chat],
            |row| {
                joined = row.get(0)?;
                orphans = row.get(1)?;
                Ok(())
            },
        )
        .map_err(sql_error)?;
    // Newer chat.db versions move deleted messages to this table until they
    // are purged; older ones lack it, which is reported as null.
    let recoverable = if table_columns(reader, "chat_recoverable_message_join")?
        .iter()
        .any(|column| column.eq_ignore_ascii_case("chat_id"))
    {
        let mut count = 0u64;
        reader
            .query(
                "SELECT count(*) FROM main.chat c
                JOIN main.chat_recoverable_message_join r ON r.chat_id = c.ROWID
                WHERE c.ROWID = ?1",
                [chat],
                |row| {
                    count = row.get(0)?;
                    Ok(())
                },
            )
            .map_err(sql_error)?;
        Some(count)
    } else {
        None
    };

    let mut reply = Map::new();
    reply.insert("joined".into(), json!(joined));
    reply.insert("orphans".into(), json!(orphans));
    reply.insert("recoverable".into(), json!(recoverable));
    reply.insert("absent_columns".into(), json!(absent_columns));
    for (name, count) in WHY_NAMES.iter().zip(counts) {
        reply.insert((*name).into(), json!(count));
    }
    decoding.write(&mut reply);
    empty.write(&mut reply);
    Ok(Value::Object(reply))
}

fn why(row: &SqliteRow<'_>, decoding: &mut Decoding) -> SqliteResult<Why> {
    let blank = |text: &str| text.trim().is_empty();
    // The decoded body's text, None when it has none, Err when undecodable.
    let body_text = |body: &[u8]| {
        let decoded = decode_attributed_body(body);
        match decoded.text_state {
            TextState::Ok => Ok(decoded.text.filter(|text| !blank(text))),
            _ => Err(()),
        }
    };
    let flag = |index: usize| {
        row.get::<_, Option<i64>>(index)
            .ok()
            .flatten()
            .is_some_and(|value| value != 0)
    };
    let explain = |fallback| {
        if flag(2) {
            Why::Associated
        } else if flag(3) {
            Why::Retracted
        } else if flag(4) {
            Why::Event
        } else if flag(5) {
            Why::AttachmentOnly
        } else {
            fallback
        }
    };
    let text = row.get_ref(0)?.as_str_or_null();
    let body = row.get_ref(1)?.as_blob_or_null();
    Ok(match (text, body) {
        (Err(_), _) => Why::TextUnreadable,
        (Ok(Some(text)), _) if !blank(text) => Why::Text,
        (Ok(Some(_)), Ok(Some(body))) if matches!(body_text(body), Ok(Some(_))) => {
            Why::BlankShadowsBody
        }
        (Ok(Some(_)), _) => explain(Why::TextBlank),
        (Ok(None), Ok(Some(body))) => {
            decoding.body(body);
            match body_text(body) {
                Ok(Some(_)) => Why::BodyText,
                Ok(None) => explain(Why::BodyEmpty),
                Err(()) => Why::BodyUndecodable,
            }
        }
        // The reader also reports a non-blob body as undecodable.
        (Ok(None), Err(_)) => {
            decoding.not_blob();
            Why::BodyUndecodable
        }
        (Ok(None), Ok(None)) => explain(Why::BothEmpty),
    })
}

/// A table's column names, empty when the table does not exist.
fn table_columns(reader: &SqliteReader, table: &'static str) -> Result<Vec<String>> {
    let mut columns = Vec::new();
    // PRAGMA arguments cannot be bound; `table` is one of this module's literals.
    reader
        .query(&format!("PRAGMA main.table_info({table})"), [], |row| {
            columns.push(row.get::<_, String>(1)?);
            Ok(())
        })
        .map_err(sql_error)?;
    Ok(columns)
}
