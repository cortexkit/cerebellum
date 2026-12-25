//! Durable Apple Mail rules, shared by send authorization and Permissions.

use std::collections::{HashMap, HashSet};

use cerebellum_ability::app_command::{address_eq, address_parts};
use cerebellum_core::format_floor::DurableFormat;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::mail_handoffs::{Drain, Settlement};
use crate::mail_leftovers::Leftovers;
use crate::mail_replies::MailReplies;
use crate::mail_restart::MailRestarts;

mod computer;
mod deleted;
#[allow(dead_code, reason = "Send runs on macOS and in reviewed worker tests")]
pub(crate) mod from_card;
#[allow(dead_code, reason = "Send runs on macOS and in reviewed worker tests")]
pub(crate) mod matching;
mod scope;
pub(crate) mod shared;
mod storage;

#[cfg(test)]
mod tests;

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
pub(crate) use computer::computer_self_on;
pub(crate) use computer::{computer_self, ComputerReader};
#[cfg(test)]
pub(crate) use scope::SPELLINGS;
pub(crate) use scope::{ComputerId, RecipientScope, ScopeError};
#[cfg(all(test, unix))]
pub(crate) use storage::fail_next_directory_sync;
use storage::Storage;

/// The highest version that this build reads. The two have the same members.
///
/// Version 2 only keeps older builds out: they know no "Don't allow" that counts on
/// several computers, so they would send what a rule in this file allows. A build that
/// can't read the file sends nothing. The file stays at version 1, open to older
/// builds, until the first such "Don't allow" is saved.
pub(crate) const FORMAT: DurableFormat = DurableFormat::new("email-rules", 2);
const FIRST_VERSION: u64 = 1;
pub(crate) const AUTOMATION_PERMISSION_REMEDY: &str = "Alfonso needs permission to control Mail. If macOS asks, choose Allow. Otherwise, check System Settings → Privacy & Security → Automation. If Mail is listed under Browser and Computer Use or ck-cerebellum, turn it on.";
pub(crate) const FILE: &str = "email-rules.json";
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

async fn settle(drain: Drain) -> Result<(), Error> {
    match drain.wait().await {
        Settlement::Settled => Ok(()),
        Settlement::Unsettled => Err(Error::HandoffOutstanding),
    }
}

/// Whether a rule lets an agent send or blocks it.
///
/// A rule's effect never changes once the rule is written: `Store::add` only
/// writes rows under fresh random ids (an id already present is refused), a
/// replacement removes the old row and writes new ids, and nothing else
/// rewrites a stored row. So a rule id names one effect for its whole life,
/// and a check that reads the effect of an id stays true for as long as that
/// id is present. Code that edits a stored row in place would break this.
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

    /// Whether what this rule says is about exactly these recipients, and about no sending
    /// address that isn't in `accounts`. A rule can name fewer of them.
    pub(crate) fn is_within(
        &self,
        accounts: &[ReviewedAccount],
        recipients: &RecipientScope,
    ) -> bool {
        let named = |from: &String| {
            let mut addresses = accounts.iter().flat_map(|account| &account.addresses);
            addresses.any(|address| address_eq(address, from))
        };
        self.recipients.is_same_as(recipients) && self.from.iter().all(named)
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

/// Whether the person passed the device check before asking to remove a rule.
/// Removing a Block rule (a "Don't allow" rule) can widen access, so it needs
/// the check. Allow rules are removed either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DenialCheck {
    Device,
    #[default]
    Absent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Removal {
    Removed,
    NotFound,
    /// Nothing to remove now, but this process removed the rule while a Send
    /// it allowed was outstanding, so that removal may still be unconfirmed.
    RemovedEarlier,
    /// A Block rule was kept because the request carried no device check.
    KeptDenial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Unavailable,
    RuleUnknown,
    Stopped,
    /// The change is saved and refuses new sends, but a Send it withdraws is
    /// still being handed to Apple Mail, or that call has just timed out.
    HandoffOutstanding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AddError {
    Normal(Error),
    SaveUnconfirmed,
}

impl From<Error> for AddError {
    fn from(error: Error) -> Self {
        Self::Normal(error)
    }
}

impl AddError {
    fn ordinary(self) -> Error {
        match self {
            Self::Normal(error) => error,
            Self::SaveUnconfirmed => Error::Unavailable,
        }
    }
}

#[derive(Debug)]
pub(crate) struct ReviewedAccount {
    pub(crate) mail_account_id: String,
    pub(crate) addresses: Vec<String>,
}

/// One of the accounts Mail has right now.
#[derive(Clone, Copy)]
pub(crate) struct LiveAccount<'a> {
    pub(crate) id: &'a str,
    pub(crate) enabled: bool,
    pub(crate) addresses: &'a [String],
}

impl ReviewedAccount {
    /// The reviewed addresses a rule can't be saved for any more: the account
    /// is gone, disabled or no longer has the address, or another account has
    /// it too. Every way to save a rule makes this one comparison.
    pub(crate) fn changed_addresses<'a>(&'a self, accounts: &[LiveAccount<'_>]) -> Vec<&'a String> {
        let has = |account: &LiveAccount<'_>, address: &str| {
            account
                .addresses
                .iter()
                .any(|candidate| address_eq(address, candidate))
        };
        self.addresses
            .iter()
            .filter(|address| {
                let owned = accounts
                    .iter()
                    .find(|account| account.id == self.mail_account_id && account.enabled)
                    .is_some_and(|account| has(account, address));
                !owned
                    || accounts
                        .iter()
                        .any(|account| account.id != self.mail_account_id && has(account, address))
            })
            .collect()
    }
}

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
    // Keep the safe rows even if a failed cleanup already removed the pending
    // file. No send may use the primary rules until recovery is durable.
    recovery: Option<Vec<Rule>>,
    reviews: HashMap<String, matching::PendingReview>,
    /// Ids of the rules removed while a Send they allowed was outstanding. Rule
    /// ids are never reused, so an id stays true for as long as this process.
    removed_during_send: HashSet<String>,
    /// The signed permissions that the person took back before they could count, while an
    /// email that they had approved with them was on its way.
    taken_back: HashSet<String>,
    /// Agents that no longer exist. No rule is saved for them, and none that
    /// they still have allows an email.
    ended: crate::deleted_fonso::EndedAgents,
    /// What signed records allow and refuse here. [`Storage::write`] takes only a
    /// list of rules, so none of it can be written into their file.
    shared: shared::Shared,
}

