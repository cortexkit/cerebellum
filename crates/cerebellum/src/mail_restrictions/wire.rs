//! Read Mail authority from the registry within the caller's deadline.

use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::{
    ability_catalog::route::CatalogOpener,
    ability_grants::mail_limit::replies::{Access, Inventory, InventoryPages, Page},
};

use super::{ACCESS, RESTRICTIONS};
use crate::ability_catalog::reader::CallError;

pub(super) enum AccessError {
    HubNotReady,
    Unavailable,
}

pub(super) async fn read_access(
    opener: &dyn CatalogOpener,
    owner: &str,
    deadline: Instant,
) -> Result<Access, AccessError> {
    timeout_at(deadline, async {
        let mut route = opener.open().await.map_err(|_| AccessError::Unavailable)?;
        if Instant::now() >= deadline {
            return Err(AccessError::Unavailable);
        }
        let value = route
            .call(ACCESS, json!({"agent_id": owner, "fresh": true}))
            .await
            .map_err(|error| match error {
                CallError::Refused(code, _) if code == "hub_not_ready" => AccessError::HubNotReady,
                _ => AccessError::Unavailable,
            })?;
        let result = Access::from_reply(value).ok_or(AccessError::Unavailable)?;
        (Instant::now() < deadline)
            .then_some(result)
            .ok_or(AccessError::Unavailable)
    })
    .await
    .map_err(|_| AccessError::Unavailable)?
}

pub(super) async fn read_inventory(
    opener: &dyn CatalogOpener,
    deadline: Instant,
    limit: Option<usize>,
) -> Option<Inventory> {
    let mut first = Some(InventoryPages::new(limit)?);
    timeout_at(deadline, async {
        'retry: loop {
            let mut route = opener.open().await.ok()?;
            let mut cursor = None::<String>;
            let mut pages = match first.take() {
                Some(first) => first,
                None => InventoryPages::new(limit)?,
            };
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
                match pages.push(result) {
                    Page::Next(next) => cursor = Some(next),
                    Page::Complete(inventory) => {
                        return (Instant::now() < deadline).then_some(inventory)
                    }
                    Page::Changed => {
                        drop(route);
                        tokio::task::yield_now().await;
                        continue 'retry;
                    }
                    Page::Unusable => return None,
                }
                tokio::task::yield_now().await;
            }
        }
    })
    .await
    .ok()
    .flatten()
}
