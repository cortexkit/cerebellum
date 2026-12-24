use std::collections::HashSet;

use serde_json::Value;

use crate::{label::shows_something, package::contains_control};

use super::{raw::unique_all_levels, DraftError, DraftReason, DraftReason::*};

mod hidden;
#[cfg(test)]
mod tests;

const MAX_RAW_BYTES: usize = 512 * 1024;
const MAX_RECIPIENTS: usize = 50;
pub(crate) const MAX_SUBJECT_SCALARS: usize = 200;
const MAX_BODY_BYTES: usize = 65_536;
const REQUIRED_MEMBERS: [&str; 3] = ["to", "subject", "body"];

/// Checked draft content. What the person sees, what Mail gets and what is compared
/// afterwards all come from here. It is as decoded from the request, but for blanks
/// and line breaks that look like the usual ones and could carry data: they are the
/// usual ones here.
pub struct MailDraft {
    from: Option<String>,
    to: Vec<String>,
    subject: String,
    body: String,
}

impl MailDraft {
    /// An email that isn't decoded from one request, such as a reply. The same
    /// rules decide what it may hold.
    pub fn new(
        from: Option<&str>,
        to: &[&str],
        subject: &str,
        body: &str,
    ) -> Result<Self, DraftError> {
        if !(1..=MAX_RECIPIENTS).contains(&to.len()) {
            return Err(refuse("/to", CountOutOfRange));
        }
        let mut seen = HashSet::with_capacity(to.len());
        for (index, recipient) in to.iter().enumerate() {
            let (local, domain) = address_parts(recipient)
                .ok_or_else(|| refuse(format!("/to/{index}"), AddressInvalid))?;
            if !seen.insert((local, domain.to_ascii_lowercase())) {
                return Err(refuse(format!("/to/{index}"), NotUnique));
            }
        }
        check_text(subject, TextField::Subject).map_err(|reason| refuse("/subject", reason))?;
        check_body(body).map_err(|reason| refuse("/body", reason))?;
        if from.is_some_and(|address| address_parts(address).is_none()) {
            return Err(refuse("/from", FromInvalid));
        }
        Ok(Self {
            from: from.map(str::to_owned),
            to: to.iter().map(|address| (*address).to_owned()).collect(),
            subject: hidden::with_usual_blanks(subject),
            body: hidden::with_usual_blanks(body),
        })
    }

    pub fn from(&self) -> Option<&str> {
        self.from.as_deref()
    }

    pub fn to(&self) -> &[String] {
        &self.to
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn body(&self) -> &str {
        &self.body
    }
}

pub(super) fn decode(raw: &[u8]) -> Result<MailDraft, DraftError> {
    if raw.len() > MAX_RAW_BYTES {
        return Err(refuse("", TooLarge));
    }
    unique_all_levels(raw)?;
    let value: Value = serde_json::from_slice(raw).map_err(|_| refuse("", NotJson))?;
    let object = value.as_object().ok_or_else(|| refuse("", WrongType))?;
    if object
        .keys()
        .any(|key| key != "from" && !REQUIRED_MEMBERS.contains(&key.as_str()))
    {
        return Err(refuse("", MemberUnknown));
    }
    if REQUIRED_MEMBERS
        .iter()
        .any(|key| !object.contains_key(*key))
    {
        return Err(refuse("", MemberMissing));
    }
    let to = object["to"]
        .as_array()
        .ok_or_else(|| refuse("/to", WrongType))?;
    let recipients = to.iter().enumerate().map(|(index, value)| {
        value
            .as_str()
            .ok_or_else(|| refuse(format!("/to/{index}"), WrongType))
    });
    // Check every type before checking values, even when the recipient count is too high.
    let to = recipients.collect::<Result<Vec<_>, _>>()?;
    let subject = object["subject"]
        .as_str()
        .ok_or_else(|| refuse("/subject", WrongType))?;
    let body = object["body"]
        .as_str()
        .ok_or_else(|| refuse("/body", WrongType))?;
    let from = object
        .get("from")
        .map(|value| value.as_str().ok_or_else(|| refuse("/from", WrongType)))
        .transpose()?;

    MailDraft::new(from, &to, subject, body)
}

/// Check the text of an email, whichever request member it came in.
pub fn check_body(text: &str) -> Result<(), DraftReason> {
    check_text(text, TextField::Body)
}

/// Split a bare address only if it matches the command decoder's grammar. The
/// apostrophe is in it because people have one in their name.
pub fn address_parts(address: &str) -> Option<(&str, &str)> {
    if address.len() > 254 {
        return None;
    }
    let (local, domain) = address.split_once('@')?;
    let valid_local = local.len() <= 64
        && local.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'\''))
        });
    (valid_local && valid_domain(domain)).then_some((local, domain))
}

/// Whether two eligible addresses have the same local part and ASCII-folded domain.
pub fn address_eq(first: &str, second: &str) -> bool {
    match (address_parts(first), address_parts(second)) {
        (Some((left, left_domain)), Some((right, right_domain))) => {
            left == right && left_domain.eq_ignore_ascii_case(right_domain)
        }
        _ => false,
    }
}

/// Check the domain grammar used for bare addresses and recipient domain scopes.
pub fn valid_domain(domain: &str) -> bool {
    domain.contains('.')
        && domain.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

enum TextField {
    Subject,
    Body,
}

fn check_text(text: &str, field: TextField) -> Result<(), DraftReason> {
    let (length, max) = match field {
        TextField::Subject => (text.chars().count(), MAX_SUBJECT_SCALARS),
        TextField::Body => (text.len(), MAX_BODY_BYTES),
    };
    if !(1..=max).contains(&length) {
        return Err(LengthOutOfRange);
    }
    let body = matches!(field, TextField::Body);
    if text.chars().any(|c| {
        if body {
            !matches!(c, '\n' | '\t') && control(c)
        } else {
            refused_in_subject(c)
        }
    }) {
        return Err(TextControl);
    }
    if !shows_something(text) {
        return Err(Blank);
    }
    if hidden::hides_something(text) {
        return Err(TextControl);
    }
    Ok(())
}

fn refused_in_subject(c: char) -> bool {
    matches!(c, '\u{2028}' | '\u{2029}') || control(c)
}

/// `text` without what a subject may not hold. A control character becomes a
/// space, because it can stand between two words, and so does a blank of an
/// unusual kind. A character that shows nothing goes, and so do the marks and
/// blanks that a row has too many.
pub(crate) fn clean_subject(text: &str) -> String {
    let text = hidden::without_excess_marks(text);
    let clean = |(at, &c): (usize, &char)| match c {
        c if refused_in_subject(c) => Some(' '),
        c => (!hidden::is_hidden(&text, at)).then_some(c),
    };
    let text: Vec<char> = text.iter().enumerate().filter_map(clean).collect();
    hidden::with_plain_blanks(&text)
}

fn control(c: char) -> bool {
    !hidden::depends_on_its_place(c) && contains_control(c.encode_utf8(&mut [0; 4]))
}

fn refuse(field: impl Into<String>, reason: DraftReason) -> DraftError {
    DraftError {
        field: field.into(),
        reason,
    }
}
