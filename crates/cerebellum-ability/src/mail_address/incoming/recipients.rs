use super::{has_controls, one_field, readable_field, Fact};
use crate::{
    mail_address::{same_mail_address, valid_mail_address},
    mime::{
        address_encoded_word_steps, encoded_word, skip_comment, skip_quoted, sole_address, Header,
    },
};

const MAX_ENTRY_BYTES: usize = 2 * 1024;
const MAX_FIELD_STEPS: usize = 16_000_000;

pub(super) fn proof(
    headers: &[Header],
    to: &[Option<String>],
    cc: &[Option<String>],
    selected: Option<&str>,
) -> Fact<()> {
    let Some(selected) = selected.filter(|address| valid_mail_address(address)) else {
        return Fact::Unavailable;
    };
    let to = agrees(headers, "To", to, selected);
    if to == Ok(true) {
        return Fact::Value(());
    }
    match (to, agrees(headers, "Cc", cc, selected)) {
        (_, Ok(true)) => Fact::Value(()),
        (Ok(false), Ok(false)) => Fact::Absent,
        _ => Fact::Unavailable,
    }
}

fn agrees(
    headers: &[Header],
    name: &str,
    shown: &[Option<String>],
    selected: &str,
) -> Result<bool, ()> {
    let mut in_shown = false;
    for address in shown {
        let address = address.as_deref().ok_or(())?;
        if address.trim().is_empty() || has_controls(address) {
            return Err(());
        }
        in_shown |= same_mail_address(address, selected);
    }
    let Some(mut text) = one_field(headers, name)? else {
        return Ok(false);
    };
    if !readable_field(text) {
        return Err(());
    }
    let mut in_header = false;
    let mut steps_left = MAX_FIELD_STEPS;
    loop {
        let (entry, rest) = next_entry(text)?;
        // A series of individually bounded entries can still be expensive to decode.
        steps_left = steps_left
            .checked_sub(address_encoded_word_steps(entry))
            .ok_or(())?;
        let address = sole_address(entry).map_err(|_| ())?.ok_or(())?;
        in_header |= same_mail_address(&address, selected);
        let Some(rest) = rest else {
            return Ok(in_header && in_shown);
        };
        text = rest;
    }
}

/// Stop looking for commas at the entry limit, even inside a quoted string,
/// comment or encoded word. A comma exactly at the limit can end the entry.
fn next_entry(text: &str) -> Result<(&str, Option<&str>), ()> {
    let end = text.floor_char_boundary(MAX_ENTRY_BYTES);
    let truncated = end < text.len();
    let window = &text[..end];
    let mut chars = window.chars();
    while let Some(c) = chars.next() {
        match c {
            ',' => {
                let at = end - chars.as_str().len() - 1;
                return Ok((&text[..at], Some(&text[at + 1..])));
            }
            '(' if !skip_comment(&mut chars) => return Err(()),
            '"' => {
                skip_quoted(&mut chars).ok_or(())?;
            }
            '=' if chars.as_str().starts_with('?') => {
                let tail = chars.as_str();
                let word = encoded_word(tail);
                if word.is_empty() && truncated && !tail.contains([' ', '\t']) {
                    // A word ending beyond the limit might hide an apparent comma.
                    return Err(());
                }
                chars = tail[word.len()..].chars();
            }
            _ => {}
        }
    }
    if !truncated {
        Ok((text, None))
    } else if let Some(rest) = text[end..].strip_prefix(',') {
        Ok((window, Some(rest)))
    } else {
        Err(())
    }
}
