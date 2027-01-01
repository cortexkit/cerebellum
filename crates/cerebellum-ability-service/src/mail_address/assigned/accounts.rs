//! Account eligibility from Mail's settings alone, without reading any mailbox.

use cerebellum_ability::mail_address::{same_mail_address, valid_mail_address};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
mod picker;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
#[cfg_attr(
    not(any(
        test,
        all(target_os = "macos", any(mail_source_reviewed, feature = "desk-probe"))
    )),
    allow(
        dead_code,
        reason = "only the native reader or its tests can see every account kind"
    )
)]
pub(crate) enum AccountKind {
    Imap,
    Pop,
    ICloud,
    Smtp,
    Unknown,
    Other,
}

#[derive(Clone)]
pub enum Property<T> {
    Value(T),
    Unreadable,
}

#[derive(Clone)]
pub struct Account {
    pub(crate) id: String,
    pub name: Property<String>,
    pub enabled: Property<bool>,
    pub addresses: Property<Vec<Option<String>>>,
    /// `Value(None)` means Mail reported no server, not that the read failed.
    pub(crate) incoming_server: Property<Option<String>>,
    pub(crate) kind: Property<AccountKind>,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum Loopback {
    #[default]
    Refuse,
    #[cfg(any(
        test,
        ability_fixtures,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    AttendedFixture,
}

impl Loopback {
    pub(in crate::mail_address) fn permits(self) -> bool {
        match self {
            Self::Refuse => false,
            #[cfg(any(
                test,
                ability_fixtures,
                all(feature = "desk-probe", target_os = "macos")
            ))]
            Self::AttendedFixture => true,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Binding {
    account_id: String,
    server: String,
    address: String,
}

impl Binding {
    pub(crate) fn account_id(&self) -> &str {
        &self.account_id
    }

    pub(crate) fn server(&self) -> &str {
        &self.server
    }