pub(crate) struct Store {
    storage: std::sync::Arc<Storage>,
    /// Taken before every lock of the signed records and of the site and app
    /// permissions. `fleet_permissions` has the whole order.
    state: std::sync::Arc<Mutex<State>>,
    pub(crate) handoffs: std::sync::Arc<crate::mail_handoffs::Registry>,
    pub(crate) leftovers: std::sync::Arc<Leftovers>,
    #[cfg_attr(
        not(all(mail_address_reviewed, any(test, mail_command_worker))),
        allow(dead_code, reason = "only a build with the review key can reply")
    )]
    pub(crate) replies: std::sync::Arc<MailReplies>,
    #[cfg_attr(
        not(any(mail_command_worker, all(test, mail_reviewed))),
        allow(dead_code, reason = "only the Mail commands restart Mail")
    )]
    pub(crate) restarts: std::sync::Arc<MailRestarts>,
}

impl Default for Store {
    fn default() -> Self {
        Self::new(Storage::Memory)
    }
}

impl Store {
    fn new(storage: Storage) -> Self {
        let (leftovers, replies, restarts) = match &storage {
            Storage::Memory => Default::default(),
            Storage::Filesystem { path, floor, .. } => (
                Leftovers::beside(path, floor.clone()),
                MailReplies::beside(path, floor.clone()),
                MailRestarts::beside(path, floor.clone()),
            ),
            Storage::Unavailable => (
                Leftovers::unavailable(),
                MailReplies::unavailable(),
                MailRestarts::unavailable(),
            ),
        };
        Self {
            storage: std::sync::Arc::new(storage),
            state: Default::default(),
            handoffs: Default::default(),
            leftovers: std::sync::Arc::new(leftovers),
            replies: std::sync::Arc::new(replies),
            restarts: std::sync::Arc::new(restarts),
        }
    }

    pub(crate) fn production() -> Self {
        let storage = cerebellum_core::journal::journal_data_path(FILE)
            .map(Storage::governing)
            .unwrap_or(Storage::Unavailable);
        Self::new(storage)
    }

    #[cfg(any(test, app_commands_test_support))]
    pub(crate) fn isolated_disk(path: std::path::PathBuf) -> Self {
        use cerebellum_core::format_floor::{FormatFloor, FORMAT_FLOOR_FILE};
        let floor = FormatFloor::at(path.with_file_name(FORMAT_FLOOR_FILE));
        Self::new(Storage::at(path, floor))
    }

