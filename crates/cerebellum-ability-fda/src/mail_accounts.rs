//! Optional display metadata for the Mail accounts in one mailbox listing.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    time::Instant,
};

use cerebellum_ability::{
    label::{clean_mail_label, ANOTHER_MAIL_ACCOUNT},
    mailboxes::account_id,
    page::ScopeChoice,
};
use cerebellum_macos::ability_store::{
    SqlitePreflight, SqliteReader, SqliteResult, SqliteRow, StoreDirectory,
};

use super::{
    borrowed_text, in_snapshot, mail_account_addresses, manifest, sql_error, Result, FAILED,
};

const ACCOUNTS_DB: &str = "Library/Accounts/Accounts4.sqlite";
const ACCOUNT_BY_IDENTIFIER: &str = "SELECT a.ZACCOUNTDESCRIPTION, a.ZUSERNAME, a.ZPARENTACCOUNT
     FROM main.ZACCOUNT a WHERE a.ZIDENTIFIER = ?1 COLLATE NOCASE LIMIT 2";
const PARENT_DESCRIPTION: &str = "SELECT parent.ZACCOUNTDESCRIPTION
    FROM main.ZACCOUNT AS parent WHERE parent.Z_PK = ?1 LIMIT 2";

#[derive(Default)]
struct Metadata {
    name: Option<String>,
    address: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct DisplayAccount {
    pub name: String,
    address: Option<String>,
    shared_name: bool,
}

impl DisplayAccount {
    pub fn disambiguating_address(&self) -> Option<&str> {
        self.address
            .as_deref()
            .filter(|address| self.shared_name && *address != self.name)
    }
}

pub(super) struct MailboxLabels {
    pub id: String,
    pub title: String,
    pub account: DisplayAccount,
}

pub(super) fn choices(
    home: &StoreDirectory,
    mail_root: &StoreDirectory,
    ids: Vec<String>,
    deadline: Instant,
) -> Result<Vec<ScopeChoice>> {
    let rows = labels(home, mail_root, ids, deadline)?;
    let mut accounts = BTreeMap::new();
    let mut choices = Vec::with_capacity(rows.len());
    for row in rows {
        let detail = row.account.disambiguating_address().map(str::to_owned);
        if let Some(id) = account_id(&row.id) {
            accounts.entry(id.clone()).or_insert_with(|| ScopeChoice {
                id,
                label: row.account.name.clone(),
                account: None,
                kind: None,
                detail: row.account.address.clone(),
            });
        }
        choices.push(ScopeChoice {
            id: row.id,
            label: row.title,
            account: Some(row.account.name),
            kind: None,
            detail,
        });
    }
    choices.extend(accounts.into_values());
    Ok(choices)
}

pub(super) fn labels(
    home: &StoreDirectory,
    mail_root: &StoreDirectory,
    ids: Vec<String>,
    deadline: Instant,
) -> Result<Vec<MailboxLabels>> {
    let rows = ids
        .iter()
        .map(|id| manifest::mailbox_label_parts(id).ok_or(FAILED))
        .collect::<Result<Vec<_>>>()?;
    // Account labels ignore the case of the UUID. Mailbox IDs never change.
    let mut accounts: BTreeMap<_, _> = rows
        .iter()
        .filter_map(|(_, key)| key.clone().map(|key| (key, DisplayAccount::default())))
        .collect();
    // Both label lookups are optional. Reserve half the remaining time to
    // build and send the list even when a database is locked or slow.
    let now = Instant::now();
    let lookup_deadline = now + deadline.saturating_duration_since(now) / 2;
    let mut details =
        metadata(home, accounts.keys().map(String::as_str), lookup_deadline).unwrap_or_default();
    let unnamed_keys = accounts.keys().filter(|key| {
        !key.is_empty()
            && details
                .get(*key)
                .is_none_or(|known| known.name.is_none() && known.address.is_none())
    });
    for (key, address) in mail_account_addresses::lookup(mail_root, unnamed_keys, lookup_deadline) {
        details.entry(key).or_default().address = Some(address);
    }
    let mut names = HashMap::new();
    let mut unnamed = 0;
    for (key, account) in &mut accounts {
        let Metadata { name, address } = details.remove(key).unwrap_or_default();
        if let Some(name) = name.or_else(|| address.clone()) {
            *names.entry(name.clone()).or_insert(0) += 1;
            account.address = address;
            account.name = name;
        } else {
            unnamed += 1;
        }
    }
    let mut next_unnamed = 1;
    for account in accounts.values_mut() {
        if account.name.is_empty() {
            account.name = if unnamed == 1 {
                ANOTHER_MAIL_ACCOUNT.into()
            } else {
                format!("{ANOTHER_MAIL_ACCOUNT} {next_unnamed}")
            };
            next_unnamed += 1;
        } else {
            account.shared_name = names[&account.name] > 1;
        }
    }
    Ok(ids
        .into_iter()
        .zip(rows)
        .map(|(id, (title, key))| {
            let account = match key {
                None => DisplayAccount {
                    name: "On My Mac".into(),
                    ..DisplayAccount::default()
                },
                Some(key) => accounts[&key].clone(),
            };
            MailboxLabels { id, title, account }
        })
        .collect())
}

fn metadata<'a>(
    home: &StoreDirectory,
    keys: impl Iterator<Item = &'a str>,
    deadline: Instant,
) -> Option<HashMap<String, Metadata>> {
    let mut keys = keys.filter(|key| !key.is_empty()).peekable();
    keys.peek()?;
    if Instant::now() >= deadline {
        return None;
    }
    let reader = SqlitePreflight::read(home, Path::new(ACCOUNTS_DB))
        .ok()?
        .open_read_only(deadline)
        .ok()?;
    in_snapshot(&reader, || {
        let mut table = false;
        reader
            .query(
                "SELECT 1 FROM main.sqlite_schema WHERE name = 'ZACCOUNT' COLLATE NOCASE
             AND type = 'table' AND sql LIKE 'CREATE TABLE %'",
                [],
                |_| {
                    table = true;
                    Ok(())
                },
            )
            .map_err(sql_error)?;
        // A view could read other tables in the accounts database.
        if !table {
            return Err(FAILED);
        }
        let mut details = HashMap::new();
        for key in keys {
            if let Some(row) = account_metadata(&reader, key).map_err(sql_error)? {
                details.insert(key.to_owned(), row);
            }
        }
        Ok(details)
    })
    .ok()
}

fn account_metadata(reader: &SqliteReader, key: &str) -> SqliteResult<Option<Metadata>> {
    let mut matched = 0;
    let mut account = Metadata::default();
    let mut parent = None;
    reader.query(ACCOUNT_BY_IDENTIFIER, [key], |row| {
        matched += 1;
        if matched == 1 {
            account.name = account_text(row, 0, key)?;
            account.address = account_text(row, 1, key)?;
            if account.name.is_none() {
                parent = row.get::<_, Option<i64>>(2)?;
            }
        }
        Ok(())
    })?;
    if matched != 1 {
        return Ok(None);
    }
    if let Some(parent) = parent {
        matched = 0;
        reader.query(PARENT_DESCRIPTION, [parent], |row| {
            matched += 1;
            if matched == 1 {
                account.name = account_text(row, 0, key)?;
            }
            Ok(())
        })?;
        if matched != 1 {
            account.name = None;
        }
    }
    Ok(Some(account))
}

fn account_text(row: &SqliteRow<'_>, index: usize, key: &str) -> SqliteResult<Option<String>> {
    Ok(borrowed_text(row, index)?
        .and_then(clean_mail_label)
        .filter(|text| !text.eq_ignore_ascii_case(key)))
}
