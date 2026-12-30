//! Only complete current snapshots and the restriction fields of access replies
//! are evidence. Assignment metadata is neither decoded nor retained here.

use std::{collections::BTreeSet, num::NonZeroU64};

use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::{ability_catalog::route::CatalogOpener, ability_grants::mail_limit::Decision};

use super::{ACCESS, RESTRICTIONS};

#[derive(Debug)]
pub(crate) struct Inventory {
    pub(crate) position: u64,
    pub(crate) rows: Vec<Decision>,
}

impl Inventory {
    pub(crate) fn row(&self, owner: &str) -> Option<&Decision> {
        self.rows
            .binary_search_by(|row| row.agent_id.as_str().cmp(owner))
            .ok()
            .map(|index| &self.rows[index])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Residence {
    Here,
    Elsewhere,
    Moving,
    Unknown,
}

#[derive(Debug)]
pub(crate) struct Access {
    pub(crate) position: u64,
    pub(crate) residence: Residence,
    pub(crate) residence_revision: u64,
    pub(crate) restriction_revision: u64,
    pub(crate) restricted: bool,
}

fn decimal(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    let number: u64 = text.parse().ok()?;
    (number.to_string() == text).then_some(number)
}

fn current(value: &Value) -> Option<u64> {
    (value.get("sync_state")?.as_str()? == "current").then_some(())?;
    decimal(value.get("log_position")?)
}

fn access(value: Value) -> Option<Access> {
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
    Some(Access {
        position,
        residence,
        residence_revision: decimal(value.get("residence_revision")?)?,
        restriction_revision,
        restricted,
    })
}

pub(super) async fn read_access(
    opener: &dyn CatalogOpener,
    owner: &str,
    deadline: Instant,
) -> Option<Access> {
    timeout_at(deadline, async {
        let mut route = opener.open().await.ok()?;
        if Instant::now() >= deadline {
            return None;
        }
        let value = route
            .call(ACCESS, json!({"agent_id": owner, "fresh": true}))
            .await
            .ok()?;
        let result = access(value)?;
        (Instant::now() < deadline).then_some(result)
    })
    .await
    .ok()
    .flatten()
}

pub(super) async fn read_inventory(
    opener: &dyn CatalogOpener,
    deadline: Instant,
    limit: Option<usize>,
) -> Option<Inventory> {
    let page_size = limit.unwrap_or(64);
    if !(1..=128).contains(&page_size) {
        return None;
    }
    timeout_at(deadline, async {
        'retry: loop {
            let mut route = opener.open().await.ok()?;
            let mut inventory = None::<Inventory>;
            let mut cursor = None::<String>;
            let mut seen = BTreeSet::new();
            loop {
                // A peer that always has a page ready still cannot outrun the deadline.
                if Instant::now() >= deadline {
                    return None;
                }
                let mut params = serde_json::Map::new();
                if let Some(limit) = limit {
                    params.insert("limit".into(), json!(limit));
                }
                if let Some(cursor) = &cursor {
                    params.insert("cursor".into(), json!(cursor));
                }
                let result = route.call(RESTRICTIONS, Value::Object(params)).await.ok()?;
                let position = current(&result)?;
                let inventory = inventory.get_or_insert_with(|| Inventory {
                    position,
                    rows: Vec::new(),
                });
                if inventory.position != position {
                    // This pass saw two snapshots. Nothing in either page is evidence.
                    drop(route);
                    tokio::task::yield_now().await;
                    continue 'retry;
                }
                let rows = result.get("restrictions")?.as_array()?;
                cursor = match result.get("next_cursor") {
                    Some(value) => {
                        let token = value.as_str()?;
                        if rows.len() != page_size
                            || token.is_empty()
                            || !seen.insert(token.to_owned())
                        {
                            return None;
                        }
                        Some(token.to_owned())
                    }
                    None if rows.len() <= page_size => None,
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
                        restriction_revision: NonZeroU64::new(decimal(
                            row.get("restriction_revision")?,
                        )?)?,
                        restricted: row.get("broad_access_restricted")?.as_bool()?,
                    });
                }
                if cursor.is_none() {
                    return (Instant::now() < deadline).then(|| Inventory {
                        position,
                        rows: std::mem::take(&mut inventory.rows),
                    });
                }
                tokio::task::yield_now().await;
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// A lost or rejected confirmation is not an observation of Mail authority.
#[allow(
    dead_code,
    reason = "the acknowledgment sender will check the unwrapped reply"
)]
pub(super) fn acknowledged(value: &Value, requested: NonZeroU64) -> bool {
    value.get("acked").and_then(Value::as_bool) == Some(true)
        && value.get("restriction_revision").and_then(decimal) == Some(requested.get())
}
