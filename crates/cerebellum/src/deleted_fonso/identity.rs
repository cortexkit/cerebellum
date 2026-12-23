//! Ask Agents and Projects which Fonsos no longer exist.
//!
//! Only a reply that says so plainly counts. A refusal, a timeout, an unknown
//! id, a status word from a newer version or a reply that contradicts itself
//! all mean: not gone.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::ability_catalog::{
    reader::{CatalogReadRoute, CHECK_READ_BUDGET},
    route::CatalogOpener,
};

const LIST: &str = "agent.list";
pub(crate) const RESOLVE: &str = "agent.resolve";
/// The most that one page may have.
const PAGE: u32 = 200;

#[derive(Deserialize)]
struct Page {
    agents: Vec<Listed>,
    #[serde(default)]
    gone: Vec<ListedGone>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Listed {
    agent_id: String,
}

#[derive(Deserialize)]
struct ListedGone {
    agent_id: String,
    gone: Gone,
}

#[derive(Deserialize)]
struct Gone {
    reason: String,
}

#[derive(Deserialize)]
struct Resolved {
    agent_id: String,
    status: String,
    gone: Option<Gone>,
    merged_into: Option<String>,
}

/// The ids that the whole list, or as much of it as could be read, has as gone.
pub(super) async fn listed_as_gone(opener: &dyn CatalogOpener) -> BTreeSet<String> {
    let deadline = Instant::now() + CHECK_READ_BUDGET;
    let mut live = BTreeSet::new();
    let mut gone = BTreeSet::new();
    let Ok(Ok(mut route)) = timeout_at(deadline, opener.open()).await else {
        return gone;
    };
    let mut cursors = BTreeSet::new();
    let mut cursor = None;
    while let Some(page) = read_page(route.as_mut(), cursor.as_deref(), deadline).await {
        live.extend(page.agents.into_iter().map(|listed| listed.agent_id));
        gone.extend(
            page.gone
                .into_iter()
                .filter(|listed| matches!(listed.gone.reason.as_str(), "deleted" | "merged"))
                .map(|listed| listed.agent_id),
        );
        // A cursor that comes back a second time would lead round in a circle.
        match page.next_cursor {
            Some(next) if cursors.insert(next.clone()) => cursor = Some(next),
            _ => break,
        }
    }
    gone.retain(|agent| !live.contains(agent));
    gone
}

async fn read_page(
    route: &mut dyn CatalogReadRoute,
    cursor: Option<&str>,
    deadline: Instant,
) -> Option<Page> {
    let mut params = json!({"include_gone": true, "limit": PAGE});
    if let Some(cursor) = cursor {
        params["cursor"] = json!(cursor);
    }
    let reply = timeout_at(deadline, route.call(LIST, params)).await;
    serde_json::from_value(reply.ok()?.ok()?).ok()
}

/// Whether exactly this Fonso was deleted or merged into another.
pub(super) async fn is_gone(opener: &dyn CatalogOpener, agent: &str) -> bool {
    let deadline = Instant::now() + CHECK_READ_BUDGET;
    let Ok(Ok(mut route)) = timeout_at(deadline, opener.open()).await else {
        return false;
    };
    let params = json!({ "agent_id": agent });
    match timeout_at(deadline, route.call(RESOLVE, params)).await {
        Ok(Ok(reply)) => says_gone(agent, reply),
        _ => false,
    }
}

pub(super) fn says_gone(agent: &str, reply: Value) -> bool {
    let Ok(resolved) = serde_json::from_value::<Resolved>(reply) else {
        return false;
    };
    let reason = resolved.gone.as_ref().map(|gone| gone.reason.as_str());
    resolved.agent_id == agent
        && match (resolved.status.as_str(), reason, &resolved.merged_into) {
            ("retired", Some("deleted"), None) => true,
            ("merged", Some("merged"), Some(into)) => into != agent,
            _ => false,
        }
}