    /// The same store once more, for a second owner in a test.
    #[cfg(test)]
    pub(crate) fn same(&self) -> Self {
        Self {
            storage: std::sync::Arc::clone(&self.storage),
            state: std::sync::Arc::clone(&self.state),
            handoffs: std::sync::Arc::clone(&self.handoffs),
            leftovers: std::sync::Arc::clone(&self.leftovers),
            replies: std::sync::Arc::clone(&self.replies),
            restarts: std::sync::Arc::clone(&self.restarts),
        }
    }

    /// The rules as they are stored. This doesn't say what is allowed: a rule can
    /// belong to an agent that no longer exists.
    pub(crate) async fn list(&self, agent: Option<&str>) -> Result<Vec<Rule>, Error> {
        let mut state = self.state.lock().await;
        let (mut rows, _) = self.storage.load(&mut state, || true)?;
        if let Some(agent) = agent {
            rows.retain(|row| row.agent_id == agent);
        }
        Ok(rows)
    }

    /// The rules Permissions lists: the stored ones of agents that still exist,
    /// and each removed Allow that
    /// a Send still outstanding relies on. Its removal isn't confirmed yet, so
    /// the row stays until then, though it no longer allows anything. Kept only
    /// in memory: no old call is left after a restart.
    pub(crate) async fn list_for_permissions(
        &self,
        agent: Option<&str>,
    ) -> Result<Vec<Rule>, Error> {
        // Rules are removed under this lock too, so a rule can't be missed
        // between leaving the store and being kept.
        let mut state = self.state.lock().await;
        let (mut rows, _) = self.storage.load(&mut state, || true)?;
        rows.retain(|row| !state.ended.contains(&row.agent_id));
        for rule in self.handoffs.removed_rules() {
            if rows.iter().all(|row| row.rule_id != rule.rule_id) {
                rows.push(rule);
            }
        }
        if let Some(agent) = agent {
            rows.retain(|row| row.agent_id == agent);
        }
        Ok(rows)
    }

    /// Keep a rule that is no longer stored in Permissions' list for as long as
    /// a Send it allowed is outstanding.
    fn keep_listed(&self, state: &mut State, rule: &Rule) {
        if self.handoffs.keep_listed(rule) {
            state.removed_during_send.insert(rule.rule_id.clone());
        }
    }

    /// The rule that an edit replaces. It has to belong to this agent.
    pub(crate) async fn rule_to_replace(&self, agent_id: &str, id: &str) -> Result<Rule, Error> {
        self.list(Some(agent_id))
            .await?
            .into_iter()
            .find(|row| row.rule_id == id)
            .ok_or(Error::RuleUnknown)
    }

    #[cfg(any(test, app_commands_test_support))]
    pub(crate) async fn add(
        &self,
        add: Add<'_>,
        request_live: impl FnOnce() -> bool,
    ) -> Result<Vec<Rule>, Error> {
        self.add_for_settings(add, request_live)
            .await
            .map_err(AddError::ordinary)
    }

    pub(crate) async fn add_for_settings(
        &self,
        add: Add<'_>,
        request_live: impl FnOnce() -> bool,
    ) -> Result<Vec<Rule>, AddError> {
        let mut state = self.state.lock().await;
        let (created, drain) = self.add_locked(&mut state, add, request_live)?;
        drop(state);
        settle(drain).await?;
        Ok(created)
    }

