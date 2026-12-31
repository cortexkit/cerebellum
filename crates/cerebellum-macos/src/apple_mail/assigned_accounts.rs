//! Account properties for receiving mail. This reads settings, not mailboxes.

use super::inbox::SERVER_NAME;
use super::{wire, EventWindow, MailError, MailProcess, ACCOUNTS_TIMEOUT};
use crate::apple_events::native::{code, Code, Desc, ENUM};
use std::collections::HashSet;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountKind {
    Imap,
    Pop,
    ICloud,
    Smtp,
    Unknown,
    Other,
}

pub enum AccountProperty<T> {
    Value(T),
    Unreadable,
}

impl<T> AccountProperty<T> {
    fn is_unreadable(&self) -> bool {
        matches!(self, Self::Unreadable)
    }
}

pub struct AssignedAccount {
    pub id: String,
    pub name: AccountProperty<String>,
    pub enabled: AccountProperty<bool>,
    pub addresses: AccountProperty<Vec<String>>,
    /// `Value(None)` is Mail's explicit missing value, not a failed read.
    pub incoming_server: AccountProperty<Option<String>>,
    pub kind: AccountProperty<AccountKind>,
}

pub struct AssignedAccountInventory {
    pub accounts: Vec<AssignedAccount>,
    pub incomplete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignedAccountsError {
    Deadline,
    Permission,
    NotRunning,
    IdentityChanged,
    InvalidIds,
    IdsChanged,
    Failed,
}

const ACCOUNT_TYPE: Code = code(b"atyp");
const IMAP: Code = code(b"etim");
const POP: Code = code(b"etpo");
const ICLOUD: Code = code(b"etit");
const SMTP: Code = code(b"etsm");
const UNKNOWN: Code = code(b"etun");

impl MailProcess {
    /// Read settings on the same running process without prompting. Bind each
    /// property read to its account id, and check the whole id list again at
    /// the end so a changing inventory is never returned as a settled one.
    pub fn assigned_accounts(
        &self,
        window: &mut EventWindow,
    ) -> Result<AssignedAccountInventory, AssignedAccountsError> {
        let quiet = self.never_asking();
        let mut scan = window.capped(ACCOUNTS_TIMEOUT);
        let result = inventory(|account, property| {
            // Read the incoming server here too, so no property starts a fresh
            // event window or gets more time than this scan has left.
            quiet.read_account_property(
                &mut scan,
                || match account {
                    Some(id) => wire::account(id),
                    None => wire::all(wire::root()?, wire::ACCOUNT),
                },
                property,
            )
        });
        window.charge(scan.spent());
        result.and_then(|inventory| {
            if scan.available_at(Instant::now()).is_zero() {
                Err(AssignedAccountsError::Deadline)
            } else {
                Ok(inventory)
            }
        })
    }
}

fn inventory(
    mut read: impl FnMut(Option<&str>, Code) -> Result<Desc, MailError>,
) -> Result<AssignedAccountInventory, AssignedAccountsError> {
    let ids = account_ids(read(None, wire::ID))?;
    let mut accounts = Vec::with_capacity(ids.len());
    let mut incomplete = false;
    for id in &ids {
        let mut read = |property| read(Some(id), property);
        let name = property(read(wire::NAME), nonblank_text)?;
        let enabled = property(read(wire::ENABLED), Desc::as_bool)?;
        let addresses = property(read(wire::ADDRESSES), address_list)?;
        let incoming_server = property(read(SERVER_NAME), wire::text_or_nothing)?;
        let kind = property(read(ACCOUNT_TYPE), account_kind)?;
        incomplete |= name.is_unreadable()
            || enabled.is_unreadable()
            || addresses.is_unreadable()
            || incoming_server.is_unreadable()
            || kind.is_unreadable();
        accounts.push(AssignedAccount {
            id: id.clone(),
            name,
            enabled,
            addresses,
            incoming_server,
            kind,
        });
    }
    if account_ids(read(None, wire::ID))? != ids {
        return Err(AssignedAccountsError::IdsChanged);
    }
    Ok(AssignedAccountInventory {
        accounts,
        incomplete,
    })
}

fn account_ids(reply: Result<Desc, MailError>) -> Result<Vec<String>, AssignedAccountsError> {
    let reply = reply.map_err(call_failure)?;
    let ids = wire::text_list(&reply).ok_or(AssignedAccountsError::InvalidIds)?;
    let mut seen = HashSet::new();
    if ids.iter().any(|id| id.is_empty() || !seen.insert(id)) {
        return Err(AssignedAccountsError::InvalidIds);
    }
    Ok(ids)
}

fn nonblank_text(desc: &Desc) -> Option<String> {
    desc.as_text().filter(|text| !text.trim().is_empty())
}

fn address_list(desc: &Desc) -> Option<Vec<String>> {
    desc.items()?.map(|entry| nonblank_text(&entry?)).collect()
}

fn account_kind(desc: &Desc) -> Option<AccountKind> {
    Some(match desc.as_code(ENUM)? {
        IMAP => AccountKind::Imap,
        POP => AccountKind::Pop,
        ICLOUD => AccountKind::ICloud,
        SMTP => AccountKind::Smtp,
        UNKNOWN => AccountKind::Unknown,
        _ => AccountKind::Other,
    })
}

fn property<T>(
    reply: Result<Desc, MailError>,
    decode: impl FnOnce(&Desc) -> Option<T>,
) -> Result<AccountProperty<T>, AssignedAccountsError> {
    let value = match reply {
        Ok(desc) => decode(&desc),
        Err(error @ MailError::Reply(-1712 | -1743 | -1744)) => {
            return Err(call_failure(error));
        }
        Err(MailError::BadReply | MailError::ObjectGone | MailError::Reply(_)) => None,
        Err(error) => return Err(call_failure(error)),
    };
    Ok(value.map_or(AccountProperty::Unreadable, AccountProperty::Value))
}

fn call_failure(error: MailError) -> AssignedAccountsError {
    match error {
        MailError::Expired | MailError::Reply(-1712) | MailError::Transport(-1712) => {
            AssignedAccountsError::Deadline
        }
        MailError::Reply(-1743 | -1744) | MailError::Transport(-1743 | -1744) => {
            AssignedAccountsError::Permission
        }
        MailError::NotRunning => AssignedAccountsError::NotRunning,
        MailError::IdentityChanged => AssignedAccountsError::IdentityChanged,
        _ => AssignedAccountsError::Failed,
    }
}

#[cfg(test)]
mod tests;
