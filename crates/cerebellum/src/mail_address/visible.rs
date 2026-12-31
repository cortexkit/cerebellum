//! Which mail exists for a Fonso that may read the mail for one address.

use std::{future::Future, time::Instant};

use cerebellum_ability::mail_address::same_mail_address;
use serde_json::{json, Value};

use super::{
    id::MailId, Details, Found, FullMail, InboxMail, Lookup, MailKey, Original, SourceError,
};

/// The source only answers with mail from an account's inbox, and leaves out
/// a mail when it can't read one of these facts. This must run on the complete
/// recipient lists, before a reply shortens them.
pub(crate) fn is_visible(mail: &InboxMail, address: &str) -> bool {
    !mail.junk
        && mail
            .to
            .iter()
            .chain(&mail.cc)
            .any(|recipient| same_mail_address(&recipient.address, address))
}

/// A mail the Fonso may see, with the id that names it.
pub(crate) struct Visible<T> {
    pub id: String,
    pub mail: T,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadError {
    /// Deliberately says nothing about why: gone, moved, junk, for another
    /// address, unreadable and never existed all look the same.
    NotFound,
    InvalidCursor,
    Source(SourceError),
    Guard(crate::ability_grants::GuardRefusal),
}

impl From<SourceError> for ReadError {
    fn from(error: SourceError) -> Self {
        Self::Source(error)
    }
}

impl ReadError {
    pub(crate) fn reply(self) -> Value {
        match self {
            Self::NotFound => json!({"outcome": "mail_not_found"}),
            Self::InvalidCursor => crate::ability::args_invalid(),
            Self::Source(error) => error.reply(),
            Self::Guard(reason) => match crate::ability_runtime::Failure::from(reason) {
                crate::ability_runtime::Failure::Reply(reply) => reply,
                _ => json!({"outcome": reason.code()}),
            },
        }
    }

    #[cfg(test)]
    pub(super) fn unguarded_source_error(self) -> SourceError {
        match self {
            Self::Source(error) => error,
            other => panic!("expected a source error from an unguarded question, got {other:?}"),
        }
    }
}

/// Reads the details of mails found on a page. Each slot belongs to the key at
/// the same place, and the last keys can be without one. The mail counts as gone
/// when it is no longer visible, or when its number now belongs to another mail.
pub(crate) async fn details(
    worker: super::worker::Questions<'_>,
    address: &str,
    keys: &[MailKey],
    deadline: Instant,
) -> Result<Vec<Found<Visible<Details>>>, ReadError> {
    let found = worker
        .details(keys.to_vec(), address.to_owned(), deadline)
        .await?;
    Ok(keys
        .iter()
        .zip(found)
        .map(|(key, found)| {
            let mail = match found {
                Found::Mail(mail) => mail,
                Found::Gone => return Found::Gone,
                Found::Unreadable => return Found::Unreadable,
            };
            if mail.mail.key != *key || !is_visible(&mail.mail, address) {
                return Found::Gone;
            }
            // Without an id the Fonso can't be told of it either.
            MailId::mint(key).map_or(Found::Unreadable, |id| Found::Mail(Visible { id, mail }))
        })
        .collect())
}

/// Reads one mail by an id from an earlier reply. The returned id has the
/// number Mail uses now, so it can differ from the one given.
pub(crate) async fn read(
    worker: super::worker::Questions<'_>,
    address: &str,
    id: &str,
    deadline: Instant,
) -> Result<Visible<FullMail>, ReadError> {
    let ask = |lookup| worker.one(lookup, address.to_owned(), deadline);
    find(address, id, ask, |mail| &mail.details.mail).await
}

/// The same mail as [`read`] finds, with what a reply needs of it and what `take` made of
/// that ([`MailWorker::original`]).
#[cfg_attr(
    not(mail_address_reviewed),
    allow(dead_code, reason = "only a build with the review key can reply")
)]
pub(crate) async fn original<T: Send + 'static>(
    worker: super::worker::Questions<'_>,
    address: &str,
    id: &str,
    deadline: Instant,
    take: impl Fn(&Original, &str) -> T + Clone + Send + 'static,
) -> Result<(Original, T), ReadError> {
    let ask = |lookup| worker.original(lookup, address.to_owned(), deadline, take.clone());
    let found = find(address, id, ask, |(original, _): &(Original, T)| {
        &original.mail
    });
    Ok(found.await?.mail)
}

async fn find<T, F>(
    address: &str,
    id: &str,
    ask: impl Fn(Lookup) -> F,
    facts: impl Fn(&T) -> &InboxMail,
) -> Result<Visible<T>, ReadError>
where
    F: Future<Output = Result<Option<T>, ReadError>>,
{
    let id = MailId::parse(id).ok_or(ReadError::NotFound)?;
    let is_named = |mail: &T| id.is(&facts(mail).key);
    let mut found = ask(id.by_number())
        .await?
        .filter(|mail| id.has_number(&facts(mail).key) && is_named(mail));
    if found.is_none() {
        if let Some(lookup) = id.by_message_id() {
            found = ask(lookup).await?.filter(is_named);
        }
    }
    let mail = found
        .filter(|mail| is_visible(facts(mail), address))
        .ok_or(ReadError::NotFound)?;
    Ok(Visible {
        id: MailId::mint(&facts(&mail).key).ok_or(ReadError::NotFound)?,
        mail,
    })
}
