#![forbid(unsafe_code)]
#![cfg(target_os = "macos")]

//! Source discovery and read policy for the macOS Full Disk Access helper.

pub mod manifest;
mod people;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::{OsStr, OsString},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Instant,
};

use cerebellum_ability::{
    caps::{self, ENTRY_BYTES, FREE_TEXT_BYTES},
    emlx,
    filter::TaggedItem,
    helper_server::{ErrorCode, PermissionStatus, Setup, Store, TokenStatus},
    ids::MAX_ID_BYTES,
    items::{
        Address, BodyState, Conversation, Item, MailMessage, MailSummary, Mailbox, Message,
        TextState,
    },
    mailboxes::{self, MacMailPick},
    page::{build_page, covering_page_value, resume_after, ScopeChoice, CHOICE_LABEL_BYTES},
    typedstream::{decode_attributed_body, DecodedText},
    validate_args, validate_scope, BoundScope, Token, ValidatedArgs,
};
use cerebellum_macos::ability_store::{
    SqliteError, SqliteErrorCode, SqlitePreflight, SqlitePreflightError, SqliteReader,
    SqliteResult, SqliteRow, StoreDirectory,
};
use people::{ContactNames, Participant, Rule, Unresolved};
use serde_json::Value;

const FAILED: ErrorCode = ErrorCode::AbilitySourceFailed;
const NOT_FOUND: ErrorCode = ErrorCode::AbilityItemNotFound;
type Result<T> = std::result::Result<T, ErrorCode>;

#[cfg(test)]
type TestOpen = Box<dyn FnOnce(SqlitePreflight, Instant) -> SqliteResult<SqliteReader>>;

#[derive(Default)]
pub struct FdaStore {
    home: Option<StoreDirectory>,
    #[cfg(test)]
    test_open: Option<TestOpen>,
    #[cfg(test)]
    before_mail_recheck: Option<Box<dyn FnOnce()>>,
    #[cfg(test)]
    after_mail_identity_recheck: Option<Box<dyn FnOnce()>>,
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
        #[cfg(test)]
        let reader = match self.test_open.take() {
            Some(open) => open(preflight, deadline),
            None => preflight.open_read_only(deadline),
        };
        #[cfg(not(test))]
        let reader = preflight.open_read_only(deadline);
        let reader = reader.map_err(sql_error)?;
        in_snapshot(&reader, || {
            if !manifest::recognizes(&reader, token).map_err(sql_error)? {
                return Err(FAILED);
            }
            project(&root, &reader)
        })
    }

    /// Optional labels from the AddressBook root and its account stores.
    fn contact_names(&self, deadline: Instant) -> ContactNames {
        let Some(book) = self
            .home
            .as_ref()
            .and_then(|home| home.open_directory(Path::new(CONTACTS_ROOT)).ok())
        else {
            return ContactNames::new();
        };
        let mut stores = vec![PathBuf::from(manifest::CONTACTS_DATABASE)];
        let mut sources: Vec<_> = book
            .open_directory(Path::new("Sources"))
            .and_then(|sources| sources.entries())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|name| name.into_string().ok())
            .filter(|name| {
                // Account folders are named by UUID.
                (1..=64).contains(&name.len())
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .collect();
        sources.sort_unstable();
        sources.truncate(MAX_CONTACT_SOURCES);
        stores.extend(sources.into_iter().map(|name| {
            Path::new("Sources")
                .join(name)
                .join(manifest::CONTACTS_DATABASE)
        }));
        let mut names = ContactNames::new();
        for store in stores {
            if Instant::now() >= deadline {
                break;
            }
            let Ok(preflight) = SqlitePreflight::read(&book, &store) else {
                continue;
            };
            let Ok(reader) = preflight.open_read_only(deadline) else {
                continue;
            };
            // An unreadable store adds no labels; don't use rows from a
            // snapshot that could not be read in full.
            let Ok(snapshot) = in_snapshot(&reader, || {
                if !manifest::recognizes_tables(&reader, manifest::CONTACTS).map_err(sql_error)? {
                    return Ok(ContactNames::new());
                }
                read_contact_names(&reader)
            }) else {
                continue;
            };
            for (address, owners) in snapshot {
                names.entry(address).or_default().extend(owners);
            }
        }
        names
    }
}

const CONTACTS_ROOT: &str = "Library/Application Support/AddressBook";
/// The most account stores read, beyond the root store.
const MAX_CONTACT_SOURCES: usize = 64;

fn read_contact_names(reader: &SqliteReader) -> Result<ContactNames> {
    // A value that is not text names nothing the reader can match.
    fn text<'a>(row: &'a SqliteRow<'_>, index: usize) -> SqliteResult<Option<&'a str>> {
        Ok(row.get_ref(index)?.as_str().ok())
    }
    let mut rows = 0;
    let mut names = ContactNames::new();
    reader
        .query(manifest::CONTACT_ADDRESSES, [row_limit()], |row| {
            rows += 1;
            let Some(address) = text(row, 3)?.filter(|address| address.len() <= MAX_ID_BYTES)
            else {
                return Ok(());
            };
            let owners = names.entry(people::Address::parse(address)).or_default();
            if let Some(name) = people::card_name(text(row, 0)?, text(row, 1)?, text(row, 2)?) {
                owners.insert(caps::string_prefix(&name, CHOICE_LABEL_BYTES).to_owned());
            }
            Ok(())
        })
        .map_err(sql_error)?;
    if rows > MAX_LISTED_ROWS {
        return Err(FAILED);
    }
    Ok(names)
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
        match token {
            Token::Messages => {
                let participants = self.read(token, deadline, |_, reader| participants(reader))?;
                // Contacts only supplies labels. Leave time to send the
                // choices by address even if a Contacts read times out.
                let now = Instant::now();
                let names = self.contact_names(now + deadline.saturating_duration_since(now) / 2);
                Ok(people::choices(&names, participants))
            }
            Token::Mail => self.with_mail_offer(deadline, |_, _, offer| {
                offer.names.is_some().then_some(offer.choices).ok_or(FAILED)
            }),
            _ => Err(FAILED),
        }
    }

    fn call(
        &mut self,
        token: Token,
        op: &str,
        args: &Value,
        scope: &Value,
        deadline: Instant,
    ) -> Result<Value> {
        #[cfg(feature = "desk-probe")]
        if token == Token::Mail && op == "desk.account_names" {
            // Which case decided the Mail choices, as counts only, for the
            // desk check. It takes no arguments and no scope.
            let empty = |value: &Value| value.as_object().is_some_and(|value| value.is_empty());
            if !empty(args) || !empty(scope) {
                return Err(FAILED);
            }
            return self.with_mail_offer(deadline, |_, _, offer| {
                let source = if offer.names.is_some() {
                    "accounts4"
                } else {
                    "unavailable"
                };
                // Count all mailbox account groupings for the diagnostic,
                // including accounts that could not be verified and offered.
                let total = offer
                    .urls
                    .iter()
                    .filter_map(|url| mailboxes::readable_account(url))
                    .collect::<BTreeSet<_>>()
                    .len();
                let hidden = total.saturating_sub(offer.choices.len());
                Ok(serde_json::json!({"source": source, "hidden": hidden}))
            });
        }
        #[cfg(feature = "desk-probe")]
        if token == Token::Mail && op == "desk.mailbox_counts" {
            let mailbox = args
                .as_object()
                .filter(|args| args.len() == 1)
                .and_then(|args| args.get("mailbox"))
                .and_then(Value::as_str)
                .ok_or(FAILED)?
                .to_owned();
            let scope = validate_scope(token, scope).map_err(|_| FAILED)?;
            if scope.ids().len() != 1 {
                return Err(FAILED);
            }
            return self.with_mail_offer(deadline, |_, reader, offer| {
                offer.check_bound(&scope)?;
                mail_index_count(reader, &scope, &mailbox)
            });
        }
        let args = validate_args(token, op, args).map_err(|_| FAILED)?;
        let scope = validate_scope(token, scope).map_err(|_| FAILED)?;
        if token == Token::Messages {
            let rule = Rule::resolve(scope.ids()).map_err(|unresolved| match unresolved {
                Unresolved::Stale => ErrorCode::AbilityScopeStale,
                Unresolved::Mixed => FAILED,
            })?;
            return self.read(token, deadline, |_, reader| match op {
                "conversations.list" => conversation_page(reader, &args, &scope, &rule),
                "messages.list" => chat_message_page(reader, &args, &scope, &rule),
                _ => Err(FAILED),
            });
        }
        if token != Token::Mail {
            return Err(FAILED);
        }
        self.with_mail_offer(deadline, |root, reader, offer| {
            offer.check_bound(&scope)?;
            match op {
                "mailboxes.list" => {
                    mailbox_page(&args, &scope, offer.names.ok_or(FAILED)?, offer.urls)
                }
                "messages.list" => message_page(reader, &args, &scope, None),
                "messages.get" => mail_get(root, reader, &args, &scope),
                _ => Err(FAILED),
            }
        })
    }
}

/// Only IMAP has an established mapping from mailbox authority to Accounts4
/// UUID. Compare UUIDs case-insensitively to detect collisions, but require
/// consistent spelling for the binding itself. Excluded folders cannot make
/// an account readable, but they can still contradict its identity.
fn mail_accounts(urls: &[String]) -> BTreeSet<String> {
    let mut identities = BTreeMap::new();
    let mut readable = BTreeSet::new();
    for url in urls {
        let Some(mailbox) = mailboxes::parse(url).filter(|url| mailboxes::is_uuid(url.authority))
        else {
            continue;
        };
        let identity = Some((mailbox.scheme, mailbox.authority));
        let seen = identities
            .entry(mailbox.authority.to_ascii_lowercase())
            .or_insert(identity);
        if *seen != identity {
            *seen = None;
        }
        if mailbox.scheme == "imap" && !mailboxes::is_excluded(url) {
            readable.insert(mailbox.authority.to_owned());
        }
    }
    readable.retain(|id| {
        identities.get(&id.to_ascii_lowercase()) == Some(&Some(("imap", id.as_str())))
    });
    readable
}

fn bound_mailbox(scope: &BoundScope, url: &str) -> bool {
    mailboxes::parse(url)
        .is_some_and(|url| url.scheme == "imap" && mailboxes::is_uuid(url.authority))
        && scope.binds_container(url)
}

type AccountNames = BTreeMap<String, (String, String)>;

fn mail_scope_choices(names: &AccountNames) -> Vec<ScopeChoice> {
    let mut name_counts = BTreeMap::new();
    for (name, _) in names.values() {
        *name_counts.entry(name.as_str()).or_insert(0) += 1;
    }
    let mut by_label = BTreeMap::new();
    for (id, (name, address)) in names {
        let Some(id) = MacMailPick::encode(id, name, address) else {
            continue;
        };
        // Some clients show only the label. Put the full address in that
        // label when the account name alone cannot identify the account.
        let (label, detail) = if name_counts[name.as_str()] > 1 {
            (format!("{name} · {address}"), None)
        } else {
            (name.clone(), Some(address.clone()))
        };
        if caps::serialized_string_bytes(&label) > CHOICE_LABEL_BYTES {
            continue;
        }
        // A qualified label can also collide with another account's name.
        // Suppress every account under a repeated final label.
        by_label
            .entry(label.clone())
            .and_modify(|choice| *choice = None)
            .or_insert_with(|| {
                Some(ScopeChoice {
                    detail,
                    id,
                    label,
                    account: None,
                    kind: None,
                })
            });
    }
    by_label.into_values().flatten().collect()
}

/// Choices for a particular mailbox inventory and Accounts4 snapshot.
struct MailOffer<'a> {
    urls: Vec<String>,
    names: Option<&'a AccountNames>,
    choices: Vec<ScopeChoice>,
}

impl MailOffer<'_> {
    fn check_inventory(&self, reader: &SqliteReader) -> Result<()> {
        if mailbox_inventory(reader)? != self.urls {
            return Err(ErrorCode::AbilityScopeStale);
        }
        Ok(())
    }

    fn check_bound(&self, scope: &BoundScope) -> Result<()> {
        // The choices have unique IDs. An exact match verifies both the
        // displayed identity and that the account is still offered.
        let matched = self
            .choices
            .iter()
            .filter(|choice| scope.contains(&choice.id))
            .count();
        if matched != scope.ids().len() {
            return Err(ErrorCode::AbilityScopeStale);
        }
        Ok(())
    }
}

impl FdaStore {
    fn with_mail_offer<T>(
        &mut self,
        deadline: Instant,
        project: impl FnOnce(&StoreDirectory, &SqliteReader, MailOffer<'_>) -> Result<T>,
    ) -> Result<T> {
        // Open only one store at a time. Every account in the first index
        // inventory can affect which choices are visible; recheck that
        // inventory in the snapshot used for the actual read.
        let urls = self.read(Token::Mail, deadline, |_, reader| mailbox_inventory(reader))?;
        let accounts = mail_accounts(&urls);
        let names = self.verified_account_names(&accounts, deadline);
        let choices = names.as_ref().map(mail_scope_choices).unwrap_or_default();
        let offer = MailOffer {
            urls,
            names: names.as_ref(),
            choices,
        };
        #[cfg(test)]
        if let Some(before_recheck) = self.before_mail_recheck.take() {
            before_recheck();
        }
        let prepared = self.read(Token::Mail, deadline, |root, reader| {
            offer.check_inventory(reader)?;
            project(root, reader, offer)
        })?;
        // The index is closed. Recheck all verified identities, not just the
        // offered choices: other accounts can affect which identities are visible.
        // Without an initial inventory, only the unavailable desk count can succeed.
        if let Some(expected) = names.as_ref() {
            if self.verified_account_names(&accounts, deadline).as_ref() != Some(expected) {
                return Err(ErrorCode::AbilityScopeStale);
            }
            #[cfg(test)]
            if let Some(after_recheck) = self.after_mail_identity_recheck.take() {
                after_recheck();
            }
        }
        Ok(prepared)
    }

    /// `None` for an unavailable or unreadable Accounts4 snapshot. An ID is
    /// included only when exactly one row matches and can identify the account.
    fn verified_account_names(
        &mut self,
        accounts: &BTreeSet<String>,
        deadline: Instant,
    ) -> Option<AccountNames> {
        if self.home.is_none() {
            self.home = StoreDirectory::home().ok();
        }
        let home = self.home.as_ref()?;
        let root = home.open_directory(Path::new(ACCOUNTS_DIR)).ok()?;
        let reader = SqlitePreflight::read(&root, Path::new(ACCOUNTS_DB))
            .ok()?
            .open_read_only(deadline)
            .ok()?;
        in_snapshot(&reader, || {
            if !manifest::recognizes_tables(&reader, manifest::ACCOUNTS).map_err(sql_error)? {
                return Err(FAILED);
            }
            let mut names = BTreeMap::new();
            for account in accounts {
                let mut rows = Vec::new();
                reader
                    .query(manifest::ACCOUNT_BY_IDENTIFIER, [account], |row| {
                        let identity = if borrowed_text(row, 0)? == Some(account.as_str()) {
                            manifest::account_name(
                                borrowed_text(row, 1)?,
                                borrowed_text(row, 2)?,
                                borrowed_text(row, 3)?,
                            )
                        } else {
                            None
                        };
                        rows.push(identity);
                        Ok(())
                    })
                    .map_err(sql_error)?;
                if rows.len() == 1 {
                    if let Some(identity) = rows.pop().flatten() {
                        names.insert(account.clone(), identity);
                    }
                }
            }
            Ok(names)
        })
        .ok()
    }
}

/// Every readable mailbox of the verified accounts, including mailboxes
/// added since the pick.
fn mailbox_page(
    args: &ValidatedArgs,
    scope: &BoundScope,
    names: &AccountNames,
    urls: Vec<String>,
) -> Result<Value> {
    let mut items = Vec::new();
    for url in urls {
        if !bound_mailbox(scope, &url) {
            continue;
        }
        let account = mailboxes::parse(&url).ok_or(FAILED)?.authority;
        let (label, _) = names.get(account).ok_or(FAILED)?;
        let title = manifest::mailbox_title(&url).ok_or(FAILED)?;
        items.push(TaggedItem::from_item(Item::Mailbox(Mailbox {
            id: url,
            title: Some(title),
            account: Some(label.clone()),
            truncated: Vec::new(),
        })));
    }
    let page = build_page(Token::Mail, "mailboxes.list", args, scope, items).map_err(|_| FAILED)?;
    serde_json::to_value(page).map_err(|_| FAILED)
}

const ACCOUNTS_DIR: &str = "Library/Accounts";
const ACCOUNTS_DB: &str = "Accounts4.sqlite";

struct Chat {
    rowid: i64,
    id: String,
    title: Option<String>,
    /// Display copies of the members' handles, cut to the free-text cap.
    participants: Vec<String>,
    /// The members' full handle ids, which alone decide whether picked people
    /// cover the chat.
    members: Vec<String>,
    /// False when a membership row names no readable handle id: a missing,
    /// NULL, non-text, blank or overlong one. Such a chat's members are
    /// unknown, so picked people never cover it.
    complete: bool,
    last_message_ms: Option<i64>,
    truncated: Vec<String>,
}

impl Chat {
    fn item(self) -> Item {
        Item::Conversation(Conversation {
            id: self.id,
            title: self.title,
            participants: self.participants,
            last_message_ms: self.last_message_ms,
            truncated: self.truncated,
        })
    }

