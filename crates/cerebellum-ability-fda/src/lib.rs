#![forbid(unsafe_code)]
#![cfg(target_os = "macos")]

//! Source discovery and read policy for the macOS Full Disk Access helper.

pub mod manifest;

use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
    time::Instant,
};

use cerebellum_ability::{
    filter::TaggedItem,
    helper_server::{ErrorCode, PermissionStatus, Setup, Store, TokenStatus},
    items::{Conversation, Item, Mailbox},
    page::{build_page, ScopeChoice},
    validate_args, validate_scope, BoundScope, Token, ValidatedArgs,
};
use cerebellum_macos::ability_store::{
    SqliteError, SqliteErrorCode, SqlitePreflight, SqlitePreflightError, SqliteReader,
    SqliteResult, StoreDirectory,
};
use serde_json::Value;

const FAILED: ErrorCode = ErrorCode::AbilitySourceFailed;
type Result<T> = std::result::Result<T, ErrorCode>;

#[derive(Default)]
pub struct FdaStore {
    home: Option<StoreDirectory>,
}

pub fn open_store() -> FdaStore {
    FdaStore::default()
}

enum FoundStore {
    Missing,
    PermissionMissing,
    ClosedWal,
    Present(StoreDirectory, SqlitePreflight),
}

impl FdaStore {
    fn discover(&mut self, token: Token) -> Result<FoundStore> {
        use FoundStore::{ClosedWal, Missing, Present};
        if !matches!(token, Token::Messages | Token::Mail) {
            return Err(FAILED);
        }
        if self.home.is_none() {
            self.home = Some(match StoreDirectory::home() {
                Ok(home) => home,
                Err(error) => return absent_or_refused(error),
            });
        }
        let home = self.home.as_ref().expect("home anchor initialized");
        let (root, database) = match token {
            Token::Messages => (
                home.open_directory(Path::new("Library/Messages")),
                "chat.db",
            ),
            Token::Mail => {
                let mail = match home.open_directory(Path::new("Library/Mail")) {
                    Ok(mail) => mail,
                    Err(error) => return absent_or_refused(error),
                };
                let names = match mail.entries() {
                    Ok(names) => names,
                    Err(error) => return absent_or_refused(error),
                };
                let Some(version) = highest_version(&names) else {
                    return Ok(Missing);
                };
                (
                    mail.open_directory(Path::new(version)),
                    "MailData/Envelope Index",
                )
            }
            _ => return Err(FAILED),
        };
        let root = match root {
            Ok(root) => root,
            Err(error) => return absent_or_refused(error),
        };
        match SqlitePreflight::read(&root, Path::new(database)) {
            Ok(preflight) => Ok(Present(root, preflight)),
            Err(SqlitePreflightError::Main(error)) => absent_or_refused(error),
            Err(SqlitePreflightError::Sidecar(error)) => match error.kind() {
                io::ErrorKind::NotFound => Ok(ClosedWal),
                _ => Err(FAILED),
            },
        }
    }

    fn permission(
        &mut self,
        token: Token,
        mode: Probe,
        deadline: Instant,
    ) -> Result<PermissionStatus> {
        let status = match self.discover(token)? {
            FoundStore::Missing => PermissionStatus::SourceMissing,
            FoundStore::PermissionMissing => PermissionStatus::PermissionMissing,
            FoundStore::ClosedWal => PermissionStatus::Granted,
            FoundStore::Present(_, _) if matches!(mode, Probe::Setup) => PermissionStatus::Granted,
            FoundStore::Present(_, preflight) => {
                let reader = preflight.open_read_only(deadline).map_err(sql_error)?;
                let recognized = in_snapshot(&reader, || {
                    manifest::recognizes(&reader, token).map_err(sql_error)
                })?;
                if recognized {
                    PermissionStatus::Granted
                } else {
                    PermissionStatus::FormatUnrecognized
                }
            }
        };
        Ok(status)
    }

    fn read<T>(
        &mut self,
        token: Token,
        deadline: Instant,
        project: impl FnOnce(&StoreDirectory, &SqliteReader) -> Result<T>,
    ) -> Result<T> {
        let FoundStore::Present(root, preflight) = self.discover(token)? else {
            // The host's preflight already reports missing sources/permissions.
            // Read frames have no per-token status for a store that disappeared.
            return Err(FAILED);
        };
        let reader = preflight.open_read_only(deadline).map_err(sql_error)?;
        in_snapshot(&reader, || {
            if !manifest::recognizes(&reader, token).map_err(sql_error)? {
                return Err(FAILED);
            }
            project(&root, &reader)
        })
    }
}