    pub(crate) fn address(&self) -> &str {
        &self.address
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowReason {
    Unreadable,
    Disabled,
    NoConfirmedServer,
    UnsupportedKind,
    Google,
    Ambiguous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionError {
    Unavailable(RowReason),
    IncompleteInventory,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InventoryError {
    InvalidIds,
}

pub(crate) struct Row {
    account_id: String,
    name: Option<String>,
    address: Option<String>,
    server: Property<Option<String>>,
    reason: Option<RowReason>,
    blocked: bool,
    ambiguous_names: Option<Arc<[String]>>,
}

impl Row {
    pub(crate) fn account_id(&self) -> &str {
        &self.account_id
    }

    pub(crate) fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub(crate) fn address(&self) -> Option<&str> {
        self.address.as_deref()
    }

    pub(crate) fn reason(&self) -> Option<RowReason> {
        self.reason
    }

    #[cfg(test)]
    pub(crate) fn blocked(&self) -> bool {
        self.blocked
    }

    /// One label per colliding account, so the length is the account count.
    pub(crate) fn ambiguous_names(&self) -> Option<&[String]> {
        self.ambiguous_names.as_deref()
    }

    pub(crate) fn select(&self) -> Result<Binding, SelectionError> {
        self.check()?;
        let (Some(address), Property::Value(Some(server))) = (&self.address, &self.server) else {
            return Err(SelectionError::Unavailable(RowReason::Unreadable));
        };
        Ok(Binding {
            account_id: self.account_id.clone(),
            server: server.clone(),
            address: address.clone(),
        })
    }

    fn check(&self) -> Result<(), SelectionError> {
        if let Some(reason) = self.reason {
            Err(SelectionError::Unavailable(reason))
        } else if self.blocked {
            Err(SelectionError::IncompleteInventory)
        } else {
            Ok(())
        }
    }
}

pub(crate) struct Inventory {
    rows: Vec<Row>,
    incomplete: bool,
}

impl Inventory {
    pub(crate) fn new(accounts: Vec<Account>, loopback: Loopback) -> Result<Self, InventoryError> {
        let mut ids = HashSet::new();
        if accounts
            .iter()
            .any(|account| account.id.is_empty() || !ids.insert(&account.id))
        {
            return Err(InventoryError::InvalidIds);
        }

        let mut rows = Vec::new();
        let mut incomplete = false;
        for account in accounts {
            let name = match account.name {
                Property::Value(name) if !name.trim().is_empty() => Some(name),
                _ => None,
            };
            let addresses = complete_addresses(account.addresses);
            let unreadable = name.is_none()
                || addresses.is_none()
                || matches!(account.enabled, Property::Unreadable)
                || matches!(account.incoming_server, Property::Unreadable)
                || matches!(account.kind, Property::Unreadable);
            incomplete |= unreadable;
            let reason = row_reason(
                unreadable,
                &account.enabled,
                &account.incoming_server,
                &account.kind,
                addresses.as_deref().unwrap_or_default(),
                loopback,
            );
            let row = |address| Row {
                account_id: account.id.clone(),
                name: name.clone(),
                address,
                server: account.incoming_server.clone(),
                reason,
                blocked: false,
                ambiguous_names: None,
            };
            match addresses {
                Some(addresses) => {
                    rows.extend(addresses.into_iter().map(|address| row(Some(address))))
                }
                None => rows.push(row(None)),
            }
        }
        mark_collisions(&mut rows);
        Ok(Self { rows, incomplete })
    }

    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub(crate) fn incomplete(&self) -> bool {
        self.incomplete
    }

    pub(crate) fn recheck(&self, binding: &Binding) -> Result<&Row, SelectionError> {
        let row = self
            .rows
            .iter()
            .find(|row| {
                row.account_id == binding.account_id
                    && row
                        .address
                        .as_deref()
                        .is_none_or(|address| same_mail_address(address, &binding.address))
            })
            .ok_or(SelectionError::Stale)?;
        // An explicitly absent or different server is stale, but an unreadable
        // property is not evidence that the binding has changed.
        if matches!(&row.server, Property::Value(server) if server.as_deref() != Some(binding.server()))
        {
            return Err(SelectionError::Stale);
        }
        row.check()?;
        Ok(row)
    }
}

fn complete_addresses(addresses: Property<Vec<Option<String>>>) -> Option<Vec<String>> {
    let Property::Value(entries) = addresses else {
        return None;
    };
    let mut seen = HashSet::new();
    let mut addresses = Vec::new();
    for entry in entries {
        let address = entry.filter(|address| !address.trim().is_empty())?;
        if seen.insert(address.to_ascii_lowercase()) {
            addresses.push(address);
        }
    }
    Some(addresses)
}

fn row_reason(
    unreadable: bool,
    enabled: &Property<bool>,
    server: &Property<Option<String>>,
    kind: &Property<AccountKind>,
    addresses: &[String],
    loopback: Loopback,
) -> Option<RowReason> {
    if unreadable
        || addresses
            .iter()
            .any(|address| !valid_configured_address(address))
    {
        return Some(RowReason::Unreadable);
    }
    if matches!(enabled, Property::Value(false)) {
        return Some(RowReason::Disabled);
    }
    let Property::Value(Some(server)) = server else {
        return Some(RowReason::NoConfirmedServer);
    };
    if !confirmed_server(server, loopback) {
        return Some(RowReason::NoConfirmedServer);
    }
    if !matches!(
        kind,
        Property::Value(AccountKind::Imap | AccountKind::Pop | AccountKind::ICloud)
    ) {
        return Some(RowReason::UnsupportedKind);
    }
    if is_google(server)
        || addresses
            .iter()
            .filter_map(|address| address_domain(address))
            .any(is_google)
    {
        return Some(RowReason::Google);
    }
    None
}

fn mark_collisions(rows: &mut [Row]) {
    let mut any_hidden_addresses = false;
    let mut unknown_labels = HashSet::new();
    let mut visible_choices = HashMap::<_, Vec<usize>>::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(address) = row.address() else {
            any_hidden_addresses = true;
            continue;
        };
        let address = address.to_ascii_lowercase();
        if let Some(name) = row.name() {
            let label = name
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            visible_choices
                .entry((address, label))
                .or_default()
                .push(index);
        } else {
            unknown_labels.insert(address);
        }
    }

    for ((address, _), indices) in visible_choices {
        if indices.len() > 1 {
            let names: Arc<[String]> = indices
                .iter()
                .filter_map(|&index| rows[index].name.clone())
                .collect();
            for index in indices {
                let row = &mut rows[index];
                if row.reason.is_none() {
                    row.reason = Some(RowReason::Ambiguous);
                    row.ambiguous_names = Some(Arc::clone(&names));
                }
            }
        } else {
            let row = &mut rows[indices[0]];
            row.blocked =
                row.reason.is_none() && (any_hidden_addresses || unknown_labels.contains(&address));
        }
    }
}

fn address_domain(address: &str) -> Option<&str> {
    address.split_once('@').map(|(_, domain)| domain)
}

fn valid_configured_address(address: &str) -> bool {
    valid_mail_address(address) && address_domain(address).is_some_and(dns_name)
}

fn without_root_dot(name: &str) -> &str {
    name.strip_suffix('.').unwrap_or(name)
}

fn dns_name(name: &str) -> bool {
    name.len() <= 253
        && without_root_dot(name).split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        && without_root_dot(name)
            .rsplit('.')
            .next()
            .is_some_and(|last| !last.bytes().all(|byte| byte.is_ascii_digit()))
}

fn confirmed_server(server: &str, loopback: Loopback) -> bool {
    if loopback.permits() && server == "127.0.0.1" {
        return true;
    }
    // Settings can rule out a loopback bridge; they cannot prove that an
    // ordinary DNS name does not forward upstream. No DNS lookup is made.
    dns_name(server)
        && without_root_dot(server)
            .rsplit_once('.')
            .is_some_and(|(_, last)| !last.eq_ignore_ascii_case("localhost"))
}

fn is_google(name: &str) -> bool {
    let name = without_root_dot(name).to_ascii_lowercase();
    ["gmail.com", "googlemail.com", "google.com"]
        .into_iter()
        .any(|domain| {
            name == domain
                || name
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
}