    /// The pick covering this chat, if any; see `Rule::covering`.
    fn covering(&self, rule: &Rule) -> Option<String> {
        if !self.complete && !matches!(rule, Rule::All) {
            return None;
        }
        rule.covering(&self.members)
    }
}

/// The most rows one Messages or Contacts listing reads before refusing the
/// request rather than answering from part of the store.
const MAX_LISTED_ROWS: usize = 200_000;

fn row_limit() -> i64 {
    i64::try_from(MAX_LISTED_ROWS + 1).expect("the row cap fits SQLite's LIMIT")
}

/// One chat by guid, or every chat when `id` is `None`.
fn chats(reader: &SqliteReader, id: Option<&str>) -> Result<Vec<Chat>> {
    let mut chats: Vec<Chat> = Vec::new();
    let mut rows = 0;
    let mut visit = |row: &cerebellum_macos::ability_store::SqliteRow<'_>| -> SqliteResult<()> {
        rows += 1;
        let rowid = row.get(0)?;
        if chats.last().is_none_or(|chat| chat.rowid != rowid) {
            let mut truncated = Vec::new();
            chats.push(Chat {
                rowid,
                id: bounded_id(row, 1)?,
                title: marked_text(row, 2, FREE_TEXT_BYTES, "title", &mut truncated)?
                    .filter(|name| !name.is_empty()),
                participants: Vec::new(),
                members: Vec::new(),
                complete: true,
                last_message_ms: row
                    .get::<_, Option<i64>>(4)?
                    .and_then(manifest::chat_date_ms),
                truncated,
            });
        }
        let chat = chats.last_mut().expect("pushed above");
        let membership = row.get::<_, bool>(5)?;
        match row.get_ref(3)?.as_str().ok() {
            Some(handle) => {
                let display = caps::string_prefix(handle, FREE_TEXT_BYTES);
                mark_cut(
                    &mut chat.truncated,
                    "participants",
                    display.len() != handle.len(),
                );
                chat.participants.push(display.to_owned());
                if handle.len() > MAX_ID_BYTES || handle.trim().is_empty() {
                    chat.complete = false;
                } else {
                    chat.members.push(handle.to_owned());
                }
            }
            None if membership => chat.complete = false,
            None => {}
        }
        Ok(())
    };
    match id {
        Some(id) => reader.query(manifest::CHAT_BY_GUID, (id, row_limit()), &mut visit),
        None => reader.query(manifest::CHAT_LIST, [row_limit()], &mut visit),
    }
    .map_err(sql_error)?;
    if rows > MAX_LISTED_ROWS {
        return Err(FAILED);
    }
    // A public id must name exactly one chat row, even if a duplicate row
    // would not be covered by the picks or would fall outside the page.
    let mut guids = HashSet::new();
    for chat in &mut chats {
        if !guids.insert(chat.id.as_str()) {
            return Err(FAILED);
        }
        chat.participants.sort_unstable();
        chat.participants.dedup();
        chat.members.sort_unstable();
        chat.members.dedup();
    }
    Ok(chats)
}

/// Every chat participant handle with its latest activity.
fn participants(reader: &SqliteReader) -> Result<Vec<Participant>> {
    let mut participants = Vec::new();
    reader
        .query(manifest::CHAT_PARTICIPANTS, [row_limit()], |row| {
            // A handle longer than an id can't be offered; skip it rather
            // than offer a prefix that names a different handle.
            if let Some(handle) = borrowed_text(row, 0)?.filter(|h| h.len() <= MAX_ID_BYTES) {
                participants.push(Participant {
                    handle: handle.to_owned(),
                    last_date: row.get(1)?,
                });
            }
            Ok(())
        })
        .map_err(sql_error)?;
    if participants.len() > MAX_LISTED_ROWS {
        return Err(FAILED);
    }
    Ok(participants)
}

fn mailboxes(reader: &SqliteReader, id: Option<&str>) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    let mut visit = |row: &cerebellum_macos::ability_store::SqliteRow<'_>| {
        ids.push(bounded_id(row, 0)?);
        Ok(())
    };
    match id {
        Some(id) => reader.query(manifest::MAILBOX_BY_URL, [id], &mut visit),
        None => reader.query(manifest::MAILBOX_CHOICES, [], &mut visit),
    }
    .map_err(sql_error)?;
    Ok(ids)
}

fn mailbox_inventory(reader: &SqliteReader) -> Result<Vec<String>> {
    let mut urls = mailboxes(reader, None)?;
    urls.sort_unstable();
    Ok(urls)
}

/// The chats the bound picks cover, each tagged with the pick that covers it.
fn conversation_page(
    reader: &SqliteReader,
    args: &ValidatedArgs,
    scope: &BoundScope,
    rule: &Rule,
) -> Result<Value> {
    let mut covering = HashMap::new();
    let mut items = Vec::new();
    for mut chat in chats(reader, None)? {
        let Some(id) = chat.covering(rule) else {
            continue;
        };
        if let Some(visible) = visible_messages(reader, chat.rowid, rule)? {
            // The latest message must not reveal when a hidden sender wrote.
            let mut last = None;
            reader
                .query(
                    &manifest::chat_last_visible_date(&visible),
                    [chat.rowid],
                    |row| {
                        last = row.get::<_, Option<i64>>(0)?;
                        Ok(())
                    },
                )
                .map_err(sql_error)?;
            chat.last_message_ms = last.and_then(manifest::chat_date_ms);
        }
        covering.insert(chat.id.clone(), id.clone());
        items.push(TaggedItem::new(chat.item(), [id]));
    }
    let page = build_page(Token::Messages, "conversations.list", args, scope, items)
        .map_err(|_| FAILED)?;
    covering_page_value(scope, page, |item| covering.get(item.id()).cloned()).map_err(|_| FAILED)
}

/// The most distinct senders one chat may have before a read under picked
/// people is refused.
const MAX_CHAT_SENDERS: usize = 1_000;

/// Under picked people, the condition that shows only the person's own
/// messages and messages from a picked sender. A covered chat's current
/// members are all picked, but someone who has left it is no longer a member
/// and may not be picked: their messages, like those with no known sender,
/// stay hidden. `None` under "All chats".
fn visible_messages(reader: &SqliteReader, chat_rowid: i64, rule: &Rule) -> Result<Option<String>> {
    if matches!(rule, Rule::All) {
        return Ok(None);
    }
    let limit = i64::try_from(MAX_CHAT_SENDERS + 1).expect("the sender cap fits SQLite's LIMIT");
    let mut rows = 0;
    let mut picked = Vec::new();
    reader
        .query(manifest::CHAT_SENDERS, (chat_rowid, limit), |row| {
            rows += 1;
            let sender = row.get_ref(0)?.as_i64().ok();
            let handle = row
                .get_ref(1)?
                .as_str()
                .ok()
                .filter(|h| !h.trim().is_empty());
            if let (Some(sender), Some(handle)) = (sender, handle) {
                if rule.covering_handle(handle).is_some() {
                    picked.push(sender);
                }
            }
            Ok(())
        })
        .map_err(sql_error)?;
    if rows > MAX_CHAT_SENDERS {
        return Err(FAILED);
    }
    Ok(Some(manifest::visible_condition(Some(&picked))))
}

/// A chat outside the bound picks reads as an unknown one.
fn chat_message_page(
    reader: &SqliteReader,
    args: &ValidatedArgs,
    scope: &BoundScope,
    rule: &Rule,
) -> Result<Value> {
    let id = args.as_json()["conversation"].as_str().ok_or(FAILED)?;
    let mut found = chats(reader, Some(id))?;
    let chat = match found.len() {
        0 => return Err(NOT_FOUND),
        1 => found.pop().ok_or(FAILED)?,
        _ => return Err(FAILED),
    };
    let covering = chat.covering(rule).ok_or(NOT_FOUND)?;
    let visible = visible_messages(reader, chat.rowid, rule)?.unwrap_or_default();
    message_page(reader, args, scope, Some((chat.rowid, &covering, &visible)))
}

fn only_bound<T>(mut rows: Vec<T>) -> Result<T> {
    match rows.len() {
        0 => Err(ErrorCode::AbilityScopeStale),
        1 => rows.pop().ok_or(FAILED),
        _ => Err(FAILED),
    }
}

/// A Mail mailbox named by a call: readable, in a bound account, and still
/// in the index. Junk, spam and trash are refused like a foreign mailbox.
fn check_mailbox(reader: &SqliteReader, scope: &BoundScope, mailbox: &str) -> Result<()> {
    if !bound_mailbox(scope, mailbox) {
        return Err(FAILED);
    }
    only_bound(mailboxes(reader, Some(mailbox))?).map(drop)
}

#[cfg(feature = "desk-probe")]
fn mail_index_count(reader: &SqliteReader, scope: &BoundScope, mailbox: &str) -> Result<Value> {
    check_mailbox(reader, scope, mailbox).map_err(|_| FAILED)?;
    let mut count = None;
    // Count all matching message rows in the local index, including deleted rows.
    reader
        .query(
            "SELECT count(*) FROM main.messages m JOIN main.mailboxes b ON b.ROWID = m.mailbox
         WHERE b.url = ?1 COLLATE BINARY",
            [mailbox],
            |row| {
                count = Some(row.get::<_, u64>(0)?);
                Ok(())
            },
        )
        .map_err(sql_error)?;
    Ok(serde_json::json!({"count": count.ok_or(FAILED)?}))
}

/// One page of a chat's or mailbox's messages. A Messages chat has already
/// been checked against the picks: `chat` holds its row id, the pick that
/// covers it and the condition from `visible_messages` (empty under "All chats").
fn message_page(
    reader: &SqliteReader,
    args: &ValidatedArgs,
    scope: &BoundScope,
    chat: Option<(i64, &str, &str)>,
) -> Result<Value> {
    const OP: &str = "messages.list";
    let covering = chat.map(|(_, covering, _)| covering);
    let token = scope.token();
    let id = args.as_json()[token.info().scope_key]
        .as_str()
        .ok_or(FAILED)?;
    match (token, chat) {
        (Token::Mail, None) => check_mailbox(reader, scope, id)?,
        (Token::Messages, Some(_)) => (),
        _ => return Err(FAILED),
    }
    let limit = args.limit().ok_or(FAILED)?;
    let since = args.as_json().get("since_ms").and_then(Value::as_i64);
    let (resumes, after_ms, after_id) = match resume_after(token, OP, args, scope) {
        Ok(Some((time_ms, id))) => (1, time_ms, Some(id)),
        Ok(None) => (0, None, None),
        Err(_) => return Err(FAILED),
    };
    let fetch = i64::try_from(limit + 1).map_err(|_| FAILED)?;
    let mut items = Vec::new();
    match token {
        Token::Messages => {
            let (rowid, _, visible) = chat.ok_or(FAILED)?;
            reader.query(
                &manifest::messages_page_in_chat(visible),
                (rowid, since, resumes, after_ms, after_id.as_deref(), fetch),
                |row| {
                    items.push(Item::Message(chat_message(row)?));
                    Ok(())
                },
            )
        }
        Token::Mail => {
            let mut summaries: Vec<MailSummary> = Vec::new();
            let recipients = i64::try_from(cerebellum_ability::caps::ADDRESS_ENTRIES + 1)
                .expect("the recipient cap fits SQLite's LIMIT");
            let read = reader.query(
                manifest::MAIL_PAGE_IN_MAILBOX,
                (
                    id,
                    since,
                    resumes,
                    after_ms,
                    after_id.as_deref(),
                    fetch,
                    recipients,
                ),
                |row| {
                    let rowid: i64 = row.get(0)?;
                    let id = rowid.to_string();
                    if summaries.last().is_none_or(|last| last.id != id) {
                        summaries.push(mail_summary_fields(row, rowid)?);
                    }
                    let summary = summaries.last_mut().expect("pushed above");
                    add_recipient(summary, row, 8, 9, 10)
                },
            );
            items.extend(summaries.into_iter().map(Item::MailSummary));
            read
        }
        _ => return Err(FAILED),
    }
    .map_err(sql_error)?;
    let fetched = items.len();
    let page = build_page(
        token,
        OP,
        args,
        scope,
        items.into_iter().map(|item| match covering {
            Some(covering) => TaggedItem::new(item, [covering.to_owned()]),
            None => TaggedItem::from_item(item),
        }),
    )
    .map_err(|_| FAILED)?;
    // The query applies every predicate build_page applies, so build_page
    // drops nothing. If it ever did, a full fetch ending without a cursor
    // would quietly stop the list early; refuse that page instead.
    if fetched > limit && page.next_cursor.is_none() {
        return Err(FAILED);
    }
    match covering {
        Some(covering) => {
            covering_page_value(scope, page, |_| Some(covering.to_owned())).map_err(|_| FAILED)
        }
        None => serde_json::to_value(page).map_err(|_| FAILED),
    }
}

fn borrowed_text<'a>(row: &'a SqliteRow<'_>, index: usize) -> SqliteResult<Option<&'a str>> {
    let value = row.get_ref(index)?;
    value.as_str_or_null().map_err(|error| {
        SqliteError::FromSqlConversionFailure(index, value.data_type(), Box::new(error))
    })
}

fn bounded_text(
    row: &SqliteRow<'_>,
    index: usize,
    cap: usize,
) -> SqliteResult<(Option<String>, bool)> {
    let Some(text) = borrowed_text(row, index)? else {
        return Ok((None, false));
    };
    let prefix = caps::string_prefix(text, cap);
    Ok((Some(prefix.to_owned()), prefix.len() != text.len()))
}

fn bounded_id(row: &SqliteRow<'_>, index: usize) -> SqliteResult<String> {
    // IDs must match scope and cursor keys byte for byte, never a prefix.
    borrowed_text(row, index)?
        .filter(|text| text.len() <= MAX_ID_BYTES)
        .map(str::to_owned)
        .ok_or(SqliteError::InvalidQuery)
}

fn mark_cut(truncated: &mut Vec<String>, field: &str, cut: bool) {
    if cut && !truncated.iter().any(|name| name == field) {
        truncated.push(field.to_owned());
    }
}

fn marked_text(
    row: &SqliteRow<'_>,
    index: usize,
    cap: usize,
    field: &str,
    truncated: &mut Vec<String>,
) -> SqliteResult<Option<String>> {
    let (text, cut) = bounded_text(row, index, cap)?;
    mark_cut(truncated, field, cut);
    Ok(text)
}

fn chat_message(row: &SqliteRow<'_>) -> SqliteResult<Message> {
    let (text, cut) = bounded_text(row, 4, FREE_TEXT_BYTES)?;
    let (text, text_state, mut truncated) = if text.is_some() {
        let mut truncated = Vec::new();
        mark_cut(&mut truncated, "text", cut);
        (text, TextState::Ok, truncated)
    } else {
        match row.get_ref(5)?.as_blob_or_null() {
            Ok(Some(body)) => {
                let DecodedText {
                    text,
                    text_state,
                    truncated,
                } = decode_attributed_body(body);
                (text, text_state, truncated)
            }
            Ok(None) => (None, TextState::Absent, Vec::new()),
            Err(_) => (None, TextState::Undecodable, Vec::new()),
        }
    };
    let from_me = row.get(2)?;
    let (sender, cut) = bounded_text(row, 3, ENTRY_BYTES)?;
    mark_cut(&mut truncated, "sender", cut && from_me != Some(true));
    Ok(Message {
        id: bounded_id(row, 0)?,
        conversation: bounded_id(row, 6)?,
        sent_ms: row
            .get::<_, Option<i64>>(1)?
            .and_then(manifest::chat_date_ms),
        from_me,
        sender,
        text,
        text_state,
        truncated,
    })
}

fn mail_summary(reader: &SqliteReader, row: &SqliteRow<'_>) -> SqliteResult<(i64, MailSummary)> {
    let rowid: i64 = row.get(0)?;
    let mut summary = mail_summary_fields(row, rowid)?;
    reader.query(manifest::MAIL_RECIPIENTS, [rowid], |row| {
        add_recipient(&mut summary, row, 0, 1, 2)
    })?;
    Ok((rowid, summary))
}

/// The summary columns shared by the get and page queries, without recipients.
fn mail_summary_fields(row: &SqliteRow<'_>, rowid: i64) -> SqliteResult<MailSummary> {
    let mut truncated = Vec::new();
    let (from, cut) = address(row, 3, 4)?;
    mark_cut(&mut truncated, "from", cut);
    Ok(MailSummary {
        id: rowid.to_string(),
        mailbox: bounded_id(row, 1)?,
        date_ms: row
            .get::<_, Option<i64>>(2)?
            .and_then(manifest::mail_date_ms),
        from,
        to: Vec::new(),
        cc: Vec::new(),
        subject: marked_text(row, 5, FREE_TEXT_BYTES, "subject", &mut truncated)?,
        read: row.get(6)?,
        flagged: row.get(7)?,
        truncated,
    })
}

/// Recipient type 0 is To and 1 is Cc; a row without an address adds nothing.
fn add_recipient(
    summary: &mut MailSummary,
    row: &SqliteRow<'_>,
    kind: usize,
    addr: usize,
    name: usize,
) -> SqliteResult<()> {
    let (address, cut) = address(row, addr, name)?;
    if let Some(address) = address {
        let (recipients, field) = match row.get::<_, Option<i64>>(kind)? {
            Some(0) => (&mut summary.to, "to"),
            Some(1) => (&mut summary.cc, "cc"),
            _ => return Ok(()),
        };
        recipients.push(address);
        mark_cut(&mut summary.truncated, field, cut);
    }
    Ok(())
}

fn address(row: &SqliteRow<'_>, addr: usize, name: usize) -> SqliteResult<(Option<Address>, bool)> {
    let (address, addr_cut) = bounded_text(row, addr, ENTRY_BYTES)?;
    let Some(address) = address else {
        return Ok((None, false));
    };
    let (name, name_cut) = bounded_text(row, name, ENTRY_BYTES)?;
    Ok((Some(Address { name, address }), addr_cut || name_cut))
}