enum Probe {
    Status,
    Setup,
}

fn absent_or_refused(error: io::Error) -> Result<FoundStore> {
    match error.kind() {
        io::ErrorKind::NotFound => Ok(FoundStore::Missing),
        io::ErrorKind::PermissionDenied => Ok(FoundStore::PermissionMissing),
        _ => Err(FAILED),
    }
}

fn sql_error(error: SqliteError) -> ErrorCode {
    match error.sqlite_error_code() {
        Some(
            SqliteErrorCode::DatabaseBusy
            | SqliteErrorCode::DatabaseLocked
            | SqliteErrorCode::OperationInterrupted,
        ) => ErrorCode::AbilitySourceTimeout,
        _ => FAILED,
    }
}

fn highest_version(names: &[OsString]) -> Option<&OsStr> {
    names
        .iter()
        .filter_map(|name| {
            let digits = name.to_str()?.strip_prefix('V')?;
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // Compare by significant digits so even a very large decimal is
            // considered, without relying on an integer type's width.
            let significant = digits.trim_start_matches('0');
            Some(((significant.len(), significant, name), name.as_os_str()))
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, name)| name)
}

fn in_snapshot<T>(reader: &SqliteReader, run: impl FnOnce() -> Result<T>) -> Result<T> {
    // Keep a statement on the main database active while checking the schema
    // and projecting rows, so SQLite uses the same read snapshot for both.
    // The aggregate yields a row even for an empty database.
    let mut run = Some(run);
    let mut result = None;
    reader
        .query("SELECT count(*) FROM main.sqlite_schema", [], |_| {
            result = run.take().map(|run| run());
            Ok(())
        })
        .map_err(sql_error)?;
    result.ok_or(FAILED)?
}

impl Store for FdaStore {
    fn status(&mut self, tokens: &[Token], deadline: Instant) -> Result<Vec<TokenStatus>> {
        tokens
            .iter()
            .map(|&token| {
                let status = self.permission(token, Probe::Status, deadline)?;
                Ok(TokenStatus { token, status })
            })
            .collect()
    }

    fn setup(&mut self, token: Token, deadline: Instant) -> Result<Setup> {
        self.permission(token, Probe::Setup, deadline)
            .map(Setup::Decided)
    }

    fn proceed(&mut self, _: Token) -> Result<PermissionStatus> {
        Err(FAILED)
    }

    fn choices(&mut self, token: Token, deadline: Instant) -> Result<Vec<ScopeChoice>> {
        self.read(token, deadline, |_, reader| match token {
            Token::Messages => Ok(chats(reader, None)?.into_iter().map(Chat::choice).collect()),
            Token::Mail => mailboxes(reader, None)?
                .into_iter()
                .map(|id| {
                    let (label, account) = manifest::mailbox_label(&id).ok_or(FAILED)?;
                    Ok(ScopeChoice {
                        id,
                        label,
                        account: Some(account),
                        kind: None,
                    })
                })
                .collect(),
            _ => Err(FAILED),
        })
    }

    fn call(
        &mut self,
        token: Token,
        op: &str,
        args: &Value,
        scope: &Value,
        deadline: Instant,
    ) -> Result<Value> {
        let args = validate_args(token, op, args).map_err(|_| FAILED)?;
        let scope = validate_scope(token, scope).map_err(|_| FAILED)?;
        self.read(token, deadline, |_, reader| match (token, op) {
            (Token::Messages, "conversations.list") | (Token::Mail, "mailboxes.list") => {
                container_page(reader, op, &args, &scope)
            }
            _ => Err(FAILED),
        })
    }
}

struct Chat {
    id: String,
    title: Option<String>,
    identifier: Option<String>,
    account: Option<String>,
    participants: Vec<String>,
    last_message_ms: Option<i64>,
}

impl Chat {
    fn choice(self) -> ScopeChoice {
        let label = self.title.unwrap_or_else(|| {
            if self.participants.is_empty() {
                self.identifier.unwrap_or_default()
            } else {
                self.participants.join(", ")
            }
        });
        ScopeChoice {
            id: self.id,
            label,
            account: self.account,
            kind: None,
        }
    }

    fn item(self) -> Item {
        Item::Conversation(Conversation {
            id: self.id,
            title: self.title,
            participants: self.participants,
            last_message_ms: self.last_message_ms,
            truncated: Vec::new(),
        })
    }
}

