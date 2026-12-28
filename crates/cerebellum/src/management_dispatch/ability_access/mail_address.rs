//! The Mail Address settings field takes text, not an id from an approval card.

use std::time::{Duration, Instant};

use cerebellum_ability::{
    mail_address::{valid_mail_address, MAX_MAIL_ADDRESS_BYTES},
    package::{
        mail_address_texts::{HINT, INVALID, ITEM_NOUN, LABEL},
        Package, MAIL_ADDRESS,
    },
};
use serde_json::{json, Value};

use super::{invalid, why, AbilityVersion, GrantRow};
use crate::ability_grants::{card_text, AbilityGrants, Picks, StoreError};
use crate::mail_address::Unavailable;
use crate::Planes;

const KEY: &str = "address";

pub(super) fn confirmation(title: &str, name: Option<&str>, address: &str, limit: usize) -> String {
    let with_address = |name| format!("{}: {address}", card_text::summary(title, name));
    let summary = with_address(name);
    if summary.chars().count() > limit {
        with_address(None)
    } else {
        summary
    }
}

pub(super) fn batch_title(title: &str, address: &str) -> String {
    format!("{title}: {address}")
}

pub(super) async fn choices(
    package: &Package,
    version: &AbilityVersion,
    saved: Option<&GrantRow>,
    covering: Option<&GrantRow>,
    planes: &Planes,
) -> Value {
    let address = saved.and_then(|row| row.picks.mail_address.as_deref());
    let options = address.map_or_else(
        || json!([]),
        |address| json!([{"id": address, "label": address}]),
    );
    let mut result = json!({
        "ability": version.ability,
        "title": package.manifest()["title"],
        "version": package.manifest()["version"],
        "reach_digest": version.reach_digest,
        "acts": version.acts,
        "sections": [{
            "key": KEY, "label": LABEL, "item_noun": ITEM_NOUN, "item_kind": "email_address",
            "options": options, "min": 1, "max": 1,
            "input": {"kind": "email", "max_bytes": MAX_MAIL_ADDRESS_BYTES, "hint": HINT},
        }],
    });
    if let Some(address) = address {
        result["picks"] = json!({KEY: [address]});
    }
    if let Some(problem) = source_problem(covering, planes).await {
        result["source_state"] = json!({"reason": problem.reason()});
    }
    json!({"result": result})
}

async fn source_problem(covering: Option<&GrantRow>, planes: &Planes) -> Option<Unavailable> {
    covering?.picks.mail_address.as_ref()?;
    let worker = planes.mail_address.as_ref()?;
    // The source state is optional. Give it a short window and leave time for
    // the settings reply even if the worker doesn't answer.
    const PROBE_WINDOW: Duration = Duration::from_millis(100);
    const REPLY_RESERVE: Duration = Duration::from_millis(20);
    let limit = Instant::now() + PROBE_WINDOW;
    let deadline = match crate::call_context::CALL_DEADLINE.try_with(|end| end.into_std()) {
        Ok(end) => limit.min(end.checked_sub(REPLY_RESERVE)?),
        Err(_) => limit,
    };
    worker.try_state(deadline).await?.problem()
}

pub(super) fn picks(raw: Option<&Value>) -> Result<Picks, Value> {
    let address = raw
        .and_then(Value::as_object)
        .filter(|picks| picks.len() == 1)
        .and_then(|picks| picks.get(KEY))
        .and_then(Value::as_array)
        .filter(|addresses| addresses.len() == 1)
        .and_then(|addresses| addresses[0].as_str())
        .filter(|address| valid_mail_address(address));
    let Some(address) = address else {
        let mut reply = invalid("picks", "address_invalid");
        reply["message"] = json!(INVALID);
        return Err(why::invalid_address(reply));
    };
    Ok(Picks {
        mail_address: Some(address.into()),
        apps: Vec::new(),
        sites: Vec::new(),
        stores: Default::default(),
    })
}

pub(super) fn conflict(
    store: &AbilityGrants,
    agent_id: &str,
    picks: &Picks,
) -> Result<Option<Value>, StoreError> {
    let Some(address) = picks.mail_address.as_deref() else {
        return Ok(None);
    };
    Ok(store.mail_address_owner(agent_id, address)?.map(taken))
}

pub(super) fn taken(agent_id: String) -> Value {
    why::taken_address(&agent_id)
}

pub(super) fn name_in_batch(mut reply: Value) -> Value {
    reply["detail"]["ability"] = json!(MAIL_ADDRESS);
    reply["detail"]["abilities"] = json!([MAIL_ADDRESS]);
    reply
}
