use std::collections::HashSet;

use cerebellum_ability::app_command::address_parts;
use serde_json::{Map, Value};

use crate::email_rules::{Effect, ReviewedAccount};

use super::super::ability_access::{invalid, member, pointer};
use super::SENDERS_LIST;

pub(super) enum Params<'a> {
    List,
    Add(AddParams<'a>),
}

pub(super) struct AddParams<'a> {
    pub(super) agent_id: &'a str,
    pub(super) accounts: Vec<ReviewedAccount>,
    pub(super) kind: &'a str,
    pub(super) value: Option<&'a str>,
    pub(super) effect: Effect,
    pub(super) replaces: Option<&'a str>,
}

impl<'a> Params<'a> {
    pub(super) fn parse(method: &str, request: &'a Map<String, Value>) -> Result<Self, Value> {
        let params = member(request, "params", "/params", Value::as_object)?;
        let list = method == SENDERS_LIST;
        let fields = if list {
            &["agent_id"][..]
        } else {
            &["agent_id", "accounts", "recipients", "effect", "replaces"][..]
        };
        only(params, "", fields)?;
        let agent_id = member(params, "agent_id", "/agent_id", Value::as_str)?;
        if !(1..=128).contains(&agent_id.len()) || !agent_id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(invalid("/agent_id", "invalid_value"));
        }
        if list {
            return Ok(Self::List);
        }

        let accounts = member(params, "accounts", "/accounts", Value::as_array)?
            .iter()
            .enumerate()
            .map(|(index, account)| parse_account(index, account))
            .collect::<Result<_, _>>()?;
        let recipients = member(params, "recipients", "/recipients", Value::as_object)?;
        only(recipients, "/recipients", &["kind", "value"])?;
        let kind = member(recipients, "kind", "/recipients/kind", Value::as_str)?;
        let value = optional_str(recipients, "value", "/recipients/value")?;
        let effect = match member(params, "effect", "/effect", Value::as_str)? {
            "allow" => Effect::Allow,
            "block" => Effect::Block,
            _ => return Err(invalid("/effect", "invalid_value")),
        };
        let replaces = optional_str(params, "replaces", "/replaces")?;
        Ok(Self::Add(AddParams {
            agent_id,
            accounts,
            kind,
            value,
            effect,
            replaces,
        }))
    }
}

impl AddParams<'_> {
    pub(super) fn valid_account_structure(&self) -> bool {
        let mut ids = HashSet::new();
        let mut addresses = HashSet::new();
        !self.accounts.is_empty()
            && self.accounts.iter().all(|account| {
                !account.mail_account_id.is_empty()
                    && ids.insert(&account.mail_account_id)
                    && !account.addresses.is_empty()
                    && account.addresses.iter().all(|address| {
                        // Invalid addresses are reported as changed scope by the
                        // live Mail check, not as malformed request fields here.
                        address_parts(address).is_none_or(|(local, domain)| {
                            addresses.insert((local, domain.to_ascii_lowercase()))
                        })
                    })
            })
    }
}

fn parse_account(index: usize, account: &Value) -> Result<ReviewedAccount, Value> {
    let path = format!("/accounts/{index}");
    let account = account
        .as_object()
        .ok_or_else(|| invalid(&path, "wrong_type"))?;
    only(account, &path, &["mail_account_id", "addresses"])?;
    let mail_account_id = member(
        account,
        "mail_account_id",
        &format!("{path}/mail_account_id"),
        Value::as_str,
    )?
    .into();
    let path = format!("{path}/addresses");
    let addresses = member(account, "addresses", &path, Value::as_array)?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid(format!("{path}/{index}"), "wrong_type"))
        })
        .collect::<Result<_, _>>()?;
    Ok(ReviewedAccount {
        mail_account_id,
        addresses,
    })
}

fn only(object: &Map<String, Value>, path: &str, fields: &[&str]) -> Result<(), Value> {
    match object
        .keys()
        .filter(|key| !fields.contains(&key.as_str()))
        .min()
    {
        Some(key) => Err(invalid(pointer(path, key), "unknown_field")),
        None => Ok(()),
    }
}

fn optional_str<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<&'a str>, Value> {
    object
        .get(key)
        .map(|value| value.as_str().ok_or_else(|| invalid(path, "wrong_type")))
        .transpose()
}
