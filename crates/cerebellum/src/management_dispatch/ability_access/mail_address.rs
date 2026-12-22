//! The Mail Address settings field takes text, not an id from an approval card.

use cerebellum_ability::{
    mail_address::{valid_mail_address, MAX_MAIL_ADDRESS_BYTES},
    package::{Package, MAIL_ADDRESS},
};
use serde_json::{json, Value};

use super::{invalid, AbilityVersion, GrantRow};
use crate::ability_grants::{card_text, AbilityGrants, Picks, StoreError};

// Provisional settings copy, pending approval.
const LABEL: &str = "Email address";
const ITEM_NOUN: &str = "email address";
const HINT: &str = "The Fonso gets mail to this address when it arrives in Mail.";
const INVALID: &str = "Enter one email address, such as billing@example.com.";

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

pub(super) fn choices(
    package: &Package,
    version: &AbilityVersion,
    saved: Option<&GrantRow>,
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
            "key": KEY, "label": LABEL, "item_noun": ITEM_NOUN,
            "options": options, "min": 1, "max": 1,
            "input": {"kind": "email", "max_bytes": MAX_MAIL_ADDRESS_BYTES, "hint": HINT},
        }],
    });
    if let Some(address) = address {
        result["picks"] = json!({KEY: [address]});
    }
    json!({"result": result})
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
        return Err(reply);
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
    json!({"outcome": "address_taken", "detail": {"agent_id": agent_id}})
}

pub(super) fn name_in_batch(mut reply: Value) -> Value {
    reply["detail"]["ability"] = json!(MAIL_ADDRESS);
    reply["detail"]["abilities"] = json!([MAIL_ADDRESS]);
    reply
}
