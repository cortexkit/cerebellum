//! Canonical forms shared by classification and ability packages.

use std::cmp::Ordering;

use serde_json::Value;

/// Canonicalize an HTTP or HTTPS origin, or preserve the opaque `null` origin.
/// Inputs with paths, queries, fragments, or credentials are refused.
pub fn canonical_origin(value: &str) -> Option<String> {
    if value == "null" {
        return Some("null".to_string());
    }
    let (scheme, authority) = value.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    if authority.is_empty() || authority.contains(['/', '?', '#', '@']) {
        return None;
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        let remaining = &rest[close + 1..];
        let port = if remaining.is_empty() {
            None
        } else {
            Some(remaining.strip_prefix(':')?)
        };
        (format!("[{host}]"), port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.contains(':') {
            return None;
        }
        (host.to_string(), Some(port))
    } else {
        (authority.to_string(), None)
    };
    if host.is_empty() || !host.is_ascii() {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let port = match port {
        Some(port) if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) => {
            let parsed = port.parse::<u16>().ok()?;
            if parsed == 0 {
                return None;
            }
            if (scheme == "http" && parsed == 80) || (scheme == "https" && parsed == 443) {
                None
            } else {
                Some(parsed.to_string())
            }
        }
        Some(_) => return None,
        None => None,
    };
    Some(match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// The canonical form of an origin a grant may name: an http or https scheme,
/// host and port, and nothing else.
///
/// `canonical_origin` also accepts the opaque origin `null`, because a live
/// page on about:blank, a data: URL or a sandboxed document really has that
/// origin and classification has to describe it. A grant must never name it:
/// `null` identifies no site, so the person asked to approve it cannot tell
/// what they are allowing, and every opaque document shares that one value, so
/// a grant for it would authorize reading all of them at once.
pub fn canonical_grant_origin(value: &str) -> Option<String> {
    canonical_origin(value).filter(|origin| origin != "null")
}

/// Serialize compact JSON with object keys ordered by their UTF-16 code units.
/// Numbers retain `serde_json`'s formatting, which matches RFC 8785 for integers
/// in the interoperable range (magnitude at most 2^53 − 1).
pub fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_canonical_json(value, &mut out);
    out
}

fn write_canonical_json(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(value) => out.extend_from_slice(if *value { b"true" } else { b"false" }),
        Value::Number(value) => out.extend_from_slice(value.to_string().as_bytes()),
        Value::String(value) => out.extend_from_slice(
            serde_json::to_string(value)
                .expect("string serialization")
                .as_bytes(),
        ),
        Value::Array(values) => {
            out.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    out.push(b',');
                }
                write_canonical_json(value, out);
            }
            out.push(b']');
        }
        Value::Object(values) => {
            let mut entries: Vec<_> = values.iter().collect();
            entries.sort_by(|(left, _), (right, _)| compare_utf16(left, right));
            out.push(b'{');
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index != 0 {
                    out.push(b',');
                }
                out.extend_from_slice(
                    serde_json::to_string(key)
                        .expect("key serialization")
                        .as_bytes(),
                );
                out.push(b':');
                write_canonical_json(value, out);
            }
            out.push(b'}');
        }
    }
}

/// Compare object member names by their UTF-16 code units, as RFC 8785 requires.
pub fn compare_utf16(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

#[cfg(test)]
mod tests {
    use super::canonical_json_bytes;

    #[test]
    fn canonical_json_pins_utf16_key_order_and_control_escape() {
        let value = serde_json::json!({"\u{E000}": false, "\u{10000}": "\u{001f}"});

        assert_eq!(
            canonical_json_bytes(&value),
            b"{\"\xf0\x90\x80\x80\":\"\\u001f\",\"\xee\x80\x80\":false}"
        );
    }
}
