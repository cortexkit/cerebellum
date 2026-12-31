use std::collections::BTreeMap;

use serde_json::Value;

use super::{decimal, Access};

const MODULE: &str = "cerebellum";
const SOURCE: &str = "apple_mail";

/// A registry row, not permission to read. Rule values are interpreted only
/// by the assigned Mail reader, which also checks their history.
#[derive(PartialEq, Eq)]
pub struct Assignment {
    id: String,
    revision: u64,
    address_id: String,
    address: String,
    rule: Value,
    history: Value,
    effective_ms: Option<u64>,
    state: String,
    source: String,
    computer: String,
    module: String,
}

impl Assignment {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn address_id(&self) -> &str {
        &self.address_id
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn rule(&self) -> &Value {
        &self.rule
    }

    pub fn history(&self) -> &Value {
        &self.history
    }

    pub fn effective_ms(&self) -> Option<u64> {
        self.effective_ms
    }

    pub fn active(&self) -> bool {
        self.state == "active"
    }

    fn from_row(row: &Value) -> Option<Self> {
        let id = string(row, "assignment_id")?;
        let state = row.get("state")?.as_str()?.to_owned();
        let effective_ms = match row.get("effective_ms") {
            None | Some(Value::Null) if state != "active" => None,
            Some(time) => Some(time.as_u64()?),
            None => return None,
        };
        ((1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .then_some(())?;
        let rule = row.get("rule")?.as_object()?;
        let history = row.get("history")?.as_array()?;
        Some(Self {
            id,
            revision: decimal(row.get("revision")?)?,
            address_id: string(row, "address_id")?,
            address: string(row, "address")?,
            rule: Value::Object(rule.clone()),
            history: Value::Array(history.clone()),
            effective_ms,
            state,
            source: string(row, "source")?,
            computer: string(row, "computer_id")?,
            module: string(row, "module_id")?,
        })
    }
}

fn string(row: &Value, key: &str) -> Option<String> {
    let text = row.get(key)?.as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

pub(super) fn retain(mut reply: Value) -> Option<Value> {
    // Moving out the raw rows does not walk them or hold up publication of a
    // wider-Mail restriction. Decode them only when assigned reading needs them.
    reply.as_object_mut()?.remove("assignments")
}

impl Access {
    pub(in crate::ability_grants::mail_limit) fn assignments(
        &self,
        owner: &str,
        computer: &str,
    ) -> Option<BTreeMap<String, Assignment>> {
        let mut local = BTreeMap::new();
        for row in self.assignments.as_ref()?.as_array()? {
            if row.get("agent_id")?.as_str()? != owner {
                return None;
            }
            let row = Assignment::from_row(row)?;
            if row.source == SOURCE
                && row.module == MODULE
                && row.computer == computer
                && local.insert(row.id.clone(), row).is_some()
            {
                return None;
            }
        }
        Some(local)
    }
}
