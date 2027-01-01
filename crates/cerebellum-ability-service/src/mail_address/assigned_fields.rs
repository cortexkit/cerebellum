//! Values common to an assigned Mail read and its notice. The registry, not
//! either caller, determines whether the assignment still applies.

use serde_json::Value;

pub(super) const MAX_ASSIGNMENT: usize = 64;

pub(super) fn is_token(s: &str, limit: usize) -> bool {
    (1..=limit).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn token(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|s| is_token(s, limit))
}

pub(super) fn revision(value: &Value) -> Option<u64> {
    decimal_revision(value.as_str()?)
}

pub(super) fn decimal_revision(decimal: &str) -> Option<u64> {
    if decimal.len() > 20
        || !decimal.bytes().all(|b| b.is_ascii_digit())
        || (decimal.len() > 1 && decimal.starts_with('0'))
    {
        return None;
    }
    decimal.parse().ok()
}
