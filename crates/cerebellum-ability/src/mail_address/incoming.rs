//! Incoming header facts that the raw headers and Mail's readings agree on.
//! No body, source events or matching rules are needed here.

mod recipients;
mod subject;
#[cfg(test)]
mod subject_tests;
#[cfg(test)]
mod tests;

use super::{same_mail_address, valid_mail_address};
use crate::mime::{self, Header};

const MAX_FIELD_BYTES: usize = 128 * 1024;
const MAX_FIELD_WORDS: usize = 2_000;

/// A checked value, no value, or a fact that couldn't be checked.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Fact<T> {
    Value(T),
    Absent,
    Unavailable,
}

/// The facts from one set of headers and the corresponding Mail readings.
#[derive(Clone, Eq, PartialEq)]
pub struct Facts {
    /// The one address in `From`, in its original spelling.
    pub sender: Fact<String>,
    /// Mail's decoded `Subject`, checked against the raw field and left uncut.
    pub subject: Fact<String>,
    /// `Value(())` proves the selected address in the same field on both sides.
    pub recipient: Fact<()>,
}

/// Check incoming headers against Mail's readings, including its decoded
/// Subject. `to` and `cc` are Mail's lists of addresses, not display names.
/// Missing entries are significant.
pub fn facts(
    headers: Option<&str>,
    shown_sender: Option<&str>,
    shown_subject: Option<&str>,
    to: &[Option<String>],
    cc: &[Option<String>],
    selected: Option<&str>,
) -> Facts {
    let Some((block, headers)) =
        headers.and_then(|block| Some((block, mime::raw_headers(block).ok()?)))
    else {
        return Facts {
            sender: Fact::Unavailable,
            subject: Fact::Unavailable,
            recipient: Fact::Unavailable,
        };
    };
    Facts {
        sender: sender(&headers, shown_sender),
        subject: subject::checked(block, &headers, shown_subject),
        recipient: recipients::proof(&headers, to, cc, selected),
    }
}

fn sender(headers: &[Header], shown: Option<&str>) -> Fact<String> {
    match (from_address(headers), shown) {
        (Ok(None), None) => Fact::Absent,
        (Ok(Some(address)), Some(shown))
            if valid_mail_address(&address)
                && !has_controls(shown)
                && same_mail_address(&address, displayed_address(shown)) =>
        {
            Fact::Value(address)
        }
        _ => Fact::Unavailable,
    }
}

pub(crate) enum FromError {
    NotOneAddress,
    Unreadable,
}

/// Read the sole address of an unrepeated `From`; `None` means no `From`.
pub(crate) fn from_address(headers: &[Header]) -> Result<Option<String>, FromError> {
    let Some(from) = one_field(headers, "From").map_err(|()| FromError::NotOneAddress)? else {
        return Ok(None);
    };
    mime::sole_address(from)
        .map_err(|_| FromError::Unreadable)?
        .map(Some)
        .ok_or(FromError::NotOneAddress)
}

pub(crate) fn displayed_address(shown: &str) -> &str {
    // A name can contain a `<`, so the last one begins the address.
    let shown = shown.trim();
    shown
        .strip_suffix('>')
        .and_then(|text| text.rsplit_once('<'))
        .map_or(shown, |(_, address)| address.trim())
}

fn one_field<'a>(headers: &'a [Header], name: &str) -> Result<Option<&'a str>, ()> {
    let mut fields = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
    let first = fields.next().map(|h| h.value.as_str());
    if fields.next().is_some() {
        return Err(());
    }
    Ok(first)
}

fn has_controls(value: &str) -> bool {
    value.chars().any(|c| c != '\t' && c.is_control())
}

fn readable_field(value: &str) -> bool {
    value.len() <= MAX_FIELD_BYTES
        && value.match_indices("=?").nth(MAX_FIELD_WORDS).is_none()
        && !has_controls(value)
}
