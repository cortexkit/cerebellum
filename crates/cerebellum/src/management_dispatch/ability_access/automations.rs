//! The operator can still query the list even when we offer no automations.
use serde_json::{json, Map, Value};

use super::{invalid, member, pointer};
use crate::Planes;

pub(super) fn reply(planes: &Planes, request: &Map<String, Value>) -> Value {
    let params = match member(request, "params", "/params", Value::as_object) {
        Ok(params) => params,
        Err(refused) => return refused,
    };
    if let Some(key) = params.keys().min() {
        return invalid(pointer("", key), "unknown_field");
    }
    let complete = planes
        .management
        .abilities
        .ability_grants
        .as_ref()
        .is_some_and(|store| store.check_store_readable().is_ok());
    json!({"result": {"complete": complete, "items": []}})
}
