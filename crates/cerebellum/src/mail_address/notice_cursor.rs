//! The cursor of `mail_address_new`: all that one check leaves for the next.

use std::collections::BTreeMap;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};

use super::{
    cursor::{GrantDigest, GRANT_DIGEST_BYTES},
    page::Position,
    InboxMail,
};

const VERSION: u8 = 2;
const LEGACY_VERSION: u8 = 1;
/// Keeps the longest cursor within the 16 KiB the tool accepts.
pub(super) const MAX_SEEN: usize = 1_000;
const HASH_BYTES: usize = 8;
const SEEN_BYTES: usize = HASH_BYTES + size_of::<u32>();

// What the byte behind the floor says about the rest of the cursor.
const UNFINISHED: u8 = 1;
const FIRST: u8 = 1 << 1;
const HAS_POSITION: u8 = 1 << 2;
const HAS_NEWEST: u8 = 1 << 3;

/// A short name for a mail. It stays the same when Mail moves the mail or gives
/// it another number.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct MailHash([u8; HASH_BYTES]);

impl MailHash {
    /// The permission is part of the hash only so that two permissions never
    /// share one. It hides nothing from someone who has the cursor.
    pub(super) fn new(grant: &GrantDigest, mail: &InboxMail) -> Self {
        let addresses = |list: &[super::Address]| -> Vec<String> {
            list.iter().map(|entry| entry.address.clone()).collect()
        };
        // JSON keeps the parts apart, whatever characters they contain.
        let named = match &mail.key.message_id {
            Some(message_id) => serde_json::to_vec(&("message-id", grant, message_id)),
            None => serde_json::to_vec(&(
                "no-message-id",
                grant,
                &mail.key.account,
                mail.key.received_second,
                addresses(&mail.to),
                addresses(&mail.cc),
            )),
        }
        .expect("text and numbers serialize");
        let hash = Sha256::digest(named);
        Self(*hash.first_chunk().expect("SHA-256 has 32 bytes"))
    }
}

/// One walk through all inboxes, oldest mail first, over one or more checks.
pub(super) struct Pass {
    /// What the first pass meets was there before anyone asked, so it is
    /// remembered but not counted.
    pub first: bool,
    pub(super) started: i64,
    /// Starts at `started` but can shrink after a clock correction. Mail at or
    /// beyond this second is left for a later pass.
    pub bound: i64,
    pub position: Option<Position>,
    /// The newest received time of any mail passed, also of mail for others.
    pub newest_second: Option<i64>,
}

impl Pass {
    pub(super) fn begin(first: bool, call_second: i64) -> Self {
        Self {
            first,
            started: call_second,
            bound: call_second,
            position: None,
            newest_second: None,
        }
    }
}

pub(super) struct Memory {
    /// The oldest received time that can still be new.
    pub floor: i64,
    /// The start of the last finished pass, if a cursor has recorded it.
    pub(super) previous_start: Option<i64>,
    /// The mail for the address met so far, with the newest received time of
    /// any copy. Mail older than the floor is no longer needed here.
    pub seen: BTreeMap<MailHash, i64>,
    /// None once a pass is finished.
    pub pass: Option<Pass>,
}

impl Memory {
    pub(super) fn advance_floor(&mut self, floor: i64) {
        if floor > self.floor {
            self.floor = floor;
            self.seen.retain(|_, second| *second >= floor);
        }
    }

    pub(super) fn encode(&self, grant: &GrantDigest) -> String {
        let mut bytes = vec![VERSION];
        bytes.extend(grant.bytes());
        bytes.extend(self.floor.to_be_bytes());
        bytes.extend(self.previous_start.unwrap_or(i64::MIN).to_be_bytes());
        match &self.pass {
            None => bytes.push(0),
            Some(pass) => {
                let flag = |set: bool, flag: u8| if set { flag } else { 0 };
                bytes.push(
                    UNFINISHED
                        | flag(pass.first, FIRST)
                        | flag(pass.position.is_some(), HAS_POSITION)
                        | flag(pass.newest_second.is_some(), HAS_NEWEST),
                );
                bytes.extend(pass.bound.to_be_bytes());
                bytes.extend(pass.started.to_be_bytes());
                if let Some(position) = pass.position {
                    bytes.extend(position.received_second.to_be_bytes());
                    bytes.extend(position.tie_breaker);
                }
                if let Some(second) = pass.newest_second {
                    bytes.extend(second.to_be_bytes());
                }
            }
        }
        for (hash, second) in &self.seen {
            bytes.extend(hash.0);
            // Four bytes behind the floor reach 136 years. A time further away
            // only keeps the entry for that long.
            let behind_floor = second.saturating_sub(self.floor).max(0);
            bytes.extend(
                u32::try_from(behind_floor)
                    .unwrap_or(u32::MAX)
                    .to_be_bytes(),
            );
        }
        URL_SAFE_NO_PAD.encode(bytes)
    }

    /// None for an invalid cursor or one that belongs to another permission.
    /// Cursors aren't signed: a made-up one only changes which mail the
    /// automation that sent it is told is new.
    pub(super) fn decode(grant: &GrantDigest, cursor: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
        let mut rest = Rest(&bytes);
        let [version] = rest.take()?;
        if !matches!(version, VERSION | LEGACY_VERSION)
            || rest.take::<GRANT_DIGEST_BYTES>()? != grant.bytes()
        {
            return None;
        }
        let floor = rest.second()?;
        let previous_start = if version == VERSION {
            let second = rest.second()?;
            (second != i64::MIN).then_some(second)
        } else {
            None
        };
        let [flags] = rest.take()?;
        let pass = match flags {
            0 => None,
            _ if flags & UNFINISHED == 0 || flags >= HAS_NEWEST << 1 => return None,
            _ => {
                let bound = rest.second()?;
                let started = if version == VERSION {
                    rest.second()?
                } else {
                    bound
                };
                Some(Pass {
                    first: flags & FIRST != 0,
                    bound,
                    started,
                    position: match flags & HAS_POSITION {
                        0 => None,
                        _ => Some(Position {
                            received_second: rest.second()?,
                            tie_breaker: rest.take()?,
                        }),
                    },
                    newest_second: match flags & HAS_NEWEST {
                        0 => None,
                        _ => Some(rest.second()?),
                    },
                })
            }
        };
        if rest.0.len() > MAX_SEEN * SEEN_BYTES {
            return None;
        }
        let mut seen = BTreeMap::new();
        while !rest.0.is_empty() {
            let hash = MailHash(rest.take()?);
            let behind_floor = u32::from_be_bytes(rest.take()?);
            seen.insert(hash, floor.checked_add(behind_floor.into())?);
        }
        Some(Self {
            floor,
            previous_start,
            seen,
            pass,
        })
    }
}

/// The part of a cursor that isn't read yet.
struct Rest<'a>(&'a [u8]);

impl Rest<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (taken, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*taken)
    }

    fn second(&mut self) -> Option<i64> {
        self.take().map(i64::from_be_bytes)
    }
}
