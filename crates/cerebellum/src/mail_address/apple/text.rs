//! The text of one mail.

use std::{collections::HashMap, time::Instant};

use cerebellum_ability::{items::BodyState, mime};

use super::{
    super::SourceError,
    asking::Asking,
    raw::{Fact, Inbox, RawMail},
    slow::Part,
};

/// Mail took 2 seconds for the source of a mail with 20 MB, all the time that
/// one event about a mail may take.
pub(super) const MAX_SOURCE_BYTES: i64 = 4 * 1024 * 1024;

pub(super) struct Text {
    pub body: Option<String>,
    pub state: BodyState,
    /// The names of the parts in the order of the mail, if its source was read.
    parts: Vec<String>,
}

impl Text {
    /// Mail names attachments in an order of its own. Puts them in the order of
    /// the mail as far as that is known.
    pub(super) fn in_order(&self, mut names: Vec<String>) -> Vec<String> {
        let mut places = HashMap::new();
        for (place, part) in self.parts.iter().enumerate() {
            places.entry(part).or_insert(place);
        }
        names.sort_by_key(|name| places.get(name).copied().unwrap_or(usize::MAX));
        names
    }
}

/// Reads the text with the same parser as the Mail ability, so that both mean
/// the same by a body and its state. A mail that is large or that the parser
/// refuses comes with the text Mail shows instead. If Mail didn't answer in time
/// for the text before, it isn't asked again: the caller gets the rest of the mail.
pub(super) fn read<R: RawMail>(
    asking: &Asking<'_, R>,
    inbox: &Inbox,
    number: u64,
) -> Result<Text, SourceError> {
    let silent = [Part::Text, Part::Headers];
    if silent.map(|part| asking.passes_over(inbox, number, part)) != [false; 2] {
        return Ok(undecodable());
    }
    let size = asking
        .facts_of(inbox, number, &[Fact::Size])?
        .and_then(|mut facts| facts.number(Fact::Size));
    if size.is_some_and(|size| size <= MAX_SOURCE_BYTES) {
        let source = asking
            .facts_of(inbox, number, &[Fact::Source])?
            .and_then(|mut facts| facts.text(Fact::Source)?);
        if let Some(source) = source {
            if let Some(text) = parsed(&source, asking.deadline) {
                return Ok(text);
            }
            // Parsing took all the time, so Mail can't be asked for its text.
            // Everything else about the mail is known already.
            if Instant::now() >= asking.deadline {
                return Ok(undecodable());
            }
        }
    }
    let shown = |fact| -> Result<Option<String>, SourceError> {
        let facts = asking.facts_of(inbox, number, &[fact])?;
        Ok(facts.and_then(|mut facts| facts.text(fact)?))
    };
    let Some(content) = shown(Fact::Content)? else {
        return Ok(undecodable());
    };
    if content.trim().is_empty() {
        return Ok(Text {
            body: None,
            state: BodyState::NoText,
            parts: Vec::new(),
        });
    }
    let html = shown(Fact::Headers)?.is_some_and(|headers| is_html(&headers, asking.deadline));
    Ok(Text {
        body: Some(content),
        state: if html { BodyState::Html } else { BodyState::Ok },
        parts: Vec::new(),
    })
}

fn undecodable() -> Text {
    Text {
        body: None,
        state: BodyState::Undecodable,
        parts: Vec::new(),
    }
}

/// None for a source that isn't one character for each byte, or that the
/// parser refuses or can't finish in time.
pub(super) fn parsed(source: &str, until: Instant) -> Option<Text> {
    let bytes: Option<Vec<u8>> = source
        .chars()
        .map(|character| u8::try_from(character).ok())
        .collect();
    let message = mime::parse_uncut(&bytes?, Some(until)).ok()?;
    // Mail knows more ways to write a text than the parser does.
    (message.body_state != BodyState::Undecodable).then(|| Text {
        body: message.body,
        state: message.body_state,
        parts: message
            .parts
            .into_iter()
            .filter_map(|part| part.file_name)
            .collect(),
    })
}

/// Whether the mail as a whole is HTML. For a mail of several parts Mail
/// doesn't say which one it shows.
fn is_html(headers: &str, until: Instant) -> bool {
    mime::media_type(headers, Some(until)).is_ok_and(|kind| kind == "text/html")
}
