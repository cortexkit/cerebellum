//! Decode restriction evidence independently of the optional assignment view.

use std::{
    collections::BTreeSet,
    num::NonZeroU64,
    sync::atomic::{AtomicBool, Ordering},
};

use serde_json::Value;

use super::limits_file::Decision;
use crate::fleet_permissions::MailMembership;

#[derive(Debug)]
pub struct Inventory {
    pub(super) position: u64,
    pub(super) rows: Vec<Decision>,
    offline: bool,
    /// The group whose limits these are, by the id that Connected Devices uses.
    /// The register leaves it out while it has no group.
    group: Option<String>,
    /// Whether the store holds this one. Only the store changes it, under its
    /// lock; reading it needs no lock.
    held: AtomicBool,
}

impl Inventory {
    pub(super) fn set_held(&self, held: bool) {
        self.held.store(held, Ordering::Release);
    }

    /// Whether the store still goes by this inventory. A store that is busy for
    /// a moment doesn't change the answer. An index built from an inventory may
    /// only say "not there" while this holds.
    #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
    pub fn held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    pub fn offline(&self) -> bool {
        self.offline
    }

    /// Whether these are the limits of the group that `member` is in. Right
    /// after a change of group, the register can still answer for the last one.
    pub fn of_group(&self, member: &MailMembership) -> bool {
        self.group.as_ref() == Some(&member.group)
    }

    #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
    pub fn limited_owners(&self) -> impl Iterator<Item = &str> {
        self.rows
            .iter()
            .filter(|row| row.restricted)
            .map(|row| row.agent_id.as_str())
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn owners_for_test(&self) -> Vec<&str> {
        self.rows.iter().map(|row| row.agent_id.as_str()).collect()
    }

    pub(in crate::ability_grants) fn row(&self, owner: &str) -> Option<&Decision> {
        self.rows
            .binary_search_by(|row| row.agent_id.as_str().cmp(owner))
            .ok()
            .map(|index| &self.rows[index])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Residence {
    Here,
    Elsewhere,
    Moving,
    Unknown,
}

#[cfg_attr(
    not(any(test, permission_fixtures, mail_source_reviewed)),
    derive(Debug)
)]
pub struct Access {
    pub(super) position: u64,
    pub(super) residence: Residence,
    pub(super) residence_revision: u64,
    pub(super) restriction_revision: u64,
    pub(super) restricted: bool,
    #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
    assignments: Option<Value>,
}

#[cfg(any(test, permission_fixtures, mail_source_reviewed))]
impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Access").finish_non_exhaustive()
    }
}

#[cfg(any(test, permission_fixtures, mail_source_reviewed))]
mod assignments;
#[cfg(any(test, permission_fixtures, mail_source_reviewed))]
pub use assignments::Assignment;

fn decimal(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    let number: u64 = text.parse().ok()?;
    (number.to_string() == text).then_some(number)
}

fn current(value: &Value) -> Option<u64> {
    (value.get("sync_state")?.as_str()? == "current").then_some(())?;
    decimal(value.get("log_position")?)
}

impl Access {
    pub fn from_reply(value: Value) -> Option<Self> {
        let position = current(&value)?;
        let restricted = value.get("broad_access_restricted")?.as_bool()?;
        let restriction_revision = decimal(value.get("restriction_revision")?)?;
        if restricted {
            NonZeroU64::new(restriction_revision)?;
        } else if !value.get("assignments")?.as_array()?.is_empty() {
            return None;
        }
        let residence = match value.get("residence")?.as_str()? {
            "here" => Residence::Here,
            "elsewhere" => Residence::Elsewhere,
            "moving" => Residence::Moving,
            "unknown" => Residence::Unknown,
            _ => return None,
        };
        Some(Self {
            position,
            residence,
            residence_revision: decimal(value.get("residence_revision")?)?,
            restriction_revision,
            restricted,
            #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
            assignments: assignments::retain(value),
        })
    }
}

pub struct InventoryPages {
    inventory: Option<Inventory>,
    page_size: usize,
    seen: BTreeSet<String>,
}

pub enum Page {
    Next(String),
    Complete(Inventory),
    Changed,
    Unusable,
}

impl InventoryPages {
    pub fn new(limit: Option<usize>) -> Option<Self> {
        let page_size = limit.unwrap_or(64);
        (1..=128).contains(&page_size).then(|| Self {
            inventory: None,
            page_size,
            seen: BTreeSet::new(),
        })
    }

    pub fn push(&mut self, value: Value) -> Page {
        let result = self.read(value).unwrap_or(Page::Unusable);
        if !matches!(result, Page::Next(_)) {
            self.inventory = None;
        }
        result
    }

    fn read(&mut self, value: Value) -> Option<Page> {
        let offline = match value.get("sync_state")?.as_str()? {
            "current" => false,
            "offline" => true,
            _ => return None,
        };
        let position = decimal(value.get("log_position")?)?;
        let group = match value.get("fleet_id") {
            Some(group) => Some(group.as_str()?.to_owned()),
            None => None,
        };
        let inventory = self.inventory.get_or_insert_with(|| Inventory {
            position,
            rows: Vec::new(),
            offline,
            group: group.clone(),
            held: AtomicBool::new(false),
        });
        if inventory.offline != offline {
            return None;
        }
        if inventory.position != position || inventory.group != group {
            return (!offline).then_some(Page::Changed);
        }
        let rows = value.get("restrictions")?.as_array()?;
        let cursor = match value.get("next_cursor") {
            Some(value) => {
                let token = value.as_str()?;
                if rows.len() != self.page_size
                    || token.is_empty()
                    || !self.seen.insert(token.to_owned())
                {
                    return None;
                }
                Some(token.to_owned())
            }
            None if rows.len() <= self.page_size => None,
            None => return None,
        };
        for row in rows {
            let agent_id = row.get("agent_id")?.as_str()?;
            if agent_id.is_empty()
                || inventory
                    .rows
                    .last()
                    .is_some_and(|last| last.agent_id.as_str() >= agent_id)
            {
                return None;
            }
            inventory.rows.push(Decision {
                agent_id: agent_id.to_owned(),
                restriction_revision: NonZeroU64::new(decimal(row.get("restriction_revision")?)?)?,
                restricted: row.get("broad_access_restricted")?.as_bool()?,
            });
        }
        Some(match cursor {
            Some(cursor) => Page::Next(cursor),
            None => Page::Complete(self.inventory.take()?),
        })
    }
}

/// A lost or rejected confirmation is not an observation of Mail authority.
pub fn acknowledged(value: &Value, requested: NonZeroU64) -> bool {
    value.get("acked").and_then(Value::as_bool) == Some(true)
        && value.get("restriction_revision").and_then(decimal) == Some(requested.get())
}
