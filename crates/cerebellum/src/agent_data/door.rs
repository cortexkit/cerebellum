//! Calls and result decoding for the backup module's session endpoint.

use super::{error, unavailable, ErrorBody, RefusalCode};
use cerebellum_ability::package::parse_json_with_unique_members;
use cerebellum_core::peer_route::BoxFuture;
use serde_json::Value;
use std::time::Duration;

pub(crate) const REQUEST_LIMIT: Duration = Duration::from_secs(15);

pub(crate) trait Door: Send + Sync {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, ErrorBody>>;
}

pub(crate) fn decode_result(method: &str, params: &Value, body: &[u8]) -> Result<Value, ErrorBody> {
    // A duplicated member can conceal a conflicting offset or digest if
    // decoded directly into a JSON value, which keeps only the last value.
    let plain = matches!(
        (method, params.get("cutId")),
        ("session.digest", _) | ("session.read", None)
    );
    let mut reply: Value = if plain {
        parse_json_with_unique_members(body).map_err(|_| unavailable("invalid session reply"))?
    } else {
        serde_json::from_slice(body).map_err(unavailable)?
    };
    reply
        .as_object_mut()
        .and_then(|object| object.remove("result"))
        .filter(|result| !plain || result.is_object())
        .ok_or_else(|| unavailable("door reply has no valid result"))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn unhex(text: &str) -> Result<Vec<u8>, ErrorBody> {
    if !text.len().is_multiple_of(2) || !is_lower_hex(text) {
        return Err(error(
            RefusalCode::DigestMismatch,
            "invalid hex in marks stream",
        ));
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(unavailable))
        .collect()
}