fn mail_get(
    root: &StoreDirectory,
    reader: &SqliteReader,
    args: &ValidatedArgs,
    scope: &BoundScope,
) -> Result<Value> {
    let id = args.as_json()["id"].as_str().ok_or(FAILED)?;
    let rowid: i64 = id.parse().map_err(|_| NOT_FOUND)?;
    if rowid.to_string() != id {
        return Err(NOT_FOUND);
    }
    // A message outside the bound accounts, or in a junk, spam or trash
    // mailbox, is reported exactly like a missing one, and nothing more of
    // its row (recipients, body) is read.
    let mut rows = Vec::new();
    reader
        .query(manifest::MAIL_BY_ID, [rowid], |row| {
            if borrowed_text(row, 1)?.is_some_and(|mailbox| bound_mailbox(scope, mailbox)) {
                rows.push(mail_summary(reader, row)?);
            }
            Ok(())
        })
        .map_err(sql_error)?;
    let (rowid, summary) = match rows.len() {
        0 => return Err(NOT_FOUND),
        1 => rows.pop().ok_or(FAILED)?,
        _ => return Err(FAILED),
    };
    if !bound_mailbox(scope, &summary.mailbox) {
        return Err(NOT_FOUND);
    }
    let (body, body_state, mut truncated) = mail_body(root, &summary.mailbox, rowid);
    truncated.extend(summary.truncated);
    let mut item = Item::MailMessage(MailMessage {
        id: summary.id,
        mailbox: summary.mailbox,
        date_ms: summary.date_ms,
        from: summary.from,
        to: summary.to,
        cc: summary.cc,
        subject: summary.subject,
        read: summary.read,
        flagged: summary.flagged,
        body,
        body_state,
        truncated,
    });
    item.normalize().map_err(|_| FAILED)?;
    serde_json::to_value(item)
        .map(|item| serde_json::json!({"item":item}))
        .map_err(|_| FAILED)
}

fn mail_body(
    root: &StoreDirectory,
    mailbox: &str,
    rowid: i64,
) -> (Option<String>, BodyState, Vec<String>) {
    match load_mail_body(root, mailbox, rowid) {
        Ok(Some(message)) => (
            message.body,
            message.body_state,
            message
                .truncated
                .into_iter()
                .filter(|name| name == "body")
                .collect(),
        ),
        Ok(None) => (None, BodyState::NotDownloaded, Vec::new()),
        Err(()) => (None, BodyState::Undecodable, Vec::new()),
    }
}

