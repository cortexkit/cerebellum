//! The operator and the registry see the same rows. Only a fresh inventory
//! can turn a returned identifier back into a checked account binding.

use super::{same_mail_address, Binding, Inventory, Property, Row, RowReason, SelectionError};
#[cfg(test)]
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
#[cfg(test)]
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

impl Inventory {
    #[cfg(test)]
    pub(crate) fn picker_reply(&self, machine: &MachineId) -> Option<Value> {
        let mut seen = HashSet::new();
        let mut addresses = Vec::new();
        for row in self.rows() {
            let id = row.address_id(machine);
            if !seen.insert(id.clone()) {
                return None;
            }
            let allowed = row.check().is_ok();
            let mut shown = json!({
                "address_id": id,
                "address": row.address().unwrap_or_default(),
                "account_name": row.name().unwrap_or_default(),
                "can_assign": allowed,
            });
            if !allowed {
                let reason = match row.reason() {
                    Some(RowReason::Google) => "use_gmail",
                    Some(RowReason::Ambiguous) => {
                        let names = row.ambiguous_names()?;
                        shown["account_names"] = json!(names);
                        shown["count"] = json!(names.len());
                        "twice"
                    }
                    _ => "not_readable",
                };
                shown["reason"] = json!(reason);
            }
            addresses.push(shown);
        }
        Some(json!({"source":"apple_mail", "addresses":addresses}))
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
