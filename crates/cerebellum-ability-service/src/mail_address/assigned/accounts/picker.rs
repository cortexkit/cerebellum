//! The operator and the registry see the same rows. Only a fresh inventory
//! can turn a returned identifier back into a checked account binding.

use super::{same_mail_address, Binding, Inventory, Property, Row, RowReason, SelectionError};
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
use serde::Serialize;
use sha2::{Digest, Sha256};
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
use std::collections::HashSet;
use subc_protocol::MachineId;

impl Row {
    /// Keep a rename stable without sharing Mail's account or server ids.
    /// Disambiguate missing components from present ones, including empty text.
    fn address_id(&self, machine: &MachineId) -> String {
        let mut hash = Sha256::new();
        hash.update(b"cerebellum Apple Mail address v1\0");
        let server = match &self.server {
            Property::Value(Some(name)) => Some(name.as_str()),
            Property::Value(None) | Property::Unreadable => None,
        };
        let address = self.address().map(str::to_ascii_lowercase);
        for field in [
            Some(machine.as_str()),
            Some(self.account_id()),
            server,
            address.as_deref(),
        ] {
            match field {
                None => hash.update([0]),
                Some(s) => {
                    hash.update([1]);
                    hash.update((s.len() as u64).to_le_bytes());
                    hash.update(s.as_bytes());
                }
            }
        }
        format!("{:x}", hash.finalize())
    }
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
#[derive(Serialize)]
pub(in crate::mail_address) struct Picker {
    source: &'static str,
    addresses: Vec<PickerRow>,
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
#[derive(Serialize)]
struct PickerRow {
    address_id: String,
    address: String,
    account_name: String,
    can_assign: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
}

impl Inventory {
    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    pub(in crate::mail_address) fn picker(&self, machine: &MachineId) -> Option<Picker> {
        let mut seen = HashSet::new();
        let mut addresses = Vec::new();
        for row in self.rows() {
            let id = row.address_id(machine);
            if !seen.insert(id.clone()) {
                return None;
            }
            let allowed = row.check().is_ok();
            let mut account_names = None;
            let reason = (!allowed).then(|| row.reason());
            let reason = match reason {
                None => None,
                Some(Some(RowReason::Google)) => Some("use_gmail"),
                Some(Some(RowReason::Ambiguous)) => {
                    account_names = Some(row.ambiguous_names()?.to_vec());
                    Some("twice")
                }
                Some(_) => Some("not_readable"),
            };
            addresses.push(PickerRow {
                address_id: id,
                address: row.address().unwrap_or_default().into(),
                account_name: row.name().unwrap_or_default().into(),
                can_assign: allowed,
                reason,
                count: account_names.as_ref().map(Vec::len),
                account_names,
            });
        }
        Some(Picker {
            source: "apple_mail",
            addresses,
        })
    }

    #[cfg(any(test, ability_fixtures))]
    pub(crate) fn picker_reply(&self, machine: &MachineId) -> Option<serde_json::Value> {
        serde_json::to_value(self.picker(machine)?).ok()
    }

    #[cfg(test)]
    pub(crate) fn resolve_address(
        &self,
        machine: &MachineId,
        id: &str,
        address: &str,
    ) -> Option<Binding> {
        self.checked_address(machine, id, address).ok()
    }

    pub(in crate::mail_address) fn checked_address(
        &self,
        machine: &MachineId,
        id: &str,
        address: &str,
    ) -> Result<Binding, SelectionError> {
        let mut matching = self
            .rows()
            .iter()
            .filter(|row| row.address_id(machine) == id);
        let Some(row) = matching.next() else {
            return Err(if self.incomplete() {
                SelectionError::IncompleteInventory
            } else {
                SelectionError::Stale
            });
        };
        if matching.next().is_some() {
            return Err(SelectionError::Unavailable(RowReason::Ambiguous));
        }
        if !row
            .address()
            .is_some_and(|found| same_mail_address(found, address))
        {
            return Err(SelectionError::Stale);
        }
        row.select()
    }
}
