use std::time::Instant;

use super::{AppleMail, Failure, Loopback, RawMail, Result, Session, Value};
use crate::mail_address::{
    apple::{raw::Fact, text},
    assigned::{
        open::{Body, Open, OpenResult, Opened},
        scan::Row,
    },
};

impl<R: RawMail> AppleMail<R> {
    pub(in crate::mail_address) fn open_assigned(
        &mut self,
        open: Open,
        loopback: Loopback,
        deadline: Instant,
    ) -> OpenResult {
        if !open.has_matching_scope() {
            return OpenResult::Refused;
        }
        match self.assigned_question(deadline, |session| session.open(&open, loopback)) {
            Ok(body) => OpenResult::Opened(Box::new(Opened {
                row: Row {
                    reference: open.reference,
                },
                body,
            })),
            Err(Failure::MessageGone | Failure::MessageChanged) => OpenResult::Refused,
            Err(reason) => OpenResult::Incomplete(reason),
        }
    }
}

impl<R: RawMail> Session<'_, R> {
    fn open(&self, open: &Open, loopback: Loopback) -> Result<Body> {
        let mail = &open.reference.checked;
        let bound = self.bind(&open.binding, loopback)?;
        bound.listing()?.require_message(mail)?;
        let value = |fact| bound.fact(&mail.inbox, mail.number, fact);
        let Value::Number(size) = value(Fact::Size)? else {
            return Err(Failure::Fact);
        };
        let check = || bound.full_check([mail], open.decide.as_ref()).map(|_| ());
        let shown = |fact| match value(fact)? {
            Value::Text(text) => Ok(text),
            _ => Err(Failure::Fact),
        };

        if (0..=text::MAX_SOURCE_BYTES).contains(&size) {
            check()?;
            let source = shown(Fact::Source)?;
            if let Some(body) = parse_source(source.as_deref(), self.asking.deadline)? {
                check()?;
                return Ok(body);
            }
        }

        check()?;
        let content = shown(Fact::Content)?;
        check()?;
        Ok(match content {
            Some(text) if text.trim().is_empty() => Body::NoText,
            Some(text) => Body::Text(text),
            None => Body::Undecodable,
        })
    }
}

fn parse_source(source: Option<&str>, deadline: Instant) -> Result<Option<Body>> {
    // Mail returns one Unicode scalar per original byte. The UTF-8 length is
    // an upper bound, not the size to enforce for high bytes.
    let max = text::MAX_SOURCE_BYTES as usize;
    let parsed = source
        .filter(|source| source.len() <= max || source.chars().nth(max).is_none())
        .and_then(|source| text::parsed(source, deadline));
    // The MIME parser reports expiry as a parse failure. Do not treat that
    // as an unusable source and ask Mail for another body.
    if Instant::now() >= deadline {
        return Err(Failure::Deadline);
    }
    Ok(parsed.map(|text| match text.body {
        Some(body) if !body.is_empty() => Body::Text(body),
        _ => Body::NoText,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_expiry_is_not_an_unusable_source() {
        let source = "Content-Type: text/plain\r\n\r\nText";
        assert_eq!(
            parse_source(Some(source), Instant::now()).err(),
            Some(Failure::Deadline)
        );
    }
}
