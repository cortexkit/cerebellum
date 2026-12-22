//! Which mail exists for a Fonso that may read the mail for one address.

use std::time::Instant;

use cerebellum_ability::mail_address::same_mail_address;
use serde_json::{json, Value};

use super::{id::MailId, Details, FullMail, InboxMail, MailKey, MailWorker, SourceError};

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
        }
    }
}

/// Reads the details of mails found on a page. Each slot belongs to the key at
/// the same place. It is None when that mail is gone or no longer visible, or
/// when its number now belongs to another mail.
pub(crate) async fn details(
    worker: &MailWorker,
    address: &str,
    keys: &[MailKey],
    deadline: Instant,
) -> Result<Vec<Option<Visible<Details>>>, SourceError> {
    let found = worker.details(keys.to_vec(), deadline).await?;
    Ok(keys
        .iter()
        .zip(found)
        .map(|(key, found)| {
            let details =
                found.filter(|found| found.mail.key == *key && is_visible(&found.mail, address))?;
            Some(Visible {
                id: MailId::mint(key)?,
                mail: details,
            })
        })
        .collect())
}

/// Reads one mail by an id from an earlier reply. The returned id has the
/// number Mail uses now, so it can differ from the one given.
pub(crate) async fn read(
    worker: &MailWorker,
    address: &str,
    id: &str,
    deadline: Instant,
) -> Result<Visible<FullMail>, ReadError> {
    let id = MailId::parse(id).ok_or(ReadError::NotFound)?;
    let is_named = |mail: &FullMail| id.is(&mail.details.mail.key);
    let mut found = worker
        .one(id.by_number(), deadline)
        .await?
        .filter(|mail| id.has_number(&mail.details.mail.key) && is_named(mail));
    if found.is_none() {
        if let Some(lookup) = id.by_message_id() {
            found = worker.one(lookup, deadline).await?.filter(is_named);
        }
    }
    let mail = found
        .filter(|mail| is_visible(&mail.details.mail, address))
        .ok_or(ReadError::NotFound)?;
    Ok(Visible {
        id: MailId::mint(&mail.details.mail.key).ok_or(ReadError::NotFound)?,
        mail,
    })
}
