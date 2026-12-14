use std::ops::Range;

use serde_json::Value;

use crate::InvokeError;

pub(crate) const MAX_BYTES: usize = 1024 * 1024;

pub(crate) fn output_size(len: u32) -> Result<(), InvokeError> {
    if len as usize > MAX_BYTES {
        return Err(InvokeError::OutputTooLarge);
    }
    Ok(())
}

pub(crate) fn range(ptr: u32, len: u32, memory_len: usize) -> Result<Range<usize>, InvokeError> {
    let start = ptr as usize;
    let end = start
        .checked_add(len as usize)
        .filter(|&end| end <= memory_len)
        .ok_or(InvokeError::AbiViolation)?;
    Ok(start..end)
}

pub(crate) fn unpack(packed: i64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

pub(crate) fn pack(ptr: u32, len: u32) -> i64 {
    (i64::from(ptr) << 32) | i64::from(len)
}

pub(crate) fn validate_reply(bytes: &[u8]) -> Result<(), InvokeError> {
    let text = std::str::from_utf8(bytes).map_err(|_| InvokeError::AbiViolation)?;
    let value: Value = serde_json::from_str(text).map_err(|_| InvokeError::AbiViolation)?;
    let Some(reply) = value.as_object().filter(|object| object.len() == 1) else {
        return Err(InvokeError::AbiViolation);
    };
    let [outer, inner] = count_wrapper_members(bytes);
    if outer == 1
        && (reply.contains_key("ok")
            || (inner == 2
                && reply
                    .get("error")
                    .and_then(Value::as_object)
                    .is_some_and(|error| {
                        error.len() == 2
                            && error.get("code").is_some_and(Value::is_string)
                            && error.get("message").is_some_and(Value::is_string)
                    })))
    {
        return Ok(());
    }
    Err(InvokeError::AbiViolation)
}

// serde_json verifies the syntax but its object maps collapse duplicate keys. On those
// already-validated bytes, each colon outside a string marks one member occurrence.
fn count_wrapper_members(bytes: &[u8]) -> [usize; 2] {
    let mut counts = [0; 2];
    let mut depth = 0;
    let mut string = false;
    let mut escaped = false;
    for &byte in bytes {
        if string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                string = false;
            }
        } else {
            match byte {
                b'"' => string = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                b':' if (1..=2).contains(&depth) => counts[depth - 1] += 1,
                _ => {}
            }
        }
    }
    counts
}