fn chats(reader: &SqliteReader, id: Option<&str>) -> Result<Vec<Chat>> {
    let mut chats: Vec<Chat> = Vec::new();
    let mut visit = |row: &cerebellum_macos::ability_store::SqliteRow<'_>| -> SqliteResult<()> {
        let id: String = row.get(0)?;
        let participant: Option<String> = row.get(4)?;
        if let Some(chat) = chats.last_mut().filter(|chat| chat.id == id) {
            chat.participants.extend(participant);
        } else {
            chats.push(Chat {
                id,
                title: row
                    .get::<_, Option<String>>(1)?
                    .filter(|name| !name.is_empty()),
                identifier: row.get(2)?,
                account: row.get(3)?,
                participants: participant.into_iter().collect(),
                last_message_ms: row
                    .get::<_, Option<i64>>(5)?
                    .and_then(manifest::chat_date_ms),
            });
        }
        Ok(())
    };
    match id {
        Some(id) => reader.query(manifest::CHAT_BY_GUID, [id], &mut visit),
        None => reader.query(manifest::CHAT_CHOICES, [], &mut visit),
    }
    .map_err(sql_error)?;
    for chat in &mut chats {
        chat.participants.sort_unstable();
        chat.participants.dedup();
    }
    Ok(chats)
}

fn mailboxes(reader: &SqliteReader, id: Option<&str>) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    let mut visit = |row: &cerebellum_macos::ability_store::SqliteRow<'_>| {
        ids.push(row.get(0)?);
        Ok(())
    };
    match id {
        Some(id) => reader.query(manifest::MAILBOX_BY_URL, [id], &mut visit),
        None => reader.query(manifest::MAILBOX_CHOICES, [], &mut visit),
    }
    .map_err(sql_error)?;
    Ok(ids)
}

fn container_page(
    reader: &SqliteReader,
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
) -> Result<Value> {
    let token = scope.token();
    let mut items = Vec::new();
    for id in scope.ids() {
        let item = match token {
            Token::Messages => only_bound(chats(reader, Some(id))?)?.item(),
            Token::Mail => {
                let id = only_bound(mailboxes(reader, Some(id))?)?;
                let (title, account) = manifest::mailbox_label(&id).ok_or(FAILED)?;
                Item::Mailbox(Mailbox {
                    id,
                    title: Some(title),
                    account: Some(account),
                    truncated: Vec::new(),
                })
            }
            _ => return Err(FAILED),
        };
        items.push(TaggedItem::from_item(item));
    }
    let page = build_page(token, op, args, scope, items).map_err(|_| FAILED)?;
    serde_json::to_value(page).map_err(|_| FAILED)
}

