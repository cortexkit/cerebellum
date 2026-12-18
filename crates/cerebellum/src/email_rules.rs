//! Durable Apple Mail rules, shared by send authorization and Permissions.

use std::collections::{HashMap, HashSet};

use cerebellum_ability::app_command::address_parts;
use cerebellum_core::format_floor::DurableFormat;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

#[allow(dead_code, reason = "the Apple Mail worker attaches separately")]
pub(crate) mod matching;
mod scope;
mod storage;

#[cfg(test)]
mod tests;

#[allow(
    unused_imports,
    reason = "the Apple Mail management writer attaches separately"
)]
pub(crate) use scope::ScopeError;
pub(crate) use scope::{ComputerId, RecipientScope};
use storage::Storage;

pub(crate) const FORMAT: DurableFormat = DurableFormat::new("email-rules", 1);
const FILE: &str = "email-rules.json";
const PREFIX: &str = "email_rule_";

pub(crate) fn is_rule_id(id: &str) -> bool {
    id.starts_with(PREFIX)
}

fn hex128(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn random_id(prefix: &str) -> Result<String, Error> {
    use std::fmt::Write as _;
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| Error::Unavailable)?;
    let mut id = String::with_capacity(prefix.len() + 32);
    id.push_str(prefix);
    for byte in bytes {
        write!(id, "{byte:02x}").expect("writing to String cannot fail");
    }
    Ok(id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Effect {
    Allow,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Method {
    AppleMail,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    pub(crate) mail_account_id: String,
    pub(crate) address: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub(crate) rule_id: String,
    pub(crate) agent_id: String,
    pub(crate) computer: ComputerId,
    pub(crate) method: Method,
    pub(crate) account: Account,
    pub(crate) from: Vec<String>,
    pub(crate) recipients: RecipientScope,
    pub(crate) effect: Effect,
    pub(crate) created_at: u64,
}

impl Rule {
    fn valid(&self) -> bool {
        self.rule_id.strip_prefix(PREFIX).is_some_and(hex128)
            && !self.agent_id.is_empty()
            && self.computer.valid()
            && !self.account.mail_account_id.is_empty()
            && self.from.first() == Some(&self.account.address)
            && valid_unique_addresses(&self.from, &mut HashSet::new())
            && self.recipients.canonical()
    }
}

fn valid_unique_addresses<'a>(
    addresses: &'a [String],
    seen: &mut HashSet<(&'a str, String)>,
) -> bool {
    !addresses.is_empty()
        && addresses.iter().all(|address| {
            address_parts(address)
                .is_some_and(|(local, domain)| seen.insert((local, domain.to_ascii_lowercase())))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "the management writer attaches separately")]
pub(crate) enum Error {
    Unavailable,
    RuleUnknown,
    Stopped,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "the management writer attaches separately")]
pub(crate) struct ReviewedAccount {
    pub(crate) mail_account_id: String,
    pub(crate) addresses: Vec<String>,
}

#[allow(dead_code, reason = "the management writer attaches separately")]
pub(crate) struct Add<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) computer: &'a ComputerId,
    pub(crate) accounts: &'a [ReviewedAccount],
    pub(crate) recipients: &'a RecipientScope,
    pub(crate) effect: Effect,
    pub(crate) replaces: Option<&'a str>,
}

#[derive(Default)]
struct State {
    memory: Vec<Rule>,
    reviews: HashMap<String, matching::PendingReview>,
}

pub(crate) struct Store {
    storage: Storage,
    state: Mutex<State>,
}

impl Default for Store {
    fn default() -> Self {
        Self::new(Storage::Memory)
    }
}

impl Store {
    fn new(storage: Storage) -> Self {
        Self {
            storage,
            state: Mutex::default(),
        }
    }

    pub(crate) fn production() -> Self {
        let storage = cerebellum_core::journal::journal_data_path(FILE)
            .map(Storage::governing)
            .unwrap_or(Storage::Unavailable);
        Self::new(storage)
    }

    #[cfg(test)]
    pub(crate) fn isolated_disk(path: std::path::PathBuf) -> Self {
        use cerebellum_core::format_floor::{FormatFloor, FORMAT_FLOOR_FILE};
        let floor = FormatFloor::at(path.with_file_name(FORMAT_FLOOR_FILE));
        Self::new(Storage::Filesystem { path, floor })
    }

    pub(crate) async fn list(&self, agent: Option<&str>) -> Result<Vec<Rule>, Error> {
        let state = self.state.lock().await;
        let (mut rows, _) = self.storage.read(&state.memory)?;
        if let Some(agent) = agent {
            rows.retain(|row| row.agent_id == agent);
        }
        Ok(rows)
    }

    #[allow(dead_code, reason = "the management writer attaches separately")]
    pub(crate) async fn replacement_effect(
        &self,
        agent_id: &str,
        id: &str,
    ) -> Result<Effect, Error> {
        self.list(Some(agent_id))
            .await?
            .into_iter()
            .find(|row| row.rule_id == id)
            .map(|row| row.effect)
            .ok_or(Error::RuleUnknown)
    }

    #[allow(dead_code, reason = "the management writer attaches separately")]
    pub(crate) async fn add(
        &self,
        add: Add<'_>,
        request_live: impl FnOnce() -> bool,
    ) -> Result<Vec<Rule>, Error> {
        let mut state = self.state.lock().await;
        let read = self.storage.read(&state.memory);
        if !request_live() {
            return Err(Error::Stopped);
        }
        let (mut rows, present) = read?;
        let replaced = add
            .replaces
            .map(|id| {
                rows.iter()
                    .position(|row| row.rule_id == id && row.agent_id == add.agent_id)
                    .ok_or(Error::RuleUnknown)
            })
            .transpose()?;
        let mut addresses = HashSet::new();
        let mut accounts = HashSet::new();
        if add.accounts.is_empty()
            || !add.accounts.iter().all(|account| {
                accounts.insert(&account.mail_account_id)
                    && valid_unique_addresses(&account.addresses, &mut addresses)
            })
        {
            return Err(Error::Unavailable);
        }

        let created_at = crate::wall_clock_ms();
        let mut created = Vec::with_capacity(add.accounts.len());
        for account in add.accounts {
            let row = Rule {
                rule_id: random_id(PREFIX)?,
                agent_id: add.agent_id.into(),
                computer: add.computer.clone(),
                method: Method::AppleMail,
                account: Account {
                    mail_account_id: account.mail_account_id.clone(),
                    address: account.addresses[0].clone(),
                },
                from: account.addresses.clone(),
                recipients: add.recipients.clone(),
                effect: add.effect,
                created_at,
            };
            if !row.valid()
                || rows
                    .iter()
                    .chain(&created)
                    .any(|existing| existing.rule_id == row.rule_id)
            {
                return Err(Error::Unavailable);
            }
            created.push(row);
        }
        let replaced = replaced.map(|index| rows.remove(index));
        rows.extend(created.iter().cloned());
        self.storage.write(&mut state.memory, rows, present)?;
        for row in created.iter().chain(replaced.as_ref()) {
            state.withdraw_reviews(row);
        }
        Ok(created)
    }

    pub(crate) async fn revoke(&self, id: &str) -> Result<bool, Error> {
        let mut state = self.state.lock().await;
        let (mut rows, present) = self.storage.read(&state.memory)?;
        let Some(index) = rows.iter().position(|row| row.rule_id == id) else {
            return Ok(false);
        };
        let removed = rows.remove(index);
        self.storage.write(&mut state.memory, rows, present)?;
        state.withdraw_reviews(&removed);
        Ok(true)
    }
}
