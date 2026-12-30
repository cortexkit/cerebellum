use base64::{engine::general_purpose::STANDARD, Engine as _};
use encoding_rs::Encoding;

use super::{has_controls, one_field, Fact, Header, MAX_FIELD_BYTES, MAX_FIELD_WORDS};

pub(super) fn checked(block: &str, headers: &[Header], shown: Option<&str>) -> Fact<String> {
    match (one_field(headers, "Subject"), shown) {
        (Ok(None), None) => Fact::Absent,
        (Ok(Some(unfolded)), Some(shown)) if readable(unfolded.trim_start_matches([' ', '\t'])) => {
            // The validated headers tell us which field to trust, but no longer
            // tell us which of its spaces and tabs came from folded lines.
            let checked = wire_value(block)
                .filter(|value| value.len() <= MAX_FIELD_BYTES)
                .and_then(decode)
                .is_some_and(|decoded| agrees(&decoded, shown));
            if checked {
                Fact::Value(shown.to_owned())
            } else {
                Fact::Unavailable
            }
        }
        _ => Fact::Unavailable,
    }
}

fn readable(value: &str) -> bool {
    value.len() <= MAX_FIELD_BYTES
        && !has_controls(value)
        && value
            .match_indices("=?")
            // Base64 padding followed by the closing `?=` isn't a word start.
            .filter(|(at, _)| value.as_bytes().get(at + 2) != Some(&b'='))
            .nth(MAX_FIELD_WORDS)
            .is_none()
}

/// Find the value in an already validated block, preserving its line breaks.
fn wire_value(block: &str) -> Option<&str> {
    let mut end = 0;
    for line in block.split_inclusive('\n') {
        end += line.len();
        if matches!(line, "\n" | "\r\n") {
            break;
        }
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let (name, value) = line.split_once(':')?;
        if name.trim_ascii_end().eq_ignore_ascii_case("Subject") {
            let start = end - value.len();
            end += block[end..]
                .split_inclusive('\n')
                .take_while(|line| line.starts_with([' ', '\t']))
                .map(str::len)
                .sum::<usize>();
            let field = &block[start..end];
            return Some(
                field
                    .strip_suffix("\r\n")
                    .or_else(|| field.strip_suffix('\n'))
                    .unwrap_or(field)
                    .trim_start_matches([' ', '\t']),
            );
        }
    }
    None
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn is_raw_space(byte: u8) -> bool {
    is_space(byte) || matches!(byte, b'\r' | b'\n')
}

/// Decode left to right. A malformed word ends the check instead of looking
/// for another possible end of that word. Newlines in the result mark folds;
/// neither the plain text nor any decoded word can contribute a newline.
fn decode(mut value: &str) -> Option<String> {
    let mut decoded = String::with_capacity(value.len());
    let mut previous_word = false;
    while let Some(&first) = value.as_bytes().first() {
        if is_raw_space(first) {
            let rest = value.trim_start_matches([' ', '\t', '\r', '\n']);
            let space = &value[..value.len() - rest.len()];
            if !previous_word || !rest.starts_with("=?") {
                if space.contains('\n') {
                    decoded.push('\n');
                } else {
                    decoded.push_str(space);
                }
            }
            value = rest;
        } else if let Some(word) = value.strip_prefix("=?") {
            value = decode_word(word, &mut decoded)?;
            previous_word = true;
        } else {
            let end = value.as_bytes()[1..]
                .iter()
                .copied()
                .position(|byte| is_raw_space(byte) || byte == b'=')
                .map_or(value.len(), |position| position + 1);
            let (literal, rest) = value.split_at(end);
            decoded.push_str(literal);
            value = rest;
            previous_word = false;
        }
    }
    (!decoded.contains('\u{fffd}')).then_some(decoded)
}

fn decode_word<'a>(word: &'a str, decoded: &mut String) -> Option<&'a str> {
    let (charset, rest) = word.split_once('?')?;
    if !charset.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    let (transfer, rest) = rest.split_at_checked(2)?;
    let (payload, end) = rest.split_once('?')?;
    let tail = end.strip_prefix('=')?;
    if payload.is_empty() || !payload.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    let bytes = match transfer.as_bytes() {
        b"B?" | b"b?" => STANDARD.decode(payload).ok()?,
        b"Q?" | b"q?" => decode_q(payload)?,
        _ => return None,
    };
    if charset.eq_ignore_ascii_case("us-ascii") || charset.eq_ignore_ascii_case("ascii") {
        if !bytes.is_ascii() {
            return None;
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        if has_controls(text) {
            return None;
        }
        decoded.push_str(text);
    } else {
        let charset = Encoding::for_label_no_replacement(charset.as_bytes())?;
        let text = charset.decode_without_bom_handling_and_without_replacement(&bytes)?;
        if has_controls(&text) {
            return None;
        }
        decoded.push_str(&text);
    }
    Some(tail)
}

fn decode_q(payload: &str) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(payload.len());
    let mut bytes = payload.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'_' => b' ',
            b'=' => hex(bytes.next()?)? * 16 + hex(bytes.next()?)?,
            byte => byte,
        });
    }
    Some(decoded)
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn agrees(decoded: &str, shown: &str) -> bool {
    let mut shown = runs(shown, is_space);
    for expected in runs(decoded, |byte| is_space(byte) || byte == b'\n') {
        let Some(actual) = shown.next() else {
            return false;
        };
        if expected.contains('\n') {
            if !is_space(actual.as_bytes()[0]) || !agrees_with_folds(expected, actual) {
                return false;
            }
        } else if expected != actual {
            return false;
        }
    }
    shown.next().is_none()
}

fn runs(mut text: &str, space: impl Fn(u8) -> bool) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        let first = space(*text.as_bytes().first()?);
        let end = text.bytes().position(|byte| space(byte) != first);
        let (run, rest) = text.split_at(end.unwrap_or(text.len()));
        text = rest;
        Some(run)
    })
}

fn agrees_with_folds(expected: &str, shown: &str) -> bool {
    let mut segments = expected.split('\n').peekable();
    let Some(mut remaining) = shown.strip_prefix(segments.next().unwrap_or_default()) else {
        return false;
    };
    // A fold consumes at least one whitespace byte. Spaces or tabs that came
    // from an encoded word bordering the fold are still matched literally.
    while let Some(segment) = segments.next() {
        let Some(rest) = remaining.get(1..) else {
            return false;
        };
        if segments.peek().is_none() {
            return rest.ends_with(segment);
        }
        let Some((_, rest)) = rest.split_once(segment) else {
            return false;
        };
        remaining = rest;
    }
    false
}