fn only_bound<T>(mut rows: Vec<T>) -> Result<T> {
    match rows.len() {
        0 => Err(ErrorCode::AbilityScopeStale),
        1 => rows.pop().ok_or(FAILED),
        _ => Err(FAILED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_ability::helper_server::{Server, SystemClock, UnixTransport};
    use rusqlite::Connection;
    use serde_json::json;
    use std::{
        fs,
        io::{Read, Write},
        os::unix::{fs::symlink, net::UnixStream},
        path::PathBuf,
        sync::{Mutex, MutexGuard},
        thread::{self, JoinHandle},
        time::Duration,
    };

    // SQLite's virtual filesystem checks descriptors across the process. Do
    // not let a second fixture open files while a request is taking a reading.
    static FIXTURES: Mutex<()> = Mutex::new(());
    const CHAT_DB: &str = "Library/Messages/chat.db";
    const MAIL_DB: &str = "Library/Mail/V10/MailData/Envelope Index";

    struct Fixture {
        home: PathBuf,
        _lock: MutexGuard<'static, ()>,
    }

    impl Fixture {
        fn new() -> Self {
            let lock = FIXTURES.lock().unwrap_or_else(|e| e.into_inner());
            let home = PathBuf::from(format!(
                "/tmp/cerebellum-ability-fda-{}",
                std::process::id()
            ));
            fs::create_dir(&home).unwrap();
            Self { home, _lock: lock }
        }

        fn database(&self, relative: &str, token: Token) -> Connection {
            let file = self.home.join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let db = Connection::open(file).unwrap();
            for table in manifest::tables(token).unwrap() {
                let columns = table
                    .columns
                    .iter()
                    .map(|column| match *column {
                        "ROWID" => "ROWID INTEGER PRIMARY KEY",
                        other => other,
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                db.execute_batch(&format!("CREATE TABLE {} ({columns});", table.name))
                    .unwrap();
            }
            db
        }

        fn start(&self) -> Session {
            self.start_with_anchor(self.home.clone())
        }

        fn start_with_anchor(&self, home: PathBuf) -> Session {
            let (mut client, server) = UnixStream::pair().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(12)))
                .unwrap();
            let worker = thread::spawn(move || {
                Server::new(
                    UnixTransport::new(server).unwrap(),
                    SystemClock,
                    "fixture-revision".to_owned(),
                    move || FdaStore {
                        home: Some(StoreDirectory::fixture_home(&home).unwrap()),
                    },
                    || Some(()),
                    |_, ()| true,
                )
                .serve();
            });
            assert_eq!(
                receive(&mut client),
                json!({"type":"hello","build_commit":"fixture-revision"})
            );
            Session { client, worker }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.home).unwrap();
        }
    }

    struct Session {
        client: UnixStream,
        worker: JoinHandle<()>,
    }

    impl Session {
        fn request(&mut self, value: Value) -> Value {
            let body = serde_json::to_vec(&value).unwrap();
            self.client
                .write_all(&(body.len() as u32).to_be_bytes())
                .unwrap();
            self.client.write_all(&body).unwrap();
            receive(&mut self.client)
        }

        fn status(&mut self, tokens: &[Token]) -> Value {
            self.request(json!({"method":"status","tokens":tokens}))
        }

        fn setup(&mut self, token: Token) -> Value {
            self.request(json!({"method":"setup","token":token}))
        }

        fn close(self) {
            drop(self.client);
            self.worker.join().unwrap();
        }
    }

    fn receive(stream: &mut UnixStream) -> Value {
        let mut len = [0; 4];
        stream.read_exact(&mut len).unwrap();
        let mut bytes = vec![0; u32::from_be_bytes(len) as usize];
        stream.read_exact(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn status(values: &[(Token, &str)]) -> Value {
        let tokens: Vec<_> = values
            .iter()
            .map(|(token, status)| json!({"token":token,"status":status}))
            .collect();
        json!({"type":"status","tokens":tokens})
    }

    fn failure() -> Value {
        json!({"type":"error","code":"ability_source_failed"})
    }

    #[test]
    fn hello_precedes_any_home_open_and_the_first_token_discovers_its_store() {
        let fx = Fixture::new();
        let anchor = fx.home.join("uncreated");
        let mut helper = fx.start_with_anchor(anchor.clone());
        drop(fx.database("uncreated/Library/Messages/chat.db", Token::Messages));
        assert_eq!(
            helper.status(&[Token::Messages]),
            status(&[(Token::Messages, "granted")])
        );
        helper.close();
    }

    #[test]
    fn highest_decimal_version_never_falls_back_to_an_older_index() {
        let fx = Fixture::new();
        drop(fx.database("Library/Mail/V9/MailData/Envelope Index", Token::Mail));
        fs::create_dir(fx.home.join("Library/Mail/V10")).unwrap();
        fs::create_dir(fx.home.join("Library/Mail/V200-beta")).unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Mail]),
            status(&[(Token::Mail, "source_missing")])
        );
        assert_eq!(
            helper.setup(Token::Mail),
            json!({"type":"setup","status":"source_missing"})
        );
        assert_eq!(
            helper.request(json!({"method":"choices","token":Token::Mail,"key":"mailbox"})),
            failure()
        );
        assert_eq!(
            helper.request(
                json!({"method":"call","token":Token::Mail,"op":"mailboxes.list",
            "args":{},"scope":{"mailbox":["imap://fixture/INBOX"]}})
            ),
            failure()
        );
        helper.close();

        let large = [
            "V9",
            "V18446744073709551616",
            "V0000010",
            "V+999",
            "V",
            "V١",
        ]
        .map(OsString::from);
        assert_eq!(
            highest_version(&large),
            Some(OsStr::new("V18446744073709551616"))
        );
    }

    #[test]
    fn closed_wal_is_granted_but_unreadable_without_affecting_messages() {
        let fx = Fixture::new();
        let mail = fx.database(MAIL_DB, Token::Mail);
        mail.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        drop(mail);
        let chat = fx.database(CHAT_DB, Token::Messages);
        chat.execute_batch(
            "INSERT INTO chat VALUES (1, 'chat-fixture', 'Fixture Chat', 'fallback', 'SMS')",
        )
        .unwrap();
        drop(chat);
        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Mail, Token::Messages]),
            status(&[(Token::Mail, "granted"), (Token::Messages, "granted")])
        );
        assert_eq!(
            helper.setup(Token::Mail),
            json!({"type":"setup","status":"granted"})
        );
        assert_eq!(
            helper.request(json!({"method":"choices","token":Token::Mail,"key":"mailbox"})),
            failure()
        );
        assert_eq!(
            helper
                .request(json!({"method":"choices","token":Token::Messages,"key":"conversation"})),
            json!({"type":"result","value":{"choices":[{"id":"chat-fixture","label":"Fixture Chat","account":"SMS"}]}})
        );
        assert!(!fx.home.join(format!("{MAIL_DB}-wal")).exists());
        assert!(!fx.home.join(format!("{MAIL_DB}-shm")).exists());
        helper.close();
    }

    #[test]
    fn confinement_error_fails_the_whole_status_frame() {
        let fx = Fixture::new();
        drop(fx.database(MAIL_DB, Token::Mail));
        drop(fx.database(CHAT_DB, Token::Messages));
        fs::rename(fx.home.join("Library/Messages"), fx.home.join("outside")).unwrap();
        symlink(fx.home.join("outside"), fx.home.join("Library/Messages")).unwrap();
        let mut helper = fx.start();
        assert_eq!(helper.status(&[Token::Mail, Token::Messages]), failure());
        helper.close();
        fs::remove_file(fx.home.join("Library/Messages")).unwrap();
        fs::rename(fx.home.join("outside"), fx.home.join("Library/Messages")).unwrap();

        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Mail, Token::Messages]),
            status(&[(Token::Mail, "granted"), (Token::Messages, "granted")])
        );
        helper.close();
    }

    #[test]
    fn schema_drift_after_status_refuses_the_call_and_is_reported_by_next_status() {
        let fx = Fixture::new();
        let db = fx.database(CHAT_DB, Token::Messages);
        db.execute_batch(
            "INSERT INTO chat VALUES (1, 'chat-fixture', 'Fixture Chat', 'fallback', 'SMS')",
        )
        .unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Messages]),
            status(&[(Token::Messages, "granted")])
        );
        db.execute_batch("ALTER TABLE message DROP COLUMN attributedBody")
            .unwrap();
        let call = json!({"method":"call","token":Token::Messages,"op":"conversations.list",
            "args":{},"scope":{"conversation":["chat-fixture"]}});
        assert_eq!(helper.request(call), failure());
        assert_eq!(
            helper.status(&[Token::Messages]),
            status(&[(Token::Messages, "format_unrecognized")])
        );
        assert_eq!(
            helper.setup(Token::Messages),
            json!({"type":"setup","status":"granted"})
        );
        helper.close();
    }

    #[test]
    fn schema_drift_between_choice_pages_never_returns_a_partial_page() {
        let fx = Fixture::new();
        let db = fx.database(MAIL_DB, Token::Mail);
        db.execute_batch(
            "INSERT INTO mailboxes VALUES (1, 'imap://a/INBOX'), (2, 'imap://b/INBOX')",
        )
        .unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Mail]),
            status(&[(Token::Mail, "granted")])
        );
        let mut request = json!({"method":"choices","token":Token::Mail,"key":"mailbox","limit":1});
        let first = helper.request(request.clone());
        assert_eq!(
            first["value"]["choices"],
            json!([{"id":"imap://a/INBOX","label":"INBOX","account":"a"}])
        );
        let cursor = first["value"]["next_cursor"].as_str().unwrap();
        db.execute_batch("ALTER TABLE recipients DROP COLUMN position")
            .unwrap();
        request["cursor"] = json!(cursor);
        assert_eq!(helper.request(request), failure());
        assert_eq!(
            helper.status(&[Token::Mail]),
            status(&[(Token::Mail, "format_unrecognized")])
        );
        helper.close();
    }

    #[test]
    fn choices_use_only_container_labels_and_mail_list_carries_the_same_title_and_account() {
        let fx = Fixture::new();
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(
                "INSERT INTO chat VALUES
                (1, 'a', 'Named', 'a-fallback', 'iMessage'),
                (2, 'b', '', 'b-fallback', 'SMS'),
                (3, 'c', NULL, 'c-fallback', 'iMessage'),
                (4, 'd', NULL, 'd-fallback', 'SMS');
            INSERT INTO handle VALUES (1, 'Zulu'), (2, 'Alpha');
            INSERT INTO chat_handle_join VALUES (1, 1), (2, 1), (3, 1), (3, 2);
            INSERT INTO message VALUES (1, 'message-1', 1234000000, 0, 1, 'not a label', NULL);
            INSERT INTO chat_message_join VALUES (1, 1);",
            )
            .unwrap();
        fx.database(MAIL_DB, Token::Mail).execute_batch(
            "INSERT INTO mailboxes VALUES
                (1, 'imap://a/INBOX'), (2, 'imap://b/INBOX'), (3, 'local:///Saved%20Mail/%E2%9C%93');
            INSERT INTO subjects VALUES (1, 'not a label either');",
        ).unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper
                .request(json!({"method":"choices","token":Token::Messages,"key":"conversation"})),
            json!({"type":"result","value":{"choices":[
                {"id":"a","label":"Named","account":"iMessage"},
                {"id":"b","label":"Zulu","account":"SMS"},
                {"id":"c","label":"Alpha, Zulu","account":"iMessage"},
                {"id":"d","label":"d-fallback","account":"SMS"}
            ]}})
        );
        assert_eq!(
            helper.request(json!({"method":"choices","token":Token::Mail,"key":"mailbox"})),
            json!({"type":"result","value":{"choices":[
                {"id":"imap://a/INBOX","label":"INBOX","account":"a"},
                {"id":"imap://b/INBOX","label":"INBOX","account":"b"},
                {"id":"local:///Saved%20Mail/%E2%9C%93","label":"Saved Mail/✓","account":"local"}
            ]}})
        );
        assert_eq!(
            helper.request(
                json!({"method":"call","token":Token::Mail,"op":"mailboxes.list",
            "args":{},"scope":{"mailbox":["imap://a/INBOX","imap://b/INBOX"]}})
            ),
            json!({"type":"result","value":{"items":[
                {"id":"imap://a/INBOX","title":"INBOX","account":"a","truncated":[]},
                {"id":"imap://b/INBOX","title":"INBOX","account":"b","truncated":[]}
            ]}})
        );
        assert_eq!(
            helper.request(
                json!({"method":"call","token":Token::Messages,"op":"conversations.list",
            "args":{},"scope":{"conversation":["a","c"]}})
            ),
            json!({"type":"result","value":{"items":[
                {"id":"a","title":"Named","participants":["Zulu"],"last_message_ms":978307201234_i64,"truncated":[]},
                {"id":"c","title":null,"participants":["Alpha","Zulu"],"last_message_ms":null,"truncated":[]}
            ]}})
        );
        assert_eq!(
            helper.request(
                json!({"method":"call","token":Token::Mail,"op":"mailboxes.list",
            "args":{},"scope":{"mailbox":["imap://a/INBOX","imap://b/deleted"]}})
            ),
            json!({"type":"error","code":"ability_scope_stale"})
        );
        helper.close();
    }

    #[test]
    fn emlx_route_preserves_account_and_mailbox_and_refuses_unsafe_components() {
        let uuid = "55555555-A000-4000-B000-000000000001";
        let route = manifest::EmlxLocation::from_row("imap://account-A/Inbox/Saved%20Mail", 383621)
            .unwrap();
        let (full, partial) = route.files_in_store(uuid).unwrap();
        assert_eq!(full, Path::new("account-A/Inbox.mbox/Saved Mail.mbox/55555555-A000-4000-B000-000000000001/Data/3/8/3/Messages/383621.emlx"));
        assert_eq!(partial, Path::new("account-A/Inbox.mbox/Saved Mail.mbox/55555555-A000-4000-B000-000000000001/Data/3/8/3/Messages/383621.partial.emlx"));
        let route = manifest::EmlxLocation::from_row("imap://account-B/Inbox", 830).unwrap();
        assert_eq!(
            route.files_in_store(uuid).unwrap().0,
            Path::new(
                "account-B/Inbox.mbox/55555555-A000-4000-B000-000000000001/Data/Messages/830.emlx"
            )
        );
        assert!(route.files_in_store("..",).is_none());
        for url in [
            "imap://%2e%2e/Inbox",
            "imap://account-A/%2E%2E/Inbox",
            "imap://account-A/One%2fTwo",
            "local:///Inbox",
        ] {
            assert!(
                manifest::EmlxLocation::from_row(url, 830).is_none(),
                "{url}"
            );
        }
    }
}
