//! The opaque name a Fonso gets for one mail in one account.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Lookup, MailKey};

/// The limit the ability's schema sets for `id`.
pub(super) const MAX_ID_BYTES: usize = 1024;
const VERSION: u8 = 1;

/// The id isn't signed. A made-up one can only point at a mail, and whether
/// the Fonso may see that mail is checked on the mail itself.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MailId {
    version: u8,
    account: String,
    number: u64,
    received_second: i64,
    message_id: MessageId,
}

#[derive(Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MessageId {
    Missing,
    Text(String),
    /// Stands for a Message-ID too long for the id. Mail can't be searched
    /// for it, so such a mail is only found by its number.
    Digest(String),
}

fn digest(message_id: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(message_id))
}

impl MailId {
    /// None only for an account name that doesn't fit into an id.
    pub(super) fn mint(key: &MailKey) -> Option<String> {
        let mut id = Self {
            version: VERSION,
            account: key.account.clone(),
            number: key.number,
            received_second: key.received_second,
            message_id: match &key.message_id {
                Some(text) => MessageId::Text(text.clone()),
                None => MessageId::Missing,
            },
        };
        id.encode().or_else(|| {
            id.message_id = MessageId::Digest(digest(key.message_id.as_ref()?));
            id.encode()
        })
    }

    fn encode(&self) -> Option<String> {
        let id = URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).ok()?);
        (id.len() <= MAX_ID_BYTES).then_some(id)
    }

    pub(super) fn parse(id: &str) -> Option<Self> {
        if id.len() > MAX_ID_BYTES {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(id).ok()?;
        let id: Self = serde_json::from_slice(&bytes).ok()?;
        (id.version == VERSION).then_some(id)
    }

    pub(super) fn by_number(&self) -> Lookup {
        Lookup::Number {
            account: self.account.clone(),
            number: self.number,
            received_second: self.received_second,
        }
    }

    /// How to find the mail once Mail gave it another number.
    pub(super) fn by_message_id(&self) -> Option<Lookup> {
        match &self.message_id {
            MessageId::Text(message_id) => Some(Lookup::MessageId {
                account: self.account.clone(),
                message_id: message_id.clone(),
                received_second: self.received_second,
            }),
            MessageId::Missing | MessageId::Digest(_) => None,
        }
    }

    pub(super) fn has_number(&self, key: &MailKey) -> bool {
        self.number == key.number
    }

    /// Whether `key` is this mail, whatever number Mail uses for it now.
    pub(super) fn is(&self, key: &MailKey) -> bool {
        self.account == key.account
            && self.received_second == key.received_second
            && match (&self.message_id, &key.message_id) {
                (MessageId::Missing, None) => true,
                (MessageId::Text(expected), Some(found)) => expected == found,
                (MessageId::Digest(expected), Some(found)) => *expected == digest(found),
                _ => false,
            }
    }
}