fn load_mail_body(
    root: &StoreDirectory,
    mailbox: &str,
    rowid: i64,
) -> std::result::Result<Option<cerebellum_ability::mime::Message>, ()> {
    let location = manifest::EmlxLocation::from_row(mailbox, rowid).ok_or(())?;
    let mailbox = match root.open_directory(&location.mailbox_dir) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    // Enumerate only the exact mailbox, once. Probe only the row's full file
    // in each UUID store; partial files cannot supply a downloaded body.
    const MAX_STORES: usize = 128;
    let entries = mailbox.entries().map_err(|_| ())?;
    let paths = entries.iter().filter_map(|name| {
        location
            .files_in_store(name.to_str()?)
            .map(|(full, _)| full)
    });
    let mut body = None;
    for (count, full) in paths.enumerate() {
        if count == MAX_STORES {
            return Err(());
        }
        let relative = full.strip_prefix(&location.mailbox_dir).map_err(|_| ())?;
        match mailbox.open_file(relative) {
            Ok(file) if body.is_none() => body = Some(file),
            Ok(_) => return Err(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(()),
        }
    }
    let Some(body) = body else { return Ok(None) };
    let mut bytes = Vec::new();
    body.take(emlx::MAX_EMLX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    emlx::parse(&bytes).map(Some).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_ability::helper_server::{Server, SystemClock, UnixTransport};
    use cerebellum_macos::ability_store::{SqliteOpenResult, SqliteOpenTest, SqliteVnodeOpen};
    use rusqlite::Connection;
    use serde_json::json;
    use std::{
        cell::{Cell, RefCell},
        collections::BTreeMap,
        fs,
        io::{BufRead, BufReader, Read, Write},
        os::unix::{
            fs::{symlink, MetadataExt},
            net::UnixStream,
        },
        path::PathBuf,
        process::{Child, ChildStdout, Command, Stdio},
        rc::Rc,
        sync::{Mutex, MutexGuard},
        thread::{self, JoinHandle},
        time::Duration,
    };

    // SQLite's virtual filesystem checks descriptors across the process. Do
    // not let a second fixture open files while a request is taking a reading.
    static FIXTURES: Mutex<()> = Mutex::new(());
    const CHAT_DB: &str = "Library/Messages/chat.db";
    const MAIL_DB: &str = "Library/Mail/V10/MailData/Envelope Index";
    const ACCOUNTS4: &str = "Library/Accounts/Accounts4.sqlite";

    #[test]
    fn message_and_mail_projection_copy_only_bounded_text_prefixes() {
        let fixture = Fixture::new();
        drop(fixture.database(CHAT_DB, Token::Messages));
        let root = StoreDirectory::fixture_home(&fixture.home).unwrap();
        let reader = SqlitePreflight::read(&root, Path::new(CHAT_DB))
            .unwrap()
            .open_read_only(Instant::now() + Duration::from_secs(10))
            .unwrap();
        let text = "\n".repeat(FREE_TEXT_BYTES);
        let address = "é".repeat(ENTRY_BYTES);
        reader
            .query(
                "SELECT 'id', NULL, 0, ?1, ?2, NULL, 'chat'",
                (&address, &text),
                |row| {
                    let message = chat_message(row)?;
                    assert_eq!(message.text, Some("\n".repeat(FREE_TEXT_BYTES / 2)));
                    assert_eq!(message.sender, Some("é".repeat(ENTRY_BYTES / 2)));
                    assert_eq!(message.truncated, ["text", "sender"]);
                    Ok(())
                },
            )
            .unwrap();
        reader
            .query(
                "SELECT 1, 'mailbox', NULL, ?1, NULL, ?2, 0, 0",
                (&address, &text),
                |row| {
                    let mail = mail_summary_fields(row, 1)?;
                    assert_eq!(mail.subject, Some("\n".repeat(FREE_TEXT_BYTES / 2)));
                    assert_eq!(mail.from.unwrap().address, "é".repeat(ENTRY_BYTES / 2));
                    assert_eq!(mail.truncated, ["from", "subject"]);
                    Ok(())
                },
            )
            .unwrap();
    }

    struct Fixture {
        home: PathBuf,
        _lock: MutexGuard<'static, ()>,
    }

    impl Fixture {
        fn new() -> Self {
            let lock = FIXTURES.lock().unwrap_or_else(|e| e.into_inner());
            cerebellum_macos::ability_store::initialize_fda_sqlite();
            let home = PathBuf::from(format!(
                "/tmp/cerebellum-ability-fda-{}",
                std::process::id()
            ));
            fs::create_dir(&home).unwrap();
            Self { home, _lock: lock }
        }

        fn database(&self, relative: &str, token: Token) -> Connection {
            self.database_with_encoding(relative, token, "UTF-8")
        }

        fn database_with_encoding(
            &self,
            relative: &str,
            token: Token,
            encoding: &str,
        ) -> Connection {
            let file = self.home.join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let db = Connection::open(file).unwrap();
            db.pragma_update(None, "encoding", encoding).unwrap();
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

        /// A synthetic Accounts4 store with the declared `ZACCOUNT` columns,
        /// `Z_PK` as Core Data declares it.
        fn accounts(&self) -> Connection {
            let file = self.home.join(ACCOUNTS4);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let db = Connection::open(file).unwrap();
            for table in manifest::ACCOUNTS {
                let columns = table
                    .columns
                    .iter()
                    .map(|column| match *column {
                        "Z_PK" => "Z_PK INTEGER PRIMARY KEY",
                        other => other,
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                db.execute_batch(&format!("CREATE TABLE {} ({columns});", table.name))
                    .unwrap();
            }
            db
        }

        fn store(&self) -> FdaStore {
            FdaStore {
                home: Some(StoreDirectory::fixture_home(&self.home).unwrap()),
                ..FdaStore::default()
            }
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
                        ..FdaStore::default()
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

        fn call(&mut self, token: Token, op: &str, args: Value, scope: Value) -> Value {
            self.request(json!({"method":"call","token":token,"op":op,"args":args,"scope":scope}))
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

    fn host_result(
        helper: &mut Session,
        token: Token,
        op: &str,
        args: Value,
        scope: Value,
    ) -> Value {
        let reply = helper.call(token, op, args.clone(), scope.clone());
        assert_eq!(reply["type"], "result");
        let args = validate_args(token, op, &args).unwrap();
        let scope = validate_scope(token, &scope).unwrap();
        cerebellum_ability::page::validate_result(token, op, &args, &scope, reply["value"].clone())
            .unwrap_or_else(|error| panic!("host refused {token:?} {op}: {error}"))
    }

    #[test]
    fn desk_mail_index_count_is_feature_gated_and_limited_to_one_readable_mailbox() {
        let fx = Fixture::new();
        register_mail_accounts(&fx);
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch(&format!(
            "INSERT INTO mailboxes VALUES (1, 'imap://{WORK}/Inbox'), (2, 'imap://{WORK}/Other'),
                (3, 'imap://{WORK}/Junk'), (4, 'imap://{GMAIL}/Inbox');
             INSERT INTO messages VALUES (1, 1, 0, NULL, NULL, 0, 0, 0),
                (2, 1, 0, NULL, NULL, 0, 0, 1), (3, 2, 0, NULL, NULL, 0, 0, 0),
                (4, 3, 0, NULL, NULL, 0, 0, 0), (5, 4, 0, NULL, NULL, 0, 0, 0);",
        ))
            .unwrap();
        let mut helper = fx.start();
        let scope = json!({"mailbox":[work_pick()]});
        let inbox = json!({"mailbox":format!("imap://{WORK}/Inbox")});
        let reply = helper.call(
            Token::Mail,
            "desk.mailbox_counts",
            inbox.clone(),
            scope.clone(),
        );
        if cfg!(feature = "desk-probe") {
            assert_eq!(reply, json!({"type":"result", "value":{"count":2}}));
        } else {
            assert_eq!(reply, failure());
        }
        for (args, scope) in [
            (json!({}), scope.clone()),
            (
                json!({"mailbox":format!("imap://{WORK}/Inbox"),"extra":true}),
                scope.clone(),
            ),
            (
                json!({"mailbox":format!("imap://{WORK}/Junk")}),
                scope.clone(),
            ),
            (
                json!({"mailbox":format!("imap://{GMAIL}/Inbox")}),
                scope.clone(),
            ),
            (
                json!({"mailbox":format!("imap://{WORK}/Missing")}),
                scope.clone(),
            ),
            (inbox.clone(), json!({"mailbox":[work_pick(),gmail_pick()]})),
        ] {
            assert_eq!(
                helper.call(Token::Mail, "desk.mailbox_counts", args.clone(), scope),
                failure(),
                "{args}"
            );
        }
        helper.close();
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
            "args":{},"scope":{"mailbox":["fixture"]}})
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
            "INSERT INTO chat VALUES (1, 'chat-fixture', 'Fixture Chat', 'fallback', 'SMS');
             INSERT INTO message VALUES (1, 'rollback', 0, 0, NULL, 'still readable', NULL);
             INSERT INTO chat_message_join VALUES (1, 1);",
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
            helper.call(
                Token::Mail,
                "messages.list",
                json!({"mailbox":"imap://fixture/INBOX"}),
                json!({"mailbox":["fixture"]})
            ),
            failure()
        );
        assert_eq!(
            helper.call(
                Token::Messages,
                "messages.list",
                json!({"conversation":"chat-fixture"}),
                json!({"conversation":["all"]})
            ),
            json!({"type":"result","value":{"items":[
                {"id":"rollback","conversation":"chat-fixture","sent_ms":null,"from_me":false,
                 "sender":null,"text":"still readable","text_state":"ok","truncated":[],"scope":"all"}
            ]}})
        );
        assert_eq!(
            helper
                .request(json!({"method":"choices","token":Token::Messages,"key":"conversation"})),
            json!({"type":"result","value":{"choices":[{"id":"all","label":"All chats"}]}})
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
            "args":{},"scope":{"conversation":["all"]}});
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
        register_mail_accounts(&fx);
        let db = fx.database(MAIL_DB, Token::Mail);
        db.execute_batch(&format!(
            "INSERT INTO mailboxes VALUES (1, 'imap://{WORK}/INBOX'), (2, 'imap://{GMAIL}/INBOX')",
        ))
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
            json!([{"id":work_pick(),"label":"Work","detail":"work@example.test"}])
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

    /// The mail page query selects recipients by ROWID, so a recipients table
    /// whose ROWID is missing or may repeat is not recognized.
    #[test]
    fn recipients_without_a_unique_rowid_are_not_recognized() {
        for (recipients, expected) in [
            (
                "CREATE TABLE recipients (message, address, type, position,
                    PRIMARY KEY (message, address, type, position)) WITHOUT /* option */ ROWID",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (message, address, type, position,
                    PRIMARY KEY (message, address, type, position)) WITHOUT ROWID",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (ROWID, message, address, type, position)",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (ROWID INTEGER GENERATED ALWAYS AS (1),
                    message, address, type, position)",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (ROWID TEXT PRIMARY KEY, message, address, type, position)",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (ROWID INT PRIMARY KEY, message, address, type, position)",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY DESC,
                    message, address, type, position)",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY,
                    message, address, type, position) WITHOUT ROWID",
                "format_unrecognized",
            ),
            (
                "CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY, message, address, type, position)",
                "granted",
            ),
            (
                "CREATE TABLE recipients (message, address, type, position)",
                "granted",
            ),
        ] {
            let fx = Fixture::new();
            fx.database(MAIL_DB, Token::Mail)
                .execute_batch(&format!("DROP TABLE recipients; {recipients};"))
                .unwrap();
            let mut helper = fx.start();
            assert_eq!(
                helper.status(&[Token::Mail]),
                status(&[(Token::Mail, expected)]),
                "{recipients}"
            );
            helper.close();
        }
    }

    /// The mail page joins sender and recipient addresses by ROWID. Three
    /// addresses sharing one ROWID would repeat each joined message row, so
    /// that store is not recognized.
    #[test]
    fn mail_with_duplicate_address_rowids_is_not_recognized() {
        let fx = Fixture::new();
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch(
                "DROP TABLE addresses;
                 CREATE TABLE addresses (ROWID INTEGER, address, comment);
                 INSERT INTO addresses VALUES
                     (1, 'one@example.test', NULL), (1, 'two@example.test', NULL),
                     (1, 'three@example.test', NULL);",
            )
            .unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Mail]),
            status(&[(Token::Mail, "format_unrecognized")])
        );
        helper.close();
    }

    /// Every table that a query joins by ROWID must have the implicit rowid or
    /// a true alias of it. A plain column named ROWID can repeat or be NULL.
    #[test]
    fn rowid_joined_tables_without_a_rowid_alias_are_not_recognized() {
        let mut checked = Vec::new();
        for (relative, token) in [(MAIL_DB, Token::Mail), (CHAT_DB, Token::Messages)] {
            for table in manifest::tables(token).unwrap() {
                if !table.columns.contains(&"ROWID") {
                    continue;
                }
                let columns = table
                    .columns
                    .iter()
                    .map(|column| match *column {
                        "ROWID" => "ROWID INTEGER",
                        other => other,
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let fx = Fixture::new();
                fx.database(relative, token)
                    .execute_batch(&format!(
                        "DROP TABLE {0}; CREATE TABLE {0} ({columns});",
                        table.name
                    ))
                    .unwrap();
                let mut helper = fx.start();
                assert_eq!(
                    helper.status(&[token]),
                    status(&[(token, "format_unrecognized")]),
                    "{}",
                    table.name
                );
                helper.close();
                checked.push(table.name);
            }
        }
        assert_eq!(
            checked,
            [
                "mailboxes",
                "messages",
                "addresses",
                "subjects",
                "chat",
                "handle",
                "message"
            ]
        );
    }

    #[test]
    fn choices_never_use_message_text_and_mail_list_carries_the_same_title_and_account() {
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
        register_mail_accounts(&fx);
        let inbox = format!("imap://{WORK}/INBOX");
        let saved = format!("imap://{WORK}/Saved%20Mail/%E2%9C%93");
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch(&format!(
                "INSERT INTO mailboxes VALUES
                 (1, '{inbox}'), (2, '{saved}');
             INSERT INTO subjects VALUES (1, 'not a label either');",
            ))
            .unwrap();
        let mut helper = fx.start();
        // Without Contacts, each participant is a person of its own.
        assert_eq!(
            helper
                .request(json!({"method":"choices","token":Token::Messages,"key":"conversation"})),
            json!({"type":"result","value":{"choices":[
                {"id":"all","label":"All chats"},
                {"id":"h:Alpha","label":"Alpha"},
                {"id":"h:Zulu","label":"Zulu"}
            ]}})
        );
        assert_eq!(
            helper.request(json!({"method":"choices","token":Token::Mail,"key":"mailbox"})),
            mail_choices_reply(json!([
                {"id":work_pick(),"label":"Work","detail":"work@example.test"}
            ]))
        );
        assert_eq!(
            helper.request(
                json!({"method":"call","token":Token::Mail,"op":"mailboxes.list",
             "args":{},"scope":{"mailbox":[work_pick()]}})
            ),
            json!({"type":"result","value":{"items":[
                {"id":inbox,"title":"INBOX","account":"Work","truncated":[]},
                {"id":saved,"title":"Saved Mail/✓","account":"Work","truncated":[]}
            ]}})
        );
        assert_eq!(
            helper.request(
                json!({"method":"call","token":Token::Messages,"op":"conversations.list",
            "args":{},"scope":{"conversation":["h:Zulu"]}})
            ),
            json!({"type":"result","value":{"items":[
                {"id":"a","title":"Named","participants":["Zulu"],"last_message_ms":978307201234_i64,"truncated":[],"scope":"h:Zulu"},
                {"id":"b","title":null,"participants":["Zulu"],"last_message_ms":null,"truncated":[],"scope":"h:Zulu"}
            ]}})
        );
        assert_eq!(
            helper.request(
                json!({"method":"call","token":Token::Mail,"op":"mailboxes.list",
             "args":{},"scope":{"mailbox":[work_pick(),"deleted"]}})
            ),
            json!({"type":"error","code":"ability_scope_stale"})
        );
        helper.close();
    }

    const WORK: &str = "11111111-AAAA-4AAA-8AAA-111111111111";
    const GMAIL: &str = "22222222-AAAA-4AAA-8AAA-222222222222";
    const REMOVED: &str = "33333333-AAAA-4AAA-8AAA-333333333333";
    const ON_MY_MAC: &str = "44444444-AAAA-4AAA-8AAA-444444444444";
    const ONLY_TRASH: &str = "55555555-AAAA-4AAA-8AAA-555555555555";

    fn pick(uuid: &str, name: &str, address: &str) -> String {
        MacMailPick::encode(uuid, name, address).unwrap()
    }

    fn work_pick() -> String {
        pick(WORK, "Work", "work@example.test")
    }

    fn gmail_pick() -> String {
        pick(GMAIL, "Google", "me@gmail.test")
    }

    fn register_mail_accounts(fx: &Fixture) {
        fx.accounts()
            .execute_batch(&format!(
                "INSERT INTO ZACCOUNT VALUES
                    (1, '{WORK}', 'Work', 'work@example.test', NULL),
                    (2, '{GMAIL}', 'Google', 'me@gmail.test', NULL);"
            ))
            .unwrap();
    }

    /// Mail's index with seven kinds of account: one named in Accounts4, one
    /// named only by its parent, one missing from Accounts4 (removed), On My
    /// Mac with and without an Accounts4 row, an old `user@host` URL (also
    /// without a row), and one with only a Deleted Items folder.
    fn named_accounts_fixture(fx: &Fixture) {
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch(&format!(
                "INSERT INTO mailboxes VALUES
                    (1, 'imap://{WORK}/INBOX'), (2, 'imap://{WORK}/Junk'),
                    (3, 'imap://{WORK}/Projects/2026'), (4, 'imap://{WORK}/Deleted%20Messages'),
                    (5, 'imap://{GMAIL}/INBOX'), (6, 'imap://{GMAIL}/%5BGmail%5D/Spam'),
                    (7, 'imap://{GMAIL}/%5BGmail%5D/Trash'), (8, 'imap://{REMOVED}/INBOX'),
                    (9, 'local://{ON_MY_MAC}/Saved'), (10, 'local://{ON_MY_MAC}/Trash'),
                    (11, 'imap://user%40example.test;AUTH=*@imap.example.test/INBOX'),
                     (12, 'imap://{ONLY_TRASH}/Deleted%20Items'), (14, 'local:///Archive');
                 INSERT INTO messages VALUES (1, 1, 1000, NULL, NULL, 0, 0, 0),
                    (2, 2, 2000, NULL, NULL, 0, 0, 0), (3, 4, 3000, NULL, NULL, 0, 0, 0),
                    (4, 6, 4000, NULL, NULL, 0, 0, 0), (5, 5, 5000, NULL, NULL, 0, 0, 0),
                    (7, 8, 7000, NULL, NULL, 0, 0, 0);"
            ))
            .unwrap();
        fx.accounts()
            .execute_batch(&format!(
                "INSERT INTO ZACCOUNT VALUES
                    (1, '{WORK}', 'Work', 'work@example.test', NULL),
                    (2, 'google-parent', 'Google', 'me@gmail.test', NULL),
                    (3, '{GMAIL}', NULL, 'me@gmail.test', 2),
                    (4, '{ON_MY_MAC}', 'Sur mon Mac', NULL, NULL),
                    (5, '{ONLY_TRASH}', 'Archive', 'me@corp.test', NULL);"
            ))
            .unwrap();
    }

    fn mail_choices(helper: &mut Session) -> Value {
        helper.request(json!({"method":"choices","token":Token::Mail,"key":"mailbox"}))
    }

    fn mail_choices_reply(choices: Value) -> Value {
        use cerebellum_ability::cursor::MailChoicesCursor;

        let expected: Vec<_> = choices
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| ScopeChoice {
                id: choice["id"].as_str().unwrap().into(),
                label: choice["label"].as_str().unwrap().into(),
                detail: choice["detail"].as_str().map(str::to_owned),
                account: choice["account"].as_str().map(str::to_owned),
                kind: None,
            })
            .collect();
        let key = Token::Mail.info().scope_key;
        let cursor = MailChoicesCursor::encode(
            key,
            MailChoicesCursor::revision_for(key, &expected),
            expected.last().map(|choice| choice.id.as_str()),
            true,
        )
        .unwrap();
        json!({"type":"result","value":{"choices":choices,"next_cursor":cursor}})
    }

    /// The desk-only report of which case decided the Mail choices; a plain
    /// failure in builds without the desk probe.
    fn desk_account_names(helper: &mut Session, expected: Value) {
        let reply = helper.call(Token::Mail, "desk.account_names", json!({}), json!({}));
        if cfg!(feature = "desk-probe") {
            assert_eq!(reply, json!({"type":"result","value":expected}));
        } else {
            assert_eq!(reply, failure());
        }
        assert_eq!(
            helper.call(
                Token::Mail,
                "desk.account_names",
                json!({"extra":1}),
                json!({})
            ),
            failure()
        );
    }

    #[test]
    fn mail_choices_are_accounts_named_from_accounts4_hiding_removed_ones() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let mut helper = fx.start();
        // Only verified IMAP accounts are offered. Accounts4 supplies their
        // names (which can come from the parent) and addresses.
        assert_eq!(
            mail_choices(&mut helper),
            mail_choices_reply(json!([
                {"id":work_pick(),"label":"Work","detail":"work@example.test"},
                {"id":gmail_pick(),"label":"Google","detail":"me@gmail.test"}
            ]))
        );
        desk_account_names(&mut helper, json!({"source":"accounts4","hidden":4}));
        // Nothing reaches a hidden account's mail without a pick naming it.
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                json!({"id":"7"}),
                json!({"mailbox":[work_pick(), gmail_pick()]})
            ),
            json!({"type":"error","code":"ability_item_not_found"})
        );
        helper.close();
    }

    #[test]
    fn removed_mail_account_stays_stale_after_accounts4_disappears() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        write_emlx(
            &fx.home.join(format!(
                "Library/Mail/V10/{WORK}/INBOX.mbox/55555555-A000-4000-B000-000000000001/Data/Messages/1.emlx"
            )),
            "Content-Type: text/plain\r\n\r\nSynthetic body for the removed account",
        );
        let mut helper = fx.start();
        let scope = json!({"mailbox":[work_pick()]});
        let inbox = format!("imap://{WORK}/INBOX");
        let reads = [
            ("messages.get", json!({"id":"1"})),
            ("messages.list", json!({"mailbox":inbox})),
            ("mailboxes.list", json!({})),
        ];
        let item = host_result(
            &mut helper,
            Token::Mail,
            reads[0].0,
            reads[0].1.clone(),
            scope.clone(),
        );
        assert_eq!(
            item["item"]["body"],
            "Synthetic body for the removed account"
        );
        for (op, args) in &reads[1..] {
            host_result(&mut helper, Token::Mail, op, args.clone(), scope.clone());
        }
        // The person removes the account from Mail. Mail keeps its index rows
        // and the message, but Accounts4 drops the account's row.
        Connection::open(fx.home.join(ACCOUNTS4))
            .unwrap()
            .execute("DELETE FROM ZACCOUNT WHERE ZIDENTIFIER = ?1", [WORK])
            .unwrap();
        for (op, args) in &reads {
            assert_eq!(
                helper.call(Token::Mail, op, args.clone(), scope.clone()),
                stale(),
                "{op}"
            );
        }
        let count = helper.call(
            Token::Mail,
            "desk.mailbox_counts",
            json!({"mailbox":inbox}),
            scope.clone(),
        );
        if cfg!(feature = "desk-probe") {
            assert_eq!(count, stale());
        } else {
            assert_eq!(count, failure());
        }
        // The stale index and the downloaded body are still present after
        // Accounts4 goes away. Losing the inventory cannot restore the pick.
        fs::remove_file(fx.home.join(ACCOUNTS4)).unwrap();
        // Check the direct ID first, while the message body is still on disk.
        for (op, args) in &reads {
            assert_eq!(
                helper.call(Token::Mail, op, args.clone(), scope.clone()),
                stale(),
                "{op}"
            );
        }
        assert_eq!(mail_choices(&mut helper), failure());
        helper.close();
    }

    fn no_mail_choices() -> Value {
        mail_choices_reply(json!([]))
    }

    #[test]
    fn mail_pick_rejects_a_renamed_account_or_changed_address_before_projecting_messages() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let db = Connection::open(fx.home.join(MAIL_DB)).unwrap();
        db.execute(
            "INSERT INTO messages VALUES (8, 1, 2000, NULL, NULL, 0, 0, 0)",
            [],
        )
        .unwrap();
        let accounts = Connection::open(fx.home.join(ACCOUNTS4)).unwrap();
        let mut helper = fx.start();
        let inbox = format!("imap://{WORK}/INBOX");
        let get = json!({"id":"1"});
        let mut id = mail_choices(&mut helper)["value"]["choices"][0]["id"].clone();
        assert_eq!(id, work_pick());
        // A UUID from an older grant is stale even when the account still
        // exists and has readable mail.
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                get.clone(),
                json!({"mailbox":[WORK]})
            ),
            stale()
        );

        for (name, address) in [
            ("Renamed Work", "work@example.test"),
            ("Renamed Work", "new@example.test"),
        ] {
            let scope = json!({"mailbox":[id]});
            let first = host_result(
                &mut helper,
                Token::Mail,
                "messages.list",
                json!({"mailbox":inbox,"limit":1}),
                scope.clone(),
            );
            assert_eq!(first["items"][0]["id"], "8");
            let cursor = first["next_cursor"].as_str().unwrap();
            let next = json!({"mailbox":inbox,"limit":1,"cursor":cursor});
            assert_eq!(
                host_result(
                    &mut helper,
                    Token::Mail,
                    "messages.list",
                    next.clone(),
                    scope.clone()
                )["items"][0]["id"],
                "1"
            );
            accounts.execute(
                "UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = ?1, ZUSERNAME = ?2 WHERE ZIDENTIFIER = ?3",
                (name, address, WORK),
            ).unwrap();
            // Both the direct ID and the next page would hit this malformed
            // summary if they projected a message before checking the pick.
            db.execute(
                "UPDATE messages SET read = 'not a flag' WHERE ROWID = 1",
                [],
            )
            .unwrap();
            for (op, args) in [
                ("messages.get", get.clone()),
                ("messages.list", next),
                ("mailboxes.list", json!({})),
            ] {
                assert_eq!(
                    helper.call(Token::Mail, op, args, scope.clone()),
                    stale(),
                    "{op}"
                );
            }
            let count = helper.call(
                Token::Mail,
                "desk.mailbox_counts",
                json!({"mailbox":inbox}),
                scope,
            );
            assert_eq!(
                count,
                if cfg!(feature = "desk-probe") {
                    stale()
                } else {
                    failure()
                }
            );
            host_result(
                &mut helper,
                Token::Mail,
                "messages.get",
                json!({"id":"5"}),
                json!({"mailbox":[gmail_pick()]}),
            );

            let current = mail_choices(&mut helper);
            let choice = &current["value"]["choices"][0];
            assert_eq!(
                choice,
                &json!({"id":pick(WORK,name,address),"label":name,"detail":address})
            );
            assert_ne!(id, choice["id"]);
            id = choice["id"].clone();
            let fresh = json!({"mailbox":[id]});
            assert_eq!(
                helper.call(Token::Mail, "messages.get", get.clone(), fresh.clone()),
                failure()
            );
            db.execute("UPDATE messages SET read = 0 WHERE ROWID = 1", [])
                .unwrap();
            assert_eq!(
                host_result(&mut helper, Token::Mail, "messages.get", get.clone(), fresh)["item"]
                    ["id"],
                "1"
            );
        }
        helper.close();
    }

    #[test]
    fn mail_read_rechecks_the_whole_mailbox_inventory_before_using_an_offer() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let mut store = fx.store();
        let db = Connection::open(fx.home.join(MAIL_DB)).unwrap();
        store.before_mail_recheck = Some(Box::new(move || {
            db.execute(
                "INSERT INTO mailboxes VALUES (13, ?1)",
                [format!("imap://{GMAIL}/Later")],
            )
            .unwrap();
        }));
        let args = json!({"id":"1"});
        let scope = json!({"mailbox":[work_pick()]});
        let mut get = || {
            store.call(
                Token::Mail,
                "messages.get",
                &args,
                &scope,
                Instant::now() + Duration::from_secs(3),
            )
        };
        assert_error(get(), ErrorCode::AbilityScopeStale);
        assert_eq!(get().unwrap()["item"]["id"], "1");
    }

    #[test]
    fn mail_identity_recheck_refuses_a_prepared_read_after_an_address_edit() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let mut store = fx.store();
        assert_eq!(read_work_mail(&mut store).unwrap()["item"]["id"], "1");

        let accounts = fx.home.join(ACCOUNTS4);
        store.before_mail_recheck = Some(Box::new(move || {
            Connection::open(accounts)
                .unwrap()
                .execute(
                    "UPDATE ZACCOUNT SET ZUSERNAME = 'new@example.test' WHERE ZIDENTIFIER = ?1",
                    [WORK],
                )
                .unwrap();
        }));
        assert_error(read_work_mail(&mut store), ErrorCode::AbilityScopeStale);
    }

    #[test]
    fn mail_identity_recheck_refuses_prepared_choices_after_a_parent_rename() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let mut store = fx.store();
        let choices = |store: &mut FdaStore| {
            store.choices(Token::Mail, Instant::now() + Duration::from_secs(3))
        };
        assert!(choices(&mut store)
            .unwrap()
            .iter()
            .any(|choice| choice.id == gmail_pick()));

        let accounts = fx.home.join(ACCOUNTS4);
        store.before_mail_recheck = Some(Box::new(move || {
            Connection::open(accounts)
                .unwrap()
                .execute(
                    "UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = 'Renamed' WHERE ZIDENTIFIER = 'google-parent'",
                    [],
                )
                .unwrap();
        }));
        assert!(matches!(
            choices(&mut store).unwrap_err(),
            ErrorCode::AbilityScopeStale
        ));
        assert!(choices(&mut store)
            .unwrap()
            .iter()
            .any(|choice| choice.id == pick(GMAIL, "Renamed", "me@gmail.test")));
    }

    #[test]
    fn mail_identity_recheck_refuses_a_read_when_accounts4_disappears_after_projection() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let mut store = fx.store();
        let args = validate_args(Token::Mail, "messages.get", &json!({"id":"1"})).unwrap();
        let scope = validate_scope(Token::Mail, &json!({"mailbox":[work_pick()]})).unwrap();
        let prepared = store.with_mail_offer(
            Instant::now() + Duration::from_secs(3),
            |root, reader, offer| {
                offer.check_bound(&scope)?;
                let item = mail_get(root, reader, &args, &scope)?;
                assert_eq!(item["item"]["id"], "1");
                fs::remove_file(fx.home.join(ACCOUNTS4)).unwrap();
                Ok(item)
            },
        );
        assert_error(prepared, ErrorCode::AbilityScopeStale);
    }

    #[test]
    fn mail_identity_recheck_refuses_a_read_when_unpicked_accounts_stop_colliding() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let accounts = fx.home.join(ACCOUNTS4);
        Connection::open(&accounts)
            .unwrap()
            .execute(
                "INSERT INTO ZACCOUNT VALUES (6, ?1, 'Google', 'me@gmail.test', NULL)",
                [REMOVED],
            )
            .unwrap();
        let mut store = fx.store();
        assert_eq!(read_work_mail(&mut store).unwrap()["item"]["id"], "1");

        // The pick still identifies Work, but the other accounts no longer
        // have the same visible label, so the inventory used to offer it changed.
        store.before_mail_recheck = Some(Box::new(move || {
            Connection::open(accounts)
                .unwrap()
                .execute("DELETE FROM ZACCOUNT WHERE ZIDENTIFIER = ?1", [REMOVED])
                .unwrap();
        }));
        assert_error(read_work_mail(&mut store), ErrorCode::AbilityScopeStale);
        assert_eq!(read_work_mail(&mut store).unwrap()["item"]["id"], "1");
    }

    #[test]
    fn mail_identity_recheck_accepts_the_verified_snapshot_but_not_the_old_pick_again() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let mut store = fx.store();
        let accounts = fx.home.join(ACCOUNTS4);
        store.after_mail_identity_recheck = Some(Box::new(move || {
            Connection::open(accounts)
                .unwrap()
                .execute(
                    "UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = 'Renamed' WHERE ZIDENTIFIER = ?1",
                    [WORK],
                )
                .unwrap();
        }));

        let list = |store: &mut FdaStore, pick: String| {
            store.call(
                Token::Mail,
                "mailboxes.list",
                &json!({}),
                &json!({"mailbox":[pick]}),
                Instant::now() + Duration::from_secs(3),
            )
        };
        // A later rename does not revoke the already verified snapshot, but
        // the next request must resolve the pick against the new identity.
        assert_eq!(
            list(&mut store, work_pick()).unwrap()["items"][0]["account"],
            "Work"
        );
        assert_error(list(&mut store, work_pick()), ErrorCode::AbilityScopeStale);
        let renamed = pick(WORK, "Renamed", "work@example.test");
        assert_eq!(
            list(&mut store, renamed).unwrap()["items"][0]["account"],
            "Renamed"
        );
    }

    fn read_work_mail(store: &mut FdaStore) -> Result<Value> {
        store.call(
            Token::Mail,
            "messages.get",
            &json!({"id":"1"}),
            &json!({"mailbox":[work_pick()]}),
            Instant::now() + Duration::from_secs(3),
        )
    }

    #[test]
    fn mail_choices_distinguish_verified_empty_from_unavailable_accounts4() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let inventory = fx.home.join(ACCOUNTS4);
        let saved_inventory = inventory.with_extension("saved");
        fs::rename(&inventory, &saved_inventory).unwrap();
        let mut helper = fx.start();
        assert_eq!(mail_choices(&mut helper), failure());
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                json!({"id":"1"}),
                json!({"mailbox":[work_pick()]})
            ),
            stale()
        );
        desk_account_names(&mut helper, json!({"source":"unavailable","hidden":6}));
        let accounts = Connection::open(&saved_inventory).unwrap();
        accounts.execute("DELETE FROM ZACCOUNT", []).unwrap();
        drop(accounts);
        fs::rename(&saved_inventory, inventory).unwrap();
        assert_eq!(mail_choices(&mut helper), no_mail_choices());
        desk_account_names(&mut helper, json!({"source":"accounts4","hidden":6}));
        helper.close();
    }

    #[test]
    fn a_picked_account_reads_mailboxes_added_later_but_never_junk_spam_or_trash() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let mut helper = fx.start();
        let scope = json!({"mailbox":[work_pick(), gmail_pick()]});
        let listed = |helper: &mut Session| {
            host_result(
                helper,
                Token::Mail,
                "mailboxes.list",
                json!({}),
                scope.clone(),
            )["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| (item["title"].clone(), item["account"].clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            listed(&mut helper),
            [
                (json!("INBOX"), json!("Work")),
                (json!("Projects/2026"), json!("Work")),
                (json!("INBOX"), json!("Google")),
            ]
        );
        // Junk and Trash by name, Gmail's Spam and Trash under [Gmail].
        for (mailbox, id) in [
            (format!("imap://{WORK}/Junk"), "2"),
            (format!("imap://{WORK}/Deleted%20Messages"), "3"),
            (format!("imap://{GMAIL}/%5BGmail%5D/Spam"), "4"),
        ] {
            assert_eq!(
                helper.call(
                    Token::Mail,
                    "messages.list",
                    json!({"mailbox":mailbox}),
                    scope.clone()
                ),
                failure(),
                "{mailbox}"
            );
            assert_eq!(
                helper.call(Token::Mail, "messages.get", json!({"id":id}), scope.clone()),
                json!({"type":"error","code":"ability_item_not_found"}),
                "{mailbox}"
            );
        }
        assert_eq!(
            host_result(
                &mut helper,
                Token::Mail,
                "messages.get",
                json!({"id":"5"}),
                scope.clone()
            )["item"]["mailbox"],
            format!("imap://{GMAIL}/INBOX")
        );
        assert_eq!(
            host_result(
                &mut helper,
                Token::Mail,
                "messages.list",
                json!({"mailbox":format!("imap://{WORK}/INBOX")}),
                scope.clone()
            )["items"][0]["id"],
            "1"
        );

        // A mailbox the account gains after the pick is read without a new pick.
        Connection::open(fx.home.join(MAIL_DB))
            .unwrap()
            .execute_batch(&format!(
                "INSERT INTO mailboxes VALUES (13, 'imap://{WORK}/Later');
                 INSERT INTO messages VALUES (6, 13, 6000, NULL, NULL, 0, 0, 0);"
            ))
            .unwrap();
        assert!(listed(&mut helper).contains(&(json!("Later"), json!("Work"))));
        assert_eq!(
            host_result(
                &mut helper,
                Token::Mail,
                "messages.get",
                json!({"id":"6"}),
                scope.clone()
            )["item"]["mailbox"],
            format!("imap://{WORK}/Later")
        );
        // An account with nothing readable left is stale, like a removed one.
        for stale_scope in [
            json!({"mailbox":[work_pick(), pick(ONLY_TRASH, "Archive", "me@corp.test")]}),
            json!({"mailbox":["gone"]}),
        ] {
            assert_eq!(
                helper.call(Token::Mail, "mailboxes.list", json!({}), stale_scope),
                stale()
            );
        }
        helper.close();
    }

    #[test]
    fn duplicate_mail_uuid_and_unknown_accounts4_schema_are_refused() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let accounts = Connection::open(fx.home.join(ACCOUNTS4)).unwrap();
        let mut helper = fx.start();
        let scope = json!({"mailbox":[work_pick()]});
        for id in [WORK.to_owned(), WORK.to_ascii_lowercase()] {
            accounts
                .execute(
                    "INSERT INTO ZACCOUNT VALUES (6, ?1, 'Other', 'other@example.test', NULL)",
                    [&id],
                )
                .unwrap();
            assert_eq!(
                mail_choices(&mut helper),
                mail_choices_reply(
                    json!([{"id":gmail_pick(),"label":"Google","detail":"me@gmail.test"}])
                )
            );
            assert_eq!(
                helper.call(
                    Token::Mail,
                    "messages.get",
                    json!({"id":"1"}),
                    scope.clone()
                ),
                stale()
            );
            accounts
                .execute("DELETE FROM ZACCOUNT WHERE Z_PK = 6", [])
                .unwrap();
        }
        accounts
            .execute_batch("ALTER TABLE ZACCOUNT DROP COLUMN ZPARENTACCOUNT")
            .unwrap();
        assert_eq!(mail_choices(&mut helper), failure());
        desk_account_names(&mut helper, json!({"source":"unavailable","hidden":6}));
        assert_eq!(
            helper.call(Token::Mail, "messages.get", json!({"id":"1"}), scope),
            stale()
        );
        helper.close();
    }

    #[test]
    fn mail_refuses_unverified_schemes_and_authorities_and_detects_excluded_folder_collisions() {
        let fx = Fixture::new();
        register_mail_accounts(&fx);
        let db = fx.database(MAIL_DB, Token::Mail);
        db.execute_batch(&format!(
            "INSERT INTO mailboxes VALUES (1, 'imap://{WORK}/Inbox');
             INSERT INTO messages VALUES (1, 1, 1000, NULL, NULL, 0, 0, 0);"
        ))
        .unwrap();
        let mut helper = fx.start();
        let work_scope = json!({"mailbox":[work_pick()]});
        let get = json!({"id":"1"});
        assert_eq!(
            mail_choices(&mut helper)["value"]["choices"][0]["id"],
            work_pick()
        );
        host_result(
            &mut helper,
            Token::Mail,
            "messages.get",
            get.clone(),
            work_scope.clone(),
        );

        // Even a competing scheme's unreadable folder makes the whole UUID
        // ambiguous. Mixed-case UUIDs still name the same identity.
        let lower = WORK.to_ascii_lowercase();
        for scheme in ["ews", "local", "IMAP"] {
            db.execute(
                "INSERT INTO mailboxes VALUES (2, ?1)",
                [format!("{scheme}://{lower}/Trash")],
            )
            .unwrap();
            assert_eq!(mail_choices(&mut helper), no_mail_choices(), "{scheme}");
            assert_eq!(
                helper.call(Token::Mail, "messages.get", get.clone(), work_scope.clone()),
                stale(),
                "{scheme}"
            );
            db.execute("DELETE FROM mailboxes WHERE ROWID = 2", [])
                .unwrap();
        }

        // Even rows in Accounts4 cannot verify a legacy host or empty
        // authority, or establish a mapping for another scheme.
        let accounts = Connection::open(fx.home.join(ACCOUNTS4)).unwrap();
        accounts
            .execute_batch(
                "INSERT INTO ZACCOUNT VALUES
                (3, 'imap://', 'Empty', 'empty@example.test', NULL),
                (4, 'user@imap.example.test', 'Legacy', 'user@example.test', NULL);",
            )
            .unwrap();
        for (mailbox, id) in [
            (format!("ews://{WORK}/Inbox"), WORK),
            (format!("IMAP://{WORK}/Inbox"), WORK),
            (format!("local://{WORK}/Inbox"), WORK),
            ("local:///Inbox".to_owned(), "local://"),
            ("imap:///Inbox".to_owned(), "imap://"),
            (
                "imap://user@imap.example.test/Inbox".to_owned(),
                "user@imap.example.test",
            ),
        ] {
            db.execute("UPDATE mailboxes SET url = ?1 WHERE ROWID = 1", [&mailbox])
                .unwrap();
            assert_eq!(mail_choices(&mut helper), no_mail_choices(), "{mailbox}");
            let scope = if id == WORK {
                work_scope.clone()
            } else {
                json!({"mailbox":[id]})
            };
            assert_eq!(
                helper.call(Token::Mail, "messages.get", get.clone(), scope.clone()),
                stale(),
                "{mailbox}"
            );
            assert_eq!(
                helper.call(
                    Token::Mail,
                    "messages.list",
                    json!({"mailbox":mailbox}),
                    scope
                ),
                stale(),
                "{mailbox}"
            );
        }
        helper.close();
    }

    #[test]
    fn mail_choices_need_usable_identity_fields() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let accounts = Connection::open(fx.home.join(ACCOUNTS4)).unwrap();
        let mut helper = fx.start();
        accounts.execute("UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = 'Work', ZUSERNAME = '' WHERE ZIDENTIFIER = ?1", [WORK]).unwrap();
        accounts.execute("UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = NULL WHERE ZIDENTIFIER = 'google-parent'", []).unwrap();
        assert_eq!(mail_choices(&mut helper), no_mail_choices());
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                json!({"id":"1"}),
                json!({"mailbox":[work_pick()]})
            ),
            stale()
        );
        helper.close();
    }

    #[test]
    fn mail_choices_qualify_duplicate_names_with_addresses_and_suppress_label_collisions() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let accounts = Connection::open(fx.home.join(ACCOUNTS4)).unwrap();
        accounts
            .execute(
                "UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = ' Gmail ' WHERE ZIDENTIFIER IN (?1, ?2)",
                [WORK, GMAIL],
            )
            .unwrap();
        let mut helper = fx.start();
        let work = pick(WORK, "Gmail", "work@example.test");
        let gmail = pick(GMAIL, "Gmail", "me@gmail.test");
        assert_eq!(
            mail_choices(&mut helper),
            mail_choices_reply(json!([
                {"id":work,"label":"Gmail · work@example.test"},
                {"id":gmail,"label":"Gmail · me@gmail.test"}
            ]))
        );
        let work_scope = json!({"mailbox":[work]});
        let args = json!({"id":"1"});
        host_result(
            &mut helper,
            Token::Mail,
            "messages.get",
            args.clone(),
            work_scope.clone(),
        );

        accounts
            .execute(
                "UPDATE ZACCOUNT SET ZUSERNAME = 'work@example.test' WHERE ZIDENTIFIER = ?1",
                [GMAIL],
            )
            .unwrap();
        assert_eq!(mail_choices(&mut helper), no_mail_choices());
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                args.clone(),
                work_scope.clone()
            ),
            stale()
        );

        accounts
            .execute(
                "UPDATE ZACCOUNT SET ZUSERNAME = 'me@gmail.test' WHERE ZIDENTIFIER = ?1",
                [GMAIL],
            )
            .unwrap();
        accounts.execute("INSERT INTO ZACCOUNT VALUES (6, ?1, 'Gmail · work@example.test', 'different@example.test', NULL)", [REMOVED]).unwrap();
        assert_eq!(
            mail_choices(&mut helper),
            mail_choices_reply(json!([
                {"id":gmail,"label":"Gmail · me@gmail.test"}
            ]))
        );
        assert_eq!(
            helper.call(Token::Mail, "messages.get", args, work_scope),
            stale()
        );
        host_result(
            &mut helper,
            Token::Mail,
            "messages.get",
            json!({"id":"5"}),
            json!({"mailbox":[gmail]}),
        );
        helper.close();
    }

    #[test]
    fn mail_choices_never_truncate_a_combined_label() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let accounts = Connection::open(fx.home.join(ACCOUNTS4)).unwrap();
        // Quotes take two bytes each in the reply. Adding the separator and
        // Work address goes over the cap, but adding the Gmail address fits.
        let name = "\"".repeat((cerebellum_ability::page::CHOICE_LABEL_BYTES - 20) / 2);
        accounts
            .execute(
                "UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = ?1 WHERE ZIDENTIFIER = ?2",
                [name.as_str(), WORK],
            )
            .unwrap();
        let mut helper = fx.start();
        let work = pick(WORK, &name, "work@example.test");
        let scope = json!({"mailbox":[work]});
        assert_eq!(mail_choices(&mut helper)["value"]["choices"][0]["id"], work);
        host_result(
            &mut helper,
            Token::Mail,
            "mailboxes.list",
            json!({}),
            scope.clone(),
        );
        accounts
            .execute(
                "UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = ?1 WHERE ZIDENTIFIER = ?2",
                [name.as_str(), GMAIL],
            )
            .unwrap();
        assert_eq!(
            mail_choices(&mut helper),
            mail_choices_reply(json!([
                {"id":pick(GMAIL,&name,"me@gmail.test"),"label":format!("{name} · me@gmail.test")}
            ]))
        );
        assert_eq!(
            helper.call(Token::Mail, "mailboxes.list", json!({}), scope),
            stale()
        );
        helper.close();
    }

    #[test]
    fn mail_accounts_reject_bidi_formatting_and_line_separators_in_both_fields() {
        let fx = Fixture::new();
        named_accounts_fixture(&fx);
        let accounts = Connection::open(fx.home.join(ACCOUNTS4)).unwrap();
        let mut helper = fx.start();
        for marker in [
            '\u{061c}', '\u{200e}', '\u{200f}', '\u{202e}', '\u{2067}', '\u{2028}', '\u{2029}',
            '\n',
        ] {
            // A separator at either edge must not be hidden by trimming.
            for (name, address) in [
                (format!("{marker}Work"), "work@example.test".to_owned()),
                ("Work".to_owned(), format!("work@example.test{marker}")),
            ] {
                accounts.execute(
                    "UPDATE ZACCOUNT SET ZACCOUNTDESCRIPTION = ?1, ZUSERNAME = ?2 WHERE ZIDENTIFIER = ?3",
                    [name.as_str(), address.as_str(), WORK],
                ).unwrap();
                assert_eq!(
                    mail_choices(&mut helper),
                    mail_choices_reply(json!([
                        {"id":gmail_pick(),"label":"Google","detail":"me@gmail.test"}
                    ])),
                    "{marker:?} {name:?} {address:?}"
                );
            }
        }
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

    #[test]
    fn messages_join_handles_decode_text_and_filter_the_requested_chat_since_inclusively() {
        let fx = Fixture::new();
        let chat = fx.database(CHAT_DB, Token::Messages);
        chat.execute_batch(
            "INSERT INTO chat VALUES (1, 'chat-a', NULL, 'fallback', 'SMS'),
                                     (2, 'chat-b', NULL, 'fallback', 'iMessage');
             INSERT INTO handle VALUES (1, 'Zulu'), (2, 'Alpha');
             INSERT INTO chat_handle_join VALUES (1, 1), (1, 2);
             INSERT INTO message VALUES
                (1, 'plain', 3000000000, 0, 1, 'preferred text', x'01'),
                (2, 'decoded', 2000000000, 1, 2, NULL, NULL),
                (3, 'broken', 1000000000, 0, 2, NULL, x'01'),
                (4, 'zero', 0, NULL, NULL, NULL, NULL),
                (5, 'other-chat', 2500000000, 0, 2, 'out of requested chat', NULL);
             INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (1, 3), (1, 4), (2, 5);",
        )
        .unwrap();
        let archive = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+\x05hello\x86\x84\x02iI\x01\x05\x92\x84\x84\x84\x0cNSDictionary\x00\x94\x84\x01i\x00\x86\x86";
        chat.execute(
            "UPDATE message SET attributedBody = ?1 WHERE ROWID = 2",
            [archive.as_slice()],
        )
        .unwrap();
        drop(chat);
        let mut helper = fx.start();
        let scope = json!({"conversation":["h:Alpha","h:Zulu"]});
        let plain = json!({"id":"plain","conversation":"chat-a","sent_ms":978307203000_i64,"from_me":false,
                           "sender":"Zulu","text":"preferred text","text_state":"ok","truncated":[]});
        let decoded = json!({"id":"decoded","conversation":"chat-a","sent_ms":978307202000_i64,"from_me":true,
                             "sender":null,"text":"hello","text_state":"ok","truncated":[]});
        let tagged = |item: &Value| {
            let mut item = item.clone();
            item["scope"] = json!("h:Alpha");
            item
        };
        // A message with no known sender shows only under "All chats".
        assert_eq!(
            host_result(
                &mut helper,
                Token::Messages,
                "messages.list",
                json!({"conversation":"chat-a"}),
                scope.clone()
            ),
            json!({"items":[plain, decoded,
                {"id":"broken","conversation":"chat-a","sent_ms":978307201000_i64,"from_me":false,
                 "sender":"Alpha","text":null,"text_state":"undecodable","truncated":[]}
            ]})
        );
        assert_eq!(
            host_result(
                &mut helper,
                Token::Messages,
                "messages.list",
                json!({"conversation":"chat-a"}),
                json!({"conversation":["all"]})
            )["items"][3],
            json!({"id":"zero","conversation":"chat-a","sent_ms":null,"from_me":null,
                 "sender":null,"text":null,"text_state":"absent","truncated":[]})
        );
        assert_eq!(
            helper.call(
                Token::Messages,
                "messages.list",
                json!({"conversation":"chat-a","since_ms":978307202000_i64}),
                scope
            ),
            json!({"type":"result","value":{"items":[tagged(&plain), tagged(&decoded)]}})
        );
        assert_eq!(
            helper.call(
                Token::Messages,
                "conversations.list",
                json!({}),
                json!({"conversation":["all"]})
            ),
            json!({"type":"result","value":{"items":[
                {"id":"chat-a","title":null,"participants":["Alpha","Zulu"],"last_message_ms":978307203000_i64,"truncated":[],"scope":"all"},
                {"id":"chat-b","title":null,"participants":[],"last_message_ms":978307202500_i64,"truncated":[],"scope":"all"}
            ]}})
        );
        // A group chat with someone not picked is unreadable even by its id,
        // and reads like a chat that does not exist.
        for conversation in ["chat-a", "chat-b", "no-such-chat"] {
            assert_eq!(
                helper.call(
                    Token::Messages,
                    "messages.list",
                    json!({"conversation":conversation}),
                    json!({"conversation":["h:Zulu"]})
                ),
                json!({"type":"error","code":"ability_item_not_found"}),
                "{conversation}"
            );
        }
        for picks in [json!(["h:Zulu", "gone"]), json!(["p:Gone:ABPerson"])] {
            assert_eq!(
                helper.call(
                    Token::Messages,
                    "messages.list",
                    json!({"conversation":"chat-a"}),
                    json!({"conversation":picks})
                ),
                stale()
            );
        }
        helper.close();
    }

    const CONTACTS_ROOT_DB: &str = "Library/Application Support/AddressBook/AddressBook-v22.abcddb";
    const CONTACTS_SOURCE_DB: &str =
        "Library/Application Support/AddressBook/Sources/1111-AAAA/AddressBook-v22.abcddb";

    impl Fixture {
        /// A synthetic Contacts store with only the declared tables and columns.
        fn contacts(&self, relative: &str) -> Connection {
            let file = self.home.join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let db = Connection::open(file).unwrap();
            for table in manifest::CONTACTS {
                let columns = table
                    .columns
                    .iter()
                    .map(|column| match *column {
                        "Z_PK" => "Z_PK INTEGER PRIMARY KEY",
                        other => other,
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                db.execute_batch(&format!("CREATE TABLE {} ({columns});", table.name))
                    .unwrap();
            }
            db
        }
    }

    fn address_pick_fixture() -> (Fixture, Connection) {
        let fx = Fixture::new();
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(
                "INSERT INTO chat VALUES (1, 'approved', NULL, 'f', 'SMS'),
                    (2, 'extra', NULL, 'f', 'SMS'), (3, 'group', NULL, 'f', 'iMessage');
                 INSERT INTO handle VALUES (1, '+15551234567'), (2, '+15550001111');
                 INSERT INTO chat_handle_join VALUES (1, 1), (2, 2), (3, 1), (3, 2);
                 INSERT INTO message VALUES (1, 'approved-message', 1000000000, 0, 1, 'one', NULL),
                    (2, 'extra-message', 2000000000, 0, 2, 'two', NULL),
                    (3, 'group-message', 3000000000, 0, 1, 'three', NULL);
                 INSERT INTO chat_message_join VALUES (1, 1), (2, 2), (3, 3);",
            )
            .unwrap();
        let file = fx.home.join(CONTACTS_ROOT_DB);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let book = Connection::open(file).unwrap();
        book.execute_batch(
            "CREATE TABLE ZABCDRECORD (Z_PK INTEGER PRIMARY KEY, ZUNIQUEID, ZFIRSTNAME,
                ZLASTNAME, ZORGANIZATION);
             CREATE TABLE ZABCDPHONENUMBER (ZOWNER, ZFULLNUMBER);
             CREATE TABLE ZABCDEMAILADDRESS (ZOWNER, ZADDRESS);
             INSERT INTO ZABCDRECORD VALUES (1, 'A:ABPerson', 'Ada', NULL, NULL);
             INSERT INTO ZABCDPHONENUMBER VALUES (1, '+1 (555) 123-4567');",
        )
        .unwrap();
        (fx, book)
    }

    fn message_choices(helper: &mut Session) -> Vec<Value> {
        helper.request(json!({"method":"choices","token":Token::Messages,"key":"conversation"}))
            ["value"]["choices"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn read_picked_chat(helper: &mut Session, pick: &Value, conversation: &str) -> Value {
        helper.call(
            Token::Messages,
            "messages.list",
            json!({"conversation":conversation}),
            json!({"conversation":[pick]}),
        )
    }

    #[test]
    fn address_pick_does_not_expand_after_a_contact_adds_a_number() {
        let (fx, book) = address_pick_fixture();
        let mut helper = fx.start();
        let picked = message_choices(&mut helper)
            .into_iter()
            .find(|choice| choice["label"] == "Ada")
            .unwrap();
        book.execute_batch(
            "INSERT INTO ZABCDPHONENUMBER VALUES (1, '+15550001111');
             UPDATE ZABCDRECORD SET ZFIRSTNAME = 'Ada Lovelace' WHERE Z_PK = 1;",
        )
        .unwrap();
        let id = &picked["id"];
        assert_eq!(
            read_picked_chat(&mut helper, id, "approved")["value"]["items"][0]["id"],
            "approved-message"
        );
        assert_eq!(
            ["extra", "group"].map(|chat| read_picked_chat(&mut helper, id, chat)),
            ["extra", "group"].map(|_| json!({"type":"error","code":"ability_item_not_found"})),
            "both chats include the unchosen number"
        );
        assert_eq!(
            &message_choices(&mut helper)[1..],
            [
                json!({"id":"h:+15550001111","label":"Ada Lovelace","detail":"+15550001111"}),
                json!({"id":id,"label":"Ada Lovelace","detail":"+15551234567"})
            ]
        );
        helper.close();
    }

    #[test]
    fn address_pick_shared_by_two_cards_names_both_but_covers_one_address() {
        let (fx, book) = address_pick_fixture();
        book.execute_batch(
            "INSERT INTO ZABCDRECORD VALUES (2, 'B:ABPerson', 'Bea', NULL, NULL);
             INSERT INTO ZABCDPHONENUMBER VALUES (2, '+15551234567'), (2, '+15550001111');",
        )
        .unwrap();
        let mut helper = fx.start();
        let choices = message_choices(&mut helper);
        assert_eq!(
            &choices[1..],
            [
                json!({"id":"h:+15550001111","label":"Bea","detail":"+15550001111"}),
                json!({"id":"h:+15551234567","label":"Ada, Bea","detail":"+15551234567"})
            ]
        );
        let id = &choices[2]["id"];
        assert_eq!(
            read_picked_chat(&mut helper, id, "approved")["value"]["items"][0]["id"],
            "approved-message"
        );
        assert_eq!(
            read_picked_chat(&mut helper, id, "extra"),
            json!({"type":"error","code":"ability_item_not_found"})
        );
        helper.close();
    }

    #[test]
    fn address_pick_works_after_contacts_disappears() {
        let (fx, book) = address_pick_fixture();
        let mut helper = fx.start();
        let picked = message_choices(&mut helper)
            .into_iter()
            .find(|choice| choice["label"] == "Ada")
            .unwrap();
        drop(book);
        fs::remove_file(fx.home.join(CONTACTS_ROOT_DB)).unwrap();
        let id = &picked["id"];
        assert_eq!(
            read_picked_chat(&mut helper, id, "approved")["value"]["items"][0]["id"],
            "approved-message"
        );
        assert!(message_choices(&mut helper).contains(&json!({"id":id,"label":"+15551234567"})));
        helper.close();
    }

    #[test]
    fn address_pick_refuses_a_legacy_card_id_even_if_the_card_still_exists() {
        let (fx, _book) = address_pick_fixture();
        let mut helper = fx.start();
        assert_eq!(
            read_picked_chat(&mut helper, &json!("p:A:ABPerson"), "approved"),
            stale()
        );
        helper.close();
    }

    #[test]
    fn messages_address_picks_cover_chats_and_only_messages_from_chosen_senders() {
        let fx = Fixture::new();
        let chat = fx.database(CHAT_DB, Token::Messages);
        chat.execute_batch(
            "INSERT INTO chat VALUES (1, 'one-ada', NULL, 'f', 'SMS'),
                (2, 'one-bob', NULL, 'f', 'iMessage'), (3, 'ada-bob', 'Both', 'f', 'iMessage'),
                (4, 'ada-eve', NULL, 'f', 'SMS'), (5, 'ada-mail', NULL, 'f', 'iMessage');
             INSERT INTO handle VALUES (1, '+15551234567'), (2, 'bob@example.com'),
                (3, '+15550009999'), (4, 'ada@example.com');
             INSERT INTO chat_handle_join VALUES (1, 1), (2, 2), (3, 1), (3, 2), (4, 1), (4, 3),
                (5, 4);
             INSERT INTO message VALUES (1, 'm1', 1000000000, 0, 1, 'one', NULL),
                (2, 'm2', 2000000000, 0, 2, 'two', NULL), (3, 'm3', 3000000000, 0, 1, 'three', NULL),
                (4, 'm4', 4000000000, 0, 3, 'four', NULL), (5, 'm5', 5000000000, 0, 4, 'five', NULL),
                (6, 'from-eve', 6000000000, 0, 3, 'eve left the group', NULL),
                (7, 'unknown', 7000000000, 0, NULL, 'no sender', NULL),
                (8, 'mine', 2500000000, 1, NULL, 'from me', NULL);
             INSERT INTO chat_message_join VALUES (1, 1), (2, 2), (3, 3), (4, 4), (5, 5),
                (3, 6), (3, 7), (3, 8);",
        )
        .unwrap();
        // Ada is in the root store, next to a group that owns no address.
        // Bob and Eve are in an account's store.
        fx.contacts(CONTACTS_ROOT_DB)
            .execute_batch(
                "INSERT INTO ZABCDRECORD VALUES (1, 'Ada', 'Lovelace', NULL),
                    (2, NULL, NULL, 'Not a person');
                 INSERT INTO ZABCDPHONENUMBER VALUES (1, '+1 (555) 123-4567');
                 INSERT INTO ZABCDEMAILADDRESS VALUES (1, 'ada@example.com');",
            )
            .unwrap();
        let bob_book = fx.contacts(CONTACTS_SOURCE_DB);
        bob_book
            .execute_batch(
                "INSERT INTO ZABCDRECORD VALUES (7, 'Bob', NULL, NULL), (8, 'Eve', NULL, NULL);
                 INSERT INTO ZABCDEMAILADDRESS VALUES (7, 'Bob@Example.com');
                 INSERT INTO ZABCDPHONENUMBER VALUES (8, '+15550009999');",
            )
            .unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper
                .request(json!({"method":"choices","token":Token::Messages,"key":"conversation"})),
            json!({"type":"result","value":{"choices":[
                {"id":"all","label":"All chats"},
                {"id":"h:+15550009999","label":"Eve","detail":"+15550009999"},
                {"id":"h:+15551234567","label":"Ada Lovelace","detail":"+15551234567"},
                {"id":"h:ada@example.com","label":"Ada Lovelace","detail":"ada@example.com"},
                {"id":"h:bob@example.com","label":"Bob","detail":"bob@example.com"}
            ]}})
        );

        let listed = |helper: &mut Session, picks: Value| -> Vec<(String, String)> {
            let scope = json!({"conversation":picks});
            let reply = helper.call(
                Token::Messages,
                "conversations.list",
                json!({}),
                scope.clone(),
            );
            // The host accepts the page: every item names a bound pick.
            host_result(
                helper,
                Token::Messages,
                "conversations.list",
                json!({}),
                scope,
            );
            reply["value"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        item["id"].as_str().unwrap().into(),
                        item["scope"].as_str().unwrap().into(),
                    )
                })
                .collect()
        };
        let pair = |id: &str, scope: &str| (id.to_owned(), scope.to_owned());
        let ada_phone = "h:+15551234567";
        let ada_email = "h:ada@example.com";
        let bob = "h:bob@example.com";
        let picks = json!([ada_phone, ada_email, bob]);
        // One-to-one chats with picked addresses, and the group whose
        // other participants were all picked; not the group with Eve. Eve's
        // later message in the group she left does not date it.
        assert_eq!(
            listed(&mut helper, picks.clone()),
            [
                pair("ada-mail", ada_email),
                pair("ada-bob", ada_phone),
                pair("one-bob", bob),
                pair("one-ada", ada_phone),
            ]
        );
        let group = helper.call(
            Token::Messages,
            "conversations.list",
            json!({}),
            json!({"conversation":picks}),
        );
        assert_eq!(group["value"]["items"][1]["id"], "ada-bob");
        assert_eq!(
            group["value"]["items"][1]["last_message_ms"],
            978307203000_i64
        );
        assert_eq!(
            listed(&mut helper, json!([ada_phone])),
            [pair("one-ada", ada_phone)]
        );
        let all = listed(&mut helper, json!(["all"]));
        assert_eq!(all.len(), 5);
        assert_eq!(all[0], pair("ada-bob", "all"));

        // A chat outside the picks is unreadable by its id.
        let scope = json!({"conversation":picks});
        assert_eq!(
            helper.call(
                Token::Messages,
                "messages.list",
                json!({"conversation":"ada-eve"}),
                scope.clone()
            ),
            json!({"type":"error","code":"ability_item_not_found"})
        );
        // In a covered group, messages from someone who left it or from no
        // known sender stay hidden; the person's own messages show.
        let ids = |reply: Value| -> Vec<String> {
            reply["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned())
                .collect()
        };
        let group_messages = |helper: &mut Session, scope: Value| {
            ids(host_result(
                helper,
                Token::Messages,
                "messages.list",
                json!({"conversation":"ada-bob"}),
                scope,
            ))
        };
        assert_eq!(group_messages(&mut helper, scope.clone()), ["m3", "mine"]);
        assert_eq!(
            group_messages(
                &mut helper,
                json!({"conversation":[ada_phone, bob, "h:+15550009999"]})
            ),
            ["from-eve", "m3", "mine"]
        );
        assert_eq!(
            group_messages(&mut helper, json!({"conversation":["all"]})),
            ["unknown", "from-eve", "m3", "mine"]
        );

        assert_eq!(
            helper.call(
                Token::Messages,
                "messages.list",
                json!({"conversation":"one-ada"}),
                json!({"conversation":["all", ada_phone]})
            ),
            failure()
        );

        // A new chat with a picked address is readable without picking again.
        chat.execute_batch(
            "INSERT INTO chat VALUES (6, 'new-ada', NULL, 'f', 'SMS');
             INSERT INTO chat_handle_join VALUES (6, 1);",
        )
        .unwrap();
        assert!(listed(&mut helper, picks).contains(&pair("new-ada", ada_phone)));
        helper.close();
    }

    #[test]
    fn a_group_with_an_unreadable_member_is_never_covered_by_picked_people() {
        let fx = Fixture::new();
        let overlong = format!("+1{}", "5".repeat(MAX_ID_BYTES));
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(&format!(
                "INSERT INTO chat VALUES (1, 'one-ada', NULL, 'f', 'SMS'),
                    (2, 'dangling', NULL, 'f', 'SMS'), (3, 'null-member', NULL, 'f', 'SMS'),
                    (4, 'overlong', NULL, 'f', 'SMS'), (5, 'blob-member', NULL, 'f', 'SMS');
                 INSERT INTO handle VALUES (1, '+15551234567'), (2, '{overlong}'), (3, x'00ff');
                 INSERT INTO chat_handle_join VALUES (1, 1), (2, 1), (2, 99), (3, 1), (3, NULL),
                    (4, 1), (4, 2), (5, 1), (5, 3);
                 INSERT INTO message VALUES (1, 'm1', 1000000000, 0, 1, 'one', NULL),
                    (2, 'm2', 2000000000, 0, 1, 'two', NULL), (3, 'm3', 3000000000, 0, 1, 'three', NULL),
                    (4, 'm4', 4000000000, 0, 1, 'four', NULL), (5, 'm5', 5000000000, 0, 1, 'five', NULL);
                 INSERT INTO chat_message_join VALUES (1, 1), (2, 2), (3, 3), (4, 4), (5, 5);"
            ))
            .unwrap();
        let mut helper = fx.start();
        let listed = |helper: &mut Session, picks: Value| -> Vec<String> {
            host_result(
                helper,
                Token::Messages,
                "conversations.list",
                json!({}),
                json!({"conversation":picks}),
            )["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned())
                .collect()
        };
        // Each group has the picked member plus one whose handle is missing,
        // NULL, overlong or not text: none can look like a chat with Ada only.
        let ada = json!(["h:+15551234567"]);
        assert_eq!(listed(&mut helper, ada.clone()), ["one-ada"]);
        for chat in ["dangling", "null-member", "overlong", "blob-member"] {
            assert_eq!(
                helper.call(
                    Token::Messages,
                    "messages.list",
                    json!({"conversation":chat}),
                    json!({"conversation":ada})
                ),
                json!({"type":"error","code":"ability_item_not_found"}),
                "{chat}"
            );
        }
        // "All chats" still reads every one of them.
        assert_eq!(
            listed(&mut helper, json!(["all"])),
            [
                "blob-member",
                "overlong",
                "null-member",
                "dangling",
                "one-ada"
            ]
        );
        assert_eq!(
            host_result(
                &mut helper,
                Token::Messages,
                "messages.list",
                json!({"conversation":"dangling"}),
                json!({"conversation":["all"]})
            )["items"][0]["id"],
            "m2"
        );
        helper.close();
    }

    #[test]
    fn messages_refuse_duplicate_chat_guids_before_scope_or_paging() {
        // The second row with the GUID can be next to the first, with no
        // membership rows, or separated from it, with a dangling member.
        for (rowid, extra_membership) in [(9, ""), (30, "(30, 99),")] {
            let fx = Fixture::new();
            fx.database(CHAT_DB, Token::Messages)
                .execute_batch(&format!(
                    "INSERT INTO chat VALUES (10, 'shared', 'Picked chat', 'f', 'SMS'),
                        (20, 'control', 'Control', 'f', 'SMS'),
                        ({rowid}, 'shared', 'Unrelated title', 'f', 'SMS');
                     INSERT INTO handle VALUES (1, 'Ada');
                     INSERT INTO chat_handle_join VALUES {extra_membership} (10, 1), (20, 1);
                     INSERT INTO message VALUES (1, 'picked', 1000000000, 0, 1, 'Picked text', NULL),
                        (2, 'unrelated', 3000000000, 1, NULL, 'Unrelated text', NULL),
                        (3, 'control-message', 2000000000, 0, 1, 'Control text', NULL);
                     INSERT INTO chat_message_join VALUES (10, 1), ({rowid}, 2), (20, 3);"
                ))
                .unwrap();
            let mut helper = fx.start();
            for scope in [
                json!({"conversation":["h:Ada"]}),
                json!({"conversation":["all"]}),
            ] {
                let listed = helper.call(
                    Token::Messages,
                    "conversations.list",
                    json!({"limit":1}),
                    scope.clone(),
                );
                let direct = helper.call(
                    Token::Messages,
                    "messages.list",
                    json!({"conversation":"shared", "limit":1}),
                    scope.clone(),
                );
                assert_eq!(
                    [listed, direct],
                    [failure(), failure()],
                    "row {rowid}, {scope}"
                );
                assert_eq!(
                    host_result(
                        &mut helper,
                        Token::Messages,
                        "messages.list",
                        json!({"conversation":"control"}),
                        scope,
                    )["items"],
                    json!([{"id":"control-message","conversation":"control","sent_ms":978307202000_i64,
                        "from_me":false,"sender":"Ada","text":"Control text","text_state":"ok","truncated":[]}])
                );
            }
            helper.close();
        }
    }

    #[test]
    fn messages_hide_blank_members_and_senders_under_people_picks() {
        let fx = Fixture::new();
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(
                "INSERT INTO chat VALUES (10, 'control', 'Control', 'f', 'SMS'),
                    (20, 'blank-member', NULL, 'f', 'SMS');
                 INSERT INTO handle VALUES (1, 'Ada'), (2, char(9, 8195, 10));
                 INSERT INTO chat_handle_join VALUES (10, 1), (20, 1), (20, 2);
                 INSERT INTO message VALUES (1, 'picked', 1000000000, 0, 1, 'Picked text', NULL),
                    (2, 'blank-sender', 3000000000, 0, 2, 'Unknown sender', NULL),
                    (3, 'other-chat', 2000000000, 0, 1, 'Other text', NULL);
                 INSERT INTO chat_message_join VALUES (10, 1), (10, 2), (20, 3);",
            )
            .unwrap();
        let mut helper = fx.start();
        let picked = json!({"conversation":["h:Ada", "h: "]});
        let all = json!({"conversation":["all"]});
        let conversations = |helper: &mut Session, scope| {
            host_result(
                helper,
                Token::Messages,
                "conversations.list",
                json!({}),
                scope,
            )["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|chat| (chat["id"].clone(), chat["last_message_ms"].clone()))
                .collect::<Vec<_>>()
        };
        let messages = |helper: &mut Session, conversation, scope| {
            host_result(
                helper,
                Token::Messages,
                "messages.list",
                json!({"conversation":conversation}),
                scope,
            )["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message["id"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            (
                conversations(&mut helper, picked.clone()),
                messages(&mut helper, "control", picked.clone()),
                helper.call(
                    Token::Messages,
                    "messages.list",
                    json!({"conversation":"blank-member"}),
                    picked
                ),
            ),
            (
                vec![(json!("control"), json!(978307201000_i64))],
                vec![json!("picked")],
                json!({"type":"error","code":"ability_item_not_found"}),
            )
        );
        assert_eq!(
            conversations(&mut helper, all.clone()),
            [
                (json!("control"), json!(978307203000_i64)),
                (json!("blank-member"), json!(978307202000_i64)),
            ]
        );
        assert_eq!(
            messages(&mut helper, "control", all.clone()),
            [json!("blank-sender"), json!("picked")]
        );
        assert_eq!(
            messages(&mut helper, "blank-member", all),
            [json!("other-chat")]
        );
        helper.close();
    }

    fn stale() -> Value {
        json!({"type":"error","code":"ability_scope_stale"})
    }

    /// Follow `next_cursor` through a whole list and return each page's ids.
    fn list_pages(
        helper: &mut Session,
        token: Token,
        args: Value,
        scope: &Value,
    ) -> Vec<Vec<String>> {
        let mut pages = Vec::new();
        let mut args = args;
        loop {
            let reply = helper.call(token, "messages.list", args.clone(), scope.clone());
            assert_eq!(reply["type"], "result", "{reply}");
            let value = &reply["value"];
            pages.push(
                value["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| item["id"].as_str().unwrap().to_owned())
                    .collect(),
            );
            match value.get("next_cursor") {
                Some(cursor) => args["cursor"] = cursor.clone(),
                None => return pages,
            }
            assert!(pages.len() < 20, "the list did not end");
        }
    }

    #[test]
    fn message_pages_order_and_resume_in_sql_exactly_as_build_page_does() {
        let fx = Fixture::new();
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(
                // a-tie and b-tie share one millisecond but their raw
                // nanoseconds disagree with their id order; n1 and n2 need
                // floor division of negative nanoseconds to differ.
                "INSERT INTO chat VALUES (1, 'c', NULL, 'fallback', 'SMS'), (2, 'other', NULL, 'f', 'SMS');
                 INSERT INTO message VALUES
                    (1, 'newest', 3000000000, 0, NULL, 'x', NULL),
                    (2, 'a-tie', 1500000100, 0, NULL, 'x', NULL),
                    (3, 'b-tie', 1500000900, 0, NULL, 'x', NULL),
                    (4, 'n1', -1500000, 0, NULL, 'x', NULL),
                    (5, 'n2', -1000000, 0, NULL, 'x', NULL),
                    (6, 'zero', 0, 0, NULL, 'x', NULL),
                    (7, 'null-date', NULL, 0, NULL, 'x', NULL),
                    (8, 'elsewhere', 4000000000, 0, NULL, 'x', NULL);
                 INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (1, 3), (1, 4), (1, 5),
                    (1, 6), (1, 7), (2, 8);",
            )
            .unwrap();
        let mut helper = fx.start();
        let scope = json!({"conversation":["all"]});
        assert_eq!(
            list_pages(
                &mut helper,
                Token::Messages,
                json!({"conversation":"c","limit":2}),
                &scope
            ),
            [
                vec!["newest", "a-tie"],
                vec!["b-tie", "n2"],
                vec!["n1", "null-date"],
                vec!["zero"]
            ]
        );
        assert_eq!(
            list_pages(
                &mut helper,
                Token::Messages,
                json!({"conversation":"c","limit":2,"since_ms":978307199999_i64}),
                &scope
            ),
            [vec!["newest", "a-tie"], vec!["b-tie", "n2"]]
        );
        let n1 = helper.call(
            Token::Messages,
            "messages.list",
            json!({"conversation":"c","since_ms":978307199998_i64,"limit":200}),
            scope.clone(),
        );
        assert_eq!(n1["value"]["items"][4]["id"], "n1");
        assert_eq!(n1["value"]["items"][4]["sent_ms"], 978307199998_i64);
        helper.close();
    }

    #[test]
    fn a_utf16_chat_with_tied_guids_is_refused_before_paging() {
        let fx = Fixture::new();
        fx.database_with_encoding(CHAT_DB, Token::Messages, "UTF-16le")
            .execute_batch(
                "INSERT INTO chat VALUES (1, 'c', NULL, 'fallback', 'SMS');
                 INSERT INTO message VALUES
                    (1, 'a', 1000000000, 0, NULL, 'x', NULL),
                    (2, 'é', 1000000000, 0, NULL, 'x', NULL),
                    (3, 'Ā', 1000000000, 0, NULL, 'x', NULL);
                 INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (1, 3);",
            )
            .unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Messages]),
            status(&[(Token::Messages, "format_unrecognized")])
        );
        assert_eq!(
            helper.call(
                Token::Messages,
                "messages.list",
                json!({"conversation":"c","limit":1}),
                json!({"conversation":["all"]})
            ),
            json!({"type":"error","code":"ability_source_failed"})
        );
        helper.close();
    }

    #[test]
    fn mail_pages_skip_deleted_rows_and_carry_each_messages_recipients() {
        let fx = Fixture::new();
        register_mail_accounts(&fx);
        let inbox = format!("imap://{WORK}/Inbox");
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch(
                // 10 and 9 tie on date and order by their ids' bytes; 12's
                // seconds overflow milliseconds, so it has no date like 13.
                &format!("INSERT INTO mailboxes VALUES (1, 'imap://{WORK}/Inbox'), (2, 'imap://{WORK}/Other');
                 INSERT INTO addresses VALUES (1, 'one@example.test', NULL), (2, 'two@example.test', 'Two'),
                     (3, 'three@example.test', NULL);
                 INSERT INTO messages VALUES (9, 1, 2000, NULL, NULL, 0, 0, 0),
                     (10, 1, 2000, NULL, NULL, 0, 0, 0), (11, 1, 3000, NULL, NULL, 0, 0, 1),
                     (12, 1, 9223372036854776, NULL, NULL, 0, 0, 0), (13, 1, 0, NULL, NULL, 0, 0, 0),
                     (14, 1, 1000, NULL, NULL, 0, 0, NULL), (15, 2, 5000, NULL, NULL, 0, 0, 0);
                 INSERT INTO recipients VALUES (10, 1, 0, 0), (10, 2, 1, 0), (9, 1, 0, 1), (9, 3, 0, 0),
                     (9, 2, 2, 0), (11, 1, 0, 0);",)
            )
            .unwrap();
        let mut helper = fx.start();
        let scope = json!({"mailbox":[work_pick()]});
        assert_eq!(
            list_pages(
                &mut helper,
                Token::Mail,
                json!({"mailbox":inbox,"limit":2}),
                &scope
            ),
            [vec!["10", "9"], vec!["14", "12"], vec!["13"]]
        );
        let first = helper.call(
            Token::Mail,
            "messages.list",
            json!({"mailbox":inbox,"limit":2}),
            scope.clone(),
        );
        let one = json!({"name":null,"address":"one@example.test"});
        let two = json!({"name":"Two","address":"two@example.test"});
        let three = json!({"name":null,"address":"three@example.test"});
        let items = &first["value"]["items"];
        assert_eq!(items[0]["to"], json!([one]));
        assert_eq!(items[0]["cc"], json!([two]));
        assert_eq!(items[1]["to"], json!([three, one]));
        assert_eq!(items[1]["cc"], json!([]));
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                json!({"id":"11"}),
                scope.clone()
            ),
            json!({"type":"error","code":"ability_item_not_found"})
        );
        helper.close();
    }

    #[test]
    fn mail_page_bounds_to_and_cc_before_sorting_full_summaries() {
        let fx = Fixture::new();
        register_mail_accounts(&fx);
        let inbox = format!("imap://{WORK}/Inbox");
        let db = fx.database(MAIL_DB, Token::Mail);
        let cap = cerebellum_ability::caps::ADDRESS_ENTRIES;
        db.execute_batch(&format!(
            "INSERT INTO mailboxes VALUES (1, 'imap://{WORK}/Inbox');
             INSERT INTO messages VALUES (1, 1, 1000, NULL, 1, 0, 0, 0);
             INSERT INTO subjects VALUES (1, hex(zeroblob(8192)));
             INSERT INTO addresses VALUES (1, NULL, NULL);
             INSERT INTO recipients VALUES (1, 1, 0, -1), (1, 1, 1, -1);
             CREATE INDEX recipients_message_type_position ON recipients(message, type, position);",
        ))
        .unwrap();
        for i in 0..(cap + 20) {
            let position = i64::try_from(i).unwrap();
            let address = format!("recipient-{i}@example.test");
            db.execute(
                "INSERT INTO addresses VALUES (?1, ?2, NULL)",
                (position + 2, address),
            )
            .unwrap();
            db.execute(
                "INSERT INTO recipients VALUES (1, ?1, 0, ?2), (1, ?1, 1, ?2), (1, ?1, 2, ?2)",
                (position + 2, position),
            )
            .unwrap();
        }
        let mut statement = db.prepare(manifest::MAIL_PAGE_IN_MAILBOX).unwrap();
        let mut rows = statement
            .query((
                &inbox,
                None::<i64>,
                0,
                None::<i64>,
                None::<String>,
                2,
                i64::try_from(cap + 1).unwrap(),
            ))
            .unwrap();
        let mut count = 0;
        while rows.next().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(
            count,
            2 * (cap + 1),
            "SQL must bound fan-out before returning rows"
        );
        drop(rows);
        drop(statement);
        drop(db);

        let mut helper = fx.start();
        let reply = helper.call(
            Token::Mail,
            "messages.list",
            json!({"mailbox":inbox,"limit":1}),
            json!({"mailbox":[work_pick()]}),
        );
        let item = &reply["value"]["items"][0];
        for field in ["to", "cc"] {
            let list = item[field].as_array().unwrap();
            assert_eq!(list.len(), cap);
            assert_eq!(list[0]["address"], "recipient-0@example.test");
            assert_eq!(
                list[cap - 1]["address"],
                format!("recipient-{}@example.test", cap - 1)
            );
        }
        assert_eq!(item["truncated"], json!(["to", "cc"]));
        helper.close();
    }

    #[test]
    fn a_list_page_never_reads_rows_beyond_its_limit_and_one_lookahead() {
        // The oldest row of each store holds a value its reader refuses. A
        // page of two reads three rows, so that row is never read.
        let fx = Fixture::new();
        register_mail_accounts(&fx);
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(
                "INSERT INTO chat VALUES (1, 'c', NULL, 'fallback', 'SMS');
                 INSERT INTO message VALUES (1, 'm4', 4000000000, 0, NULL, 'x', NULL),
                    (2, 'm3', 3000000000, 0, NULL, 'x', NULL), (3, 'm2', 2000000000, 0, NULL, 'x', NULL),
                    (4, 'm1', 1000000000, 'not a flag', NULL, 'x', NULL);
                 INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (1, 3), (1, 4);",
            )
            .unwrap();
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch(&format!(
                "INSERT INTO mailboxes VALUES (1, 'imap://{WORK}/Inbox');
                 INSERT INTO messages VALUES (4, 1, 4000, NULL, NULL, 0, 0, 0),
                     (3, 1, 3000, NULL, NULL, 0, 0, 0), (2, 1, 2000, NULL, NULL, 0, 0, 0),
                     (1, 1, 1000, NULL, NULL, 'not a flag', 0, 0);",
            ))
            .unwrap();
        let mut helper = fx.start();
        let page = helper.call(
            Token::Messages,
            "messages.list",
            json!({"conversation":"c","limit":2}),
            json!({"conversation":["all"]}),
        );
        assert_eq!(page["value"]["items"][1]["id"], "m3", "{page}");
        let page = helper.call(
            Token::Mail,
            "messages.list",
            json!({"mailbox":format!("imap://{WORK}/Inbox"),"limit":2}),
            json!({"mailbox":[work_pick()]}),
        );
        assert_eq!(page["value"]["items"][1]["id"], "3", "{page}");
        helper.close();
    }

    #[test]
    fn mail_get_keeps_index_summary_and_never_uses_another_mailboxs_body() {
        let fx = Fixture::new();
        register_mail_accounts(&fx);
        let a = format!("imap://{WORK}/Inbox");
        fx.database(MAIL_DB, Token::Mail).execute_batch(&format!(
            "INSERT INTO mailboxes VALUES (1, 'imap://{WORK}/Inbox'), (2, 'imap://{GMAIL}/Inbox'),
                                         (3, 'imap://{WORK}/%2E%2E');
             INSERT INTO addresses VALUES (1, 'from@example.test', 'Index Sender'), (2, 'first@example.test', NULL),
                 (3, 'second@example.test', 'Second'), (4, 'cc@example.test', NULL), (5, 'bcc@example.test', NULL);
             INSERT INTO subjects VALUES (1, 'Index subject');
             INSERT INTO messages VALUES (2001, 1, 1700, 1, 1, 1, 0, 0), (2002, 2, 1800, NULL, NULL, 0, 1, 0),
                 (3, 1, 1500, NULL, NULL, NULL, NULL, 0), (4, 1, 0, NULL, NULL, NULL, NULL, 0),
                 (5, 1, 0, NULL, NULL, NULL, NULL, 0), (6, 1, 0, NULL, NULL, NULL, NULL, 0),
                 (7, 1, 0, NULL, NULL, NULL, NULL, 0), (8, 1, 0, NULL, NULL, NULL, NULL, 0),
                 (9, 3, 0, NULL, NULL, NULL, NULL, 0);
             INSERT INTO recipients VALUES (2001, 3, 0, 1), (2001, 2, 0, 0), (2001, 4, 1, 0), (2001, 5, 2, 0);",
        )).unwrap();
        let root = fx.home.join("Library/Mail/V10");
        let account_a = root.join(format!(
            "{WORK}/Inbox.mbox/55555555-A000-4000-B000-000000000001/Data"
        ));
        let account_b = root.join(format!(
            "{GMAIL}/Inbox.mbox/55555555-A000-4000-B000-000000000001/Data"
        ));
        let second_a = root.join(format!(
            "{WORK}/Inbox.mbox/55555555-A000-4000-B000-000000000002/Data"
        ));
        for (dir, filename, content) in [
            (&account_a, "2/Messages/2001.emlx", "body for A"),
            (&account_b, "2/Messages/2002.emlx", "body for B"),
            (&account_b, "2/Messages/2001.emlx", "wrong mailbox for A"),
            (&account_a, "2/Messages/2002.emlx", "wrong mailbox for B"),
            (
                &account_a,
                "2/Messages/2001.partial.emlx",
                "ignore this partial",
            ),
            (&account_a, "Messages/3.partial.emlx", "never read this"),
            (
                &account_b,
                "Messages/4.emlx",
                "missing in A, never use this",
            ),
            (&account_a, "Messages/6.emlx", "ambiguous first"),
            (&second_a, "Messages/6.emlx", "ambiguous second"),
        ] {
            let rfc = format!(
                "Subject: not the index subject\r\nFrom: not-index@example.test\r\n\r\n{content}"
            );
            write_emlx(&dir.join(filename), &rfc);
        }
        fs::write(account_a.join("Messages/5.emlx"), "not an emlx frame").unwrap();
        symlink(
            account_b.join("Messages/4.emlx"),
            account_a.join("Messages/7.emlx"),
        )
        .unwrap();
        write_emlx(
            &account_a.join("Messages/8.emlx"),
            "Content-Type: text/html\r\n\r\n<p>not plain</p>",
        );

        let mut helper = fx.start();
        let scope = json!({"mailbox":[work_pick(),gmail_pick()]});
        let expected_a = json!({"id":"2001","mailbox":format!("imap://{WORK}/Inbox"),"date_ms":1700000,
            "from":{"name":"Index Sender","address":"from@example.test"},
            "to":[{"name":null,"address":"first@example.test"},{"name":"Second","address":"second@example.test"}],
            "cc":[{"name":null,"address":"cc@example.test"}],"subject":"Index subject",
            "read":true,"flagged":false,"truncated":[]});
        let listed = host_result(
            &mut helper,
            Token::Mail,
            "messages.list",
            json!({"mailbox":a,"since_ms":1700000}),
            scope.clone(),
        );
        assert_eq!(listed, json!({"items":[expected_a]}));
        let mut expected_get = listed["items"][0].clone();
        expected_get["body"] = json!("body for A");
        expected_get["body_state"] = json!("ok");
        assert_eq!(
            host_result(
                &mut helper,
                Token::Mail,
                "messages.get",
                json!({"id":"2001"}),
                scope.clone()
            ),
            json!({"item":expected_get})
        );
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                json!({"id":"2002"}),
                scope.clone()
            ),
            json!({"type":"result","value":{"item":{"id":"2002","mailbox":format!("imap://{GMAIL}/Inbox"),"date_ms":1800000,
                "from":null,"to":[],"cc":[],"subject":null,"read":false,"flagged":true,
                "body":"body for B","body_state":"ok","truncated":[]}}})
        );
        for (id, mailbox, date, state) in [
            (
                "3",
                format!("imap://{WORK}/Inbox"),
                Some(1500000),
                "not_downloaded",
            ),
            ("4", format!("imap://{WORK}/Inbox"), None, "not_downloaded"),
            ("5", format!("imap://{WORK}/Inbox"), None, "undecodable"),
            ("6", format!("imap://{WORK}/Inbox"), None, "undecodable"),
            ("7", format!("imap://{WORK}/Inbox"), None, "undecodable"),
            ("8", format!("imap://{WORK}/Inbox"), None, "no_plain_text"),
            ("9", format!("imap://{WORK}/%2E%2E"), None, "undecodable"),
        ] {
            assert_eq!(
                helper.call(Token::Mail, "messages.get", json!({"id":id}), scope.clone()),
                json!({"type":"result","value":{"item":{"id":id,"mailbox":mailbox,"date_ms":date,
                    "from":null,"to":[],"cc":[],"subject":null,"read":null,"flagged":null,
                    "body":null,"body_state":state,"truncated":[]}}})
            );
        }
        let not_found = json!({"type":"error","code":"ability_item_not_found"});
        for id in ["2002", "99", "02001"] {
            assert_eq!(
                helper.call(
                    Token::Mail,
                    "messages.get",
                    json!({"id":id}),
                    json!({"mailbox":[work_pick()]})
                ),
                not_found
            );
        }
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.list",
                json!({"mailbox":a}),
                json!({"mailbox":[work_pick(),"missing"]})
            ),
            stale()
        );

        let segment = account_b.join("2");
        let displaced = fx.home.join("outside-body-partition");
        fs::rename(&segment, &displaced).unwrap();
        symlink(displaced, segment).unwrap();
        let reply = helper.call(Token::Mail, "messages.get", json!({"id":"2002"}), scope);
        assert_eq!(reply["value"]["item"]["body"], Value::Null);
        assert_eq!(reply["value"]["item"]["body_state"], "undecodable");
        helper.close();
    }

    fn write_emlx(file: &Path, rfc: &str) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, format!("{}\n{rfc}<plist>not body</plist>", rfc.len())).unwrap();
    }

    const BASE_CHAT: &str = "INSERT INTO chat VALUES (1, 'fixture', NULL, 'fallback', 'SMS');";
    const COMMITTED: &str =
        "INSERT INTO message VALUES (1, 'committed', 0, 0, NULL, 'only in WAL', NULL);
                             INSERT INTO chat_message_join VALUES (1, 1);";

    fn fixture_chat(store: &mut FdaStore) -> Result<Value> {
        store.call(
            Token::Messages,
            "messages.list",
            &json!({"conversation":"fixture"}),
            &json!({"conversation":["all"]}),
            Instant::now() + Duration::from_secs(3),
        )
    }

    fn committed_page() -> Value {
        json!({"items":[{"id":"committed","conversation":"fixture","sent_ms":null,"from_me":false,
            "sender":null,"text":"only in WAL","text_state":"ok","truncated":[],"scope":"all"}]})
    }

    fn assert_error(result: Result<Value>, code: ErrorCode) {
        assert_eq!(json!(result.unwrap_err()), json!(code));
    }

    fn store_bytes(dir: &Path) -> BTreeMap<OsString, Vec<u8>> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect()
    }

    fn identity(path: &Path) -> (u32, u64) {
        let metadata = fs::metadata(path).unwrap();
        assert!(
            !metadata.permissions().readonly(),
            "fixture is not writable: {path:?}"
        );
        (metadata.dev() as u32, metadata.ino())
    }

    type Opens = Rc<RefCell<Vec<SqliteVnodeOpen>>>;

    fn with_sqlite_test(store: &mut FdaStore, test: SqliteOpenTest) -> Opens {
        let opens = test.opens.clone();
        store.test_open = Some(Box::new(move |preflight, deadline| {
            preflight.open_read_only_for_test(deadline, test)
        }));
        opens
    }

    fn assert_opens(opens: Opens, allowed: &[(u32, u64)], required: &[(u32, u64)]) {
        let opens = opens.borrow();
        assert!(
            opens
                .iter()
                .all(|fd| fd.is_read_only() && allowed.contains(&(fd.device, fd.inode))),
            "{opens:?}"
        );
        for &(dev, ino) in required {
            assert!(
                opens.iter().any(|fd| (fd.device, fd.inode) == (dev, ino)),
                "missing {dev}/{ino} in {opens:?}"
            );
        }
    }

    struct WalWriter {
        process: Child,
        output: BufReader<ChildStdout>,
    }

    impl WalWriter {
        fn start(fx: &Fixture) -> Self {
            fx.database(CHAT_DB, Token::Messages)
                .execute_batch(BASE_CHAT)
                .unwrap();
            // SQLite connections in the same process can share file descriptors
            // and locks. Give the fixture writer its own process and locks.
            let mut process = Command::new("/usr/bin/sqlite3")
                .args(["-batch", "-bail", "-init", "/dev/null"])
                .arg(fx.home.join(CHAT_DB))
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let output = BufReader::new(process.stdout.take().unwrap());
            let mut writer = Self { process, output };
            writer.execute(&format!(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;\n{COMMITTED}"
            ));
            writer
        }

        fn execute(&mut self, sql: &str) {
            writeln!(self.process.stdin.as_mut().unwrap(), "{sql}\n.print done").unwrap();
            loop {
                let mut line = String::new();
                assert_ne!(
                    self.output.read_line(&mut line).unwrap(),
                    0,
                    "SQLite fixture writer exited"
                );
                if line.trim_end() == "done" {
                    break;
                }
            }
        }
    }

    impl Drop for WalWriter {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    #[test]
    fn message_reads_from_main_only_and_live_wal_use_only_preflighted_read_only_opens() {
        for wal in [false, true] {
            let fx = Fixture::new();
            let main = fx.home.join(CHAT_DB);
            let dir = main.parent().unwrap();
            let writer = wal.then(|| WalWriter::start(&fx));
            let allowed = if wal {
                assert!(!fs::read(&main)
                    .unwrap()
                    .windows(b"only in WAL".len())
                    .any(|bytes| bytes == b"only in WAL"));
                ["chat.db", "chat.db-wal", "chat.db-shm"]
                    .map(|name| identity(&dir.join(name)))
                    .to_vec()
            } else {
                fx.database(CHAT_DB, Token::Messages)
                    .execute_batch(&format!("{BASE_CHAT}\n{COMMITTED}"))
                    .unwrap();
                vec![identity(&main)]
            };
            let before = store_bytes(dir);
            let mut store = fx.store();
            let opens = with_sqlite_test(&mut store, SqliteOpenTest::default());
            assert_eq!(fixture_chat(&mut store).unwrap(), committed_page());
            assert_opens(opens, &allowed, &allowed);
            assert_eq!(store_bytes(dir), before);

            if let Some(mut writer) = writer {
                writer.execute(
                    "BEGIN IMMEDIATE;
                    INSERT INTO message VALUES (2, 'uncommitted', 0, 0, NULL, 'hidden', NULL);
                    INSERT INTO chat_message_join VALUES (1, 2);",
                );
                let before = store_bytes(dir);
                let opens = with_sqlite_test(&mut store, SqliteOpenTest::default());
                assert_eq!(fixture_chat(&mut store).unwrap(), committed_page());
                assert_opens(opens, &allowed, &allowed);
                assert_eq!(store_bytes(dir), before);
            }
        }
    }

    #[test]
    fn missing_or_symlinked_wal_sidecar_never_opens_sqlite() {
        for sidecar in ["chat.db-wal", "chat.db-shm"] {
            let fx = Fixture::new();
            let _writer = WalWriter::start(&fx);
            let main = fx.home.join(CHAT_DB);
            let dir = main.parent().unwrap();
            let missing = dir.join(sidecar);
            let displaced = fx.home.join("outside-sidecar");
            fs::rename(&missing, &displaced).unwrap();
            let before = store_bytes(dir);
            let outside = fs::read(&displaced).unwrap();
            let mut store = fx.store();
            let opens = with_sqlite_test(&mut store, SqliteOpenTest::default());
            assert_error(fixture_chat(&mut store), FAILED);
            assert!(store.test_open.is_some());
            assert!(opens.borrow().is_empty());
            assert_eq!(store_bytes(dir), before);

            symlink(&displaced, &missing).unwrap();
            assert_error(fixture_chat(&mut store), FAILED);
            assert!(store.test_open.is_some());
            assert!(opens.borrow().is_empty());
            assert_eq!(fs::read_link(&missing).unwrap(), displaced);
            fs::remove_file(missing).unwrap();
            assert_eq!(store_bytes(dir), before);
            assert_eq!(fs::read(displaced).unwrap(), outside);
        }
    }

    #[test]
    fn losing_wal_files_after_preflight_never_recreates_them_or_reads_main_only() {
        for at_wal_access in [false, true] {
            let fx = Fixture::new();
            let _writer = WalWriter::start(&fx);
            let main = fx.home.join(CHAT_DB);
            let dir = main.parent().unwrap();
            let wal = dir.join("chat.db-wal");
            let shm = dir.join("chat.db-shm");
            let identities = [identity(&main), identity(&wal), identity(&shm)];
            let mut before = store_bytes(dir);
            before.remove(OsStr::new("chat.db-wal")).unwrap();
            if !at_wal_access {
                before.remove(OsStr::new("chat.db-shm")).unwrap();
            }
            let mut store = fx.store();
            let test = SqliteOpenTest::default();
            let opens = test.opens.clone();
            store.test_open = Some(Box::new(move |preflight, deadline| {
                let mut test = test;
                if at_wal_access {
                    test.before_wal_access = Some(Box::new(move || fs::remove_file(wal)));
                } else {
                    fs::remove_file(wal).unwrap();
                    fs::remove_file(shm).unwrap();
                }
                preflight.open_read_only_for_test(deadline, test)
            }));
            assert_error(fixture_chat(&mut store), FAILED);
            assert_opens(opens, &identities, &identities[..1]);
            assert_eq!(store_bytes(dir), before);
        }
    }

    #[test]
    fn growing_wal_after_preflight_refuses_the_read_without_rows() {
        let fx = Fixture::new();
        drop(WalWriter::start(&fx));
        let wal = fx.home.join("Library/Messages/chat.db-wal");
        let original_len = fs::metadata(&wal).unwrap().len();
        let oversized_len = 64 * 1024 * 1024 + 1;
        let mut store = fx.store();
        assert_eq!(fixture_chat(&mut store).unwrap(), committed_page());

        let path = wal.clone();
        let opens = with_sqlite_test(
            &mut store,
            SqliteOpenTest {
                before_wal_access: Some(Box::new(move || {
                    assert!(original_len < oversized_len);
                    fs::OpenOptions::new()
                        .write(true)
                        .open(path)?
                        .set_len(oversized_len)
                })),
                ..Default::default()
            },
        );
        assert_error(fixture_chat(&mut store), FAILED);
        assert_eq!(fs::metadata(&wal).unwrap().len(), oversized_len);
        let identities = [
            identity(&fx.home.join(CHAT_DB)),
            identity(&wal),
            identity(&fx.home.join("Library/Messages/chat.db-shm")),
        ];
        assert_opens(opens, &identities, &identities[..2]);
    }

    #[test]
    fn deadline_during_private_wal_index_recovery_is_a_source_timeout() {
        let fx = Fixture::new();
        drop(WalWriter::start(&fx));
        let mut store = fx.store();
        let frame_read = Rc::new(Cell::new(false));
        let reached = Rc::clone(&frame_read);
        store.test_open = Some(Box::new(move |preflight, deadline| {
            preflight.open_read_only_for_test(
                deadline,
                SqliteOpenTest {
                    // Let SQLite read the header, then advance only the WAL read
                    // callback's clock at the first frame. The outer SQL deadline
                    // could otherwise hide a missing check by refusing the result later.
                    wal_read_now: Some(Box::new(move |offset| {
                        if offset == 0 {
                            Instant::now()
                        } else {
                            reached.set(true);
                            deadline
                        }
                    })),
                    ..Default::default()
                },
            )
        }));
        assert_error(fixture_chat(&mut store), ErrorCode::AbilitySourceTimeout);
        assert!(frame_read.get(), "SQLite did not begin reading WAL frames");
    }

    #[test]
    fn replacing_an_intermediate_directory_after_preflight_refuses_the_replacement() {
        let fx = Fixture::new();
        let main = fx.home.join(MAIL_DB);
        let dir = main.parent().unwrap();
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch(
                "INSERT INTO mailboxes VALUES (1, 'imap://fixture/INBOX');
             INSERT INTO messages VALUES (1, 1, 0, NULL, NULL, 0, 0, 0);",
            )
            .unwrap();
        let original_id = identity(&main);
        let original = store_bytes(dir);
        let replacement_path = fx.home.join("replacement/MailData/Envelope Index");
        fx.database("replacement/MailData/Envelope Index", Token::Mail)
            .execute_batch(
                "INSERT INTO mailboxes VALUES (1, 'imap://fixture/INBOX');
             INSERT INTO messages VALUES (2, 1, 0, NULL, NULL, 0, 0, 0);",
            )
            .unwrap();
        let replacement_id = identity(&replacement_path);
        let replacement_dir = replacement_path.parent().unwrap();
        let replacement = store_bytes(replacement_dir);
        let detached = fx.home.join("detached");
        let mut store = fx.store();
        let test = SqliteOpenTest::default();
        let opens = test.opens.clone();
        let (old, new, detached_dir) = (
            dir.to_path_buf(),
            replacement_dir.to_path_buf(),
            detached.clone(),
        );
        store.test_open = Some(Box::new(move |preflight, deadline| {
            fs::rename(&old, detached_dir).unwrap();
            fs::rename(new, old).unwrap();
            preflight.open_read_only_for_test(deadline, test)
        }));
        assert_error(
            store.call(
                Token::Mail,
                "messages.list",
                &json!({"mailbox":"imap://fixture/INBOX"}),
                &json!({"mailbox":["fixture"]}),
                Instant::now() + Duration::from_secs(3),
            ),
            FAILED,
        );
        // The changed name must now be refused before SQLite opens a descriptor.
        assert_ne!(replacement_id, original_id);
        assert!(opens.borrow().is_empty());
        assert_eq!(store_bytes(dir), replacement);
        assert_eq!(store_bytes(&detached), original);
    }

    #[test]
    fn persistent_sqlite_busy_or_locked_times_out_but_readonly_cantinit_fails() {
        let fx = Fixture::new();
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(BASE_CHAT)
            .unwrap();
        let main = fx.home.join(CHAT_DB);
        let dir = main.parent().unwrap();
        let before = store_bytes(dir);
        let mut store = fx.store();
        for (injected, expected) in [
            (SqliteOpenResult::Busy, ErrorCode::AbilitySourceTimeout),
            (SqliteOpenResult::Locked, ErrorCode::AbilitySourceTimeout),
            (SqliteOpenResult::ReadOnlyCantInit, FAILED),
        ] {
            let opens = with_sqlite_test(
                &mut store,
                SqliteOpenTest {
                    open_result: Some(injected),
                    ..Default::default()
                },
            );
            assert_error(fixture_chat(&mut store), expected);
            assert!(store.test_open.is_none());
            assert!(opens.borrow().is_empty());
            assert_eq!(store_bytes(dir), before);
        }
    }

    #[test]
    fn fda_calls_refuse_symlinks_below_home_but_accept_a_symlinked_home_prefix() {
        let fx = Fixture::new();
        fx.database(CHAT_DB, Token::Messages)
            .execute_batch(&format!("{BASE_CHAT}\n{COMMITTED}"))
            .unwrap();
        fx.database(MAIL_DB, Token::Mail)
            .execute_batch("INSERT INTO mailboxes VALUES (1, 'imap://fixture/INBOX');")
            .unwrap();
        for (link, token, arg, bound) in [
            ("Library", Token::Messages, "fixture", "fixture"),
            ("Library/Messages", Token::Messages, "fixture", "fixture"),
            (CHAT_DB, Token::Messages, "fixture", "fixture"),
            (
                "Library/Mail/V10",
                Token::Mail,
                "imap://fixture/INBOX",
                "fixture",
            ),
            (
                "Library/Mail/V10/MailData",
                Token::Mail,
                "imap://fixture/INBOX",
                "fixture",
            ),
        ] {
            let path = fx.home.join(link);
            let outside = fx.home.join("displaced");
            fs::rename(&path, &outside).unwrap();
            symlink(&outside, &path).unwrap();
            let mut helper = fx.start();
            let key = token.info().scope_key;
            let pick = if token == Token::Messages {
                "all"
            } else {
                bound
            };
            assert_eq!(
                helper.call(
                    token,
                    "messages.list",
                    json!({(key):arg}),
                    json!({(key):[pick]})
                ),
                failure(),
                "{link}"
            );
            helper.close();
            fs::remove_file(&path).unwrap();
            fs::rename(outside, path).unwrap();
        }

        let real = fx.home.join("real/home");
        fs::create_dir_all(&real).unwrap();
        fs::rename(fx.home.join("Library"), real.join("Library")).unwrap();
        symlink(fx.home.join("real"), fx.home.join("prefix")).unwrap();
        let mut helper = fx.start_with_anchor(fx.home.join("prefix/home"));
        assert_eq!(
            helper.call(
                Token::Messages,
                "messages.list",
                json!({"conversation":"fixture"}),
                json!({"conversation":["all"]})
            ),
            json!({"type":"result","value":committed_page()})
        );
        helper.close();
    }
}
