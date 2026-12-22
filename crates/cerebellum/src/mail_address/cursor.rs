//! The opaque cursors of `messages.list` and `mail_address_new`.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::page::Position;

/// Far above the size of any cursor made here.
const MAX_CURSOR_BYTES: usize = 1024;

/// Names one saved permission without revealing it. Saving an address again,
/// even the same one, is a new permission with another digest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct GrantDigest(String);

impl GrantDigest {
    pub(crate) fn new(agent_id: &str, address: &str, granted_at_ms: u64) -> Self {
        // JSON keeps the three apart, whatever characters they contain.
        let grant =
            serde_json::to_vec(&("mail-address-grant-v1", agent_id, address, granted_at_ms))
                .expect("text and a number serialize");
        Self(URL_SAFE_NO_PAD.encode(Sha256::digest(grant)))
    }
}

/// The position can be that of a mail the Fonso may not see. Nothing else about
/// such a mail may be added here. The cursor isn't signed: a made-up position
/// only starts the list at another place in the same visible mail.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListCursor {
    grant: GrantDigest,
    after: Position,
}

pub(super) fn encode(grant: &GrantDigest, after: Position) -> String {
    let cursor = ListCursor {
        grant: grant.clone(),
        after,
    };
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).expect("a cursor serializes"))
}

/// None for a cursor that isn't one of these or belongs to another permission.
pub(super) fn decode(grant: &GrantDigest, cursor: &str) -> Option<Position> {
    if cursor.len() > MAX_CURSOR_BYTES {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    let cursor: ListCursor = serde_json::from_slice(&bytes).ok()?;
    (cursor.grant == *grant).then_some(cursor.after)
}

const NOTICE_VERSION: u8 = 1;

/// The cursor of `mail_address_new` until new mail is counted: only the
/// permission it belongs to.
#[derive(Serialize)]
struct NoticeCursor<'a> {
    version: u8,
    grant: &'a GrantDigest,
}

pub(super) fn encode_notice(grant: &GrantDigest) -> String {
    let cursor = NoticeCursor {
        version: NOTICE_VERSION,
        grant,
    };
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).expect("a cursor serializes"))
}
