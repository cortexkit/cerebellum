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
    reader::{CallError, CatalogReadRoute, CHECK_READ_BUDGET},
    route::CatalogOpener,
};

const LIST: &str = "agent.list";
pub(crate) use crate::ability_catalog::route::AGENT_RESOLVE as RESOLVE;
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

/// What the whole list, or as much of it as could be read, says. An id that it
/// has as both is only in `live`.
#[derive(Default)]
pub(super) struct Lists {
    pub(super) live: BTreeSet<String>,
    pub(super) gone: BTreeSet<String>,
    /// Whether every page was read. If not, a Fonso that isn't in here can be
    /// gone all the same.
    pub(super) complete: bool,
}

pub(super) async fn list(opener: &dyn CatalogOpener) -> Lists {
    let deadline = Instant::now() + CHECK_READ_BUDGET;
    let mut lists = Lists::default();
    let Ok(Ok(mut route)) = timeout_at(deadline, opener.open()).await else {
        return lists;
    };
    let mut cursors = BTreeSet::new();
    let mut cursor = None;
    while let Some(page) = read_page(route.as_mut(), cursor.as_deref(), deadline).await {
        lists
            .live
            .extend(page.agents.into_iter().map(|listed| listed.agent_id));
        lists.gone.extend(
            page.gone
                .into_iter()
                .filter(|listed| matches!(listed.gone.reason.as_str(), "deleted" | "merged"))
                .map(|listed| listed.agent_id),
        );
        match page.next_cursor {
            Some(next) if cursors.insert(next.clone()) => cursor = Some(next),
            // A cursor that comes back a second time would lead round in a circle.
            Some(_) => break,
            None => {
                lists.complete = true;
                break;
            }
        }
    }
    lists.gone.retain(|agent| !lists.live.contains(agent));
    lists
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

/// What Agents and Projects says about exactly one Fonso.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fate {
    /// It was deleted or merged into another.
    Gone,
    Live,
    /// A refusal, or anything that isn't plainly one of the two.
    Unclear,
    /// No reply came.
    NoAnswer,
}

pub(super) async fn fate(opener: &dyn CatalogOpener, agent: &str) -> Fate {
    let deadline = Instant::now() + CHECK_READ_BUDGET;
    let Ok(Ok(mut route)) = timeout_at(deadline, opener.open()).await else {
        return Fate::NoAnswer;
    };
    let params = json!({ "agent_id": agent });
    match timeout_at(deadline, route.call(RESOLVE, params)).await {
        Ok(Ok(reply)) => fate_in(agent, reply),
        Ok(Err(CallError::Refused(..))) => Fate::Unclear,
        _ => Fate::NoAnswer,
    }
}

pub(super) fn fate_in(agent: &str, reply: Value) -> Fate {
    let Ok(resolved) = serde_json::from_value::<Resolved>(reply) else {
        return Fate::Unclear;
    };
    if resolved.agent_id != agent {
        return Fate::Unclear;
    }
    let reason = resolved.gone.as_ref().map(|gone| gone.reason.as_str());
    match (resolved.status.as_str(), reason, &resolved.merged_into) {
        ("retired", Some("deleted"), None) => Fate::Gone,
        ("merged", Some("merged"), Some(into)) if into != agent => Fate::Gone,
        ("live", None, None) => Fate::Live,
        _ => Fate::Unclear,
    }
}