    /// Save the rules of `add` while the caller holds the store's lock. The
    /// caller releases the lock before it waits for the returned handoffs.
    fn add_locked(
        &self,
        state: &mut State,
        add: Add<'_>,
        request_live: impl FnOnce() -> bool,
    ) -> Result<(Vec<Rule>, Drain), AddError> {
        let (mut rows, present) = self.storage.load(state, request_live)?;
        if state.ended.contains(add.agent_id) {
            return Err(Error::Unavailable.into());
        }
        // The caller read the replaced rule's effect before this lock (to
        // decide which confirmation to ask for). Checking here only that the
        // id is still present is enough, because a rule id's effect never
        // changes once written (see `Effect`).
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
            return Err(Error::Unavailable.into());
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
                return Err(Error::Unavailable.into());
            }
            created.push(row);
        }
        let safe = rows
            .iter()
            .enumerate()
            .filter(|(index, row)| Some(*index) != replaced || row.effect == Effect::Block)
            .map(|(_, row)| row)
            .chain(created.iter().filter(|row| row.effect == Effect::Block))
            .cloned()
            .collect();
        let replaced = replaced.map(|index| rows.remove(index));
        rows.extend(created.iter().cloned());
        let saved = self.storage.write(state, safe, rows, present);
        for row in &created {
            if saved.is_ok()
                || (saved == Err(AddError::SaveUnconfirmed) && row.effect == Effect::Block)
            {
                state.withdraw_reviews(row);
            }
        }
        if let Some(row) = &replaced {
            if saved.is_ok()
                || (saved == Err(AddError::SaveUnconfirmed) && row.effect == Effect::Allow)
            {
                state.withdraw_reviews(row);
                self.keep_listed(state, row);
            }
        }
        saved?;
        let drain = self.handoffs.for_rule_save(
            add.agent_id,
            replaced
                .as_ref()
                .filter(|row| row.effect == Effect::Allow)
                .map(|row| row.rule_id.as_str()),
            &created,
        );
        Ok((created, drain))
    }

    /// Remove one rule. The effect is checked under the same lock as the
    /// removal, so a Block rule without `check` is never removed.
    pub(crate) async fn revoke_checked(
        &self,
        id: &str,
        check: DenialCheck,
    ) -> Result<Removal, Error> {
        self.revoke_locked(self.state.lock().await, id, check).await
    }

    /// Remove a rule that a shared "Don't allow" has taken the place of, as if the person
    /// passed the device check. `None`, and the rule stays, if that one has stopped counting
    /// here meanwhile. Both are looked at under one lock, so one of them always counts.
    pub(crate) async fn remove_replaced(
        &self,
        id: &str,
        by_deny_id: &str,
    ) -> Result<Option<Removal>, Error> {
        let state = self.state.lock().await;
        if !state.shared.has_deny(by_deny_id) {
            return Ok(None);
        }
        let removed = self.revoke_locked(state, id, DenialCheck::Device).await;
        removed.map(Some)
    }

    async fn revoke_locked(
        &self,
        mut state: tokio::sync::MutexGuard<'_, State>,
        id: &str,
        check: DenialCheck,
    ) -> Result<Removal, Error> {
        let (mut rows, present) = self.storage.load(&mut state, || true)?;
        let Some(index) = rows.iter().position(|row| row.rule_id == id) else {
            if present {
                // A failed revoke may have left the rule visibly absent.
                // Only a directory sync lets us confirm that absence.
                self.storage.sync_present_store()?;
            }
            let (drain, absent) = self.absent(&state, id);
            drop(state);
            settle(drain).await?;
            return Ok(absent);
        };
        if rows[index].effect == Effect::Block && check != DenialCheck::Device {
            return Ok(Removal::KeptDenial);
        }
        let mut safe = rows.clone();
        let removed = rows.remove(index);
        if removed.effect == Effect::Allow {
            safe.remove(index);
        }
        let saved = self.storage.write(&mut state, safe, rows, present);
        if saved.is_ok()
            || (saved == Err(AddError::SaveUnconfirmed) && removed.effect == Effect::Allow)
        {
            state.withdraw_reviews(&removed);
            self.keep_listed(&mut state, &removed);
            if removed.effect == Effect::Allow {
                // Perhaps no later call removes the text of an earlier email.
                self.leftovers.try_now();
            }
        }
        saved.map_err(AddError::ordinary)?;
        let drain = (removed.effect == Effect::Allow).then(|| self.handoffs.for_allow(id));
        drop(state);
        if let Some(drain) = drain {
            settle(drain).await?;
        }
        Ok(Removal::Removed)
    }

    /// What to say about a rule that isn't there. An earlier revoke may have
    /// removed the Allow while the Send it covered was still being handed over.
    /// That Send may still be outstanding, so the rule's absence alone confirms
    /// nothing.
    fn absent(&self, state: &State, id: &str) -> (Drain, Removal) {
        let absent = if state.removed_during_send.contains(id) {
            Removal::RemovedEarlier
        } else {
            Removal::NotFound
        };
        (self.handoffs.for_allow(id), absent)
    }

    /// Remove one rule as if the person passed the device check.
    #[cfg(test)]
    pub(crate) async fn revoke(&self, id: &str) -> Result<bool, Error> {
        self.revoke_checked(id, DenialCheck::Device)
            .await
            .map(|removal| removal == Removal::Removed)
    }
}
