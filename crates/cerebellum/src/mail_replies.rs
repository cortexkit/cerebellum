//! Remembers which emails were answered from here, so that the card for a second
//! reply can say so.
//!
//! The file names no email: each entry is a time and a keyed hash. An entry is
//! written before Mail is told to send, so a crash can't forget an answer that
//! may have left. When the file was lost or damaged, nobody can tell any more
//! what was answered before, and the store says that instead of "no".

// Every other build compiles this for its list of readable formats.
#![cfg_attr(
    not(all(mail_address_reviewed, any(test, mail_command_worker))),
    allow(dead_code, reason = "only a build with the review key can reply")
)]

use std::{
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use cerebellum_core::format_floor::{read_floors, DurableFormat, FormatFloor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(all(test, unix))]
mod tests;

pub(crate) const FORMAT: DurableFormat = DurableFormat::new("mail-replies", 1);
pub(crate) const FILE: &str = "mail-replies.json";
const MOST_REPLIES: usize = 5_000;
const KEY_BYTES: usize = 32;

/// The email that a reply answers.
#[derive(Clone, Copy)]
pub(crate) struct Answered<'a> {
    pub(crate) account: &'a str,
    pub(crate) message_id: Option<&'a str>,
    /// Mail's number. It stands in for a Message-ID that isn't there.
    pub(crate) number: u64,
    pub(crate) received_second: i64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u64,
    /// Of the hashes, in hexadecimal. It keeps a copy of the entries alone from
    /// telling whether a known email was answered.
    key: String,
    /// Replies up to this time may be missing below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unknown_before_ms: Option<u64>,
    /// The oldest first.
    replies: Vec<Entry>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    at_ms: u64,
    email: String,
}

impl Document {
    fn new(unknown_before_ms: Option<u64>) -> io::Result<Self> {
        let mut key = [0; KEY_BYTES];
        getrandom::getrandom(&mut key).map_err(|_| io::Error::other("no random key"))?;
        Ok(Self {
            version: FORMAT.version,
            key: hex(&key),
            unknown_before_ms,
            replies: Vec::new(),
        })
    }

    fn valid(&self) -> bool {
        self.version == FORMAT.version
            && is_hash(&self.key)
            && self.replies.len() <= MOST_REPLIES
            && self.replies.iter().all(|entry| is_hash(&entry.email))
    }

    fn hash(&self, email: Answered<'_>) -> String {
        let named = match email.message_id {
            Some(id) => serde_json::json!(["message-id", email.account, id]),
            None => serde_json::json!(["number", email.account, email.number]),
        };
        hex(&keyed_hash(
            self.key.as_bytes(),
            named.to_string().as_bytes(),
        ))
    }

    /// Whether the email was answered from here, or None if it may have been
    /// although no entry says so.
    fn answered(&self, email: Answered<'_>) -> Option<bool> {
        let hash = self.hash(email);
        if self.replies.iter().any(|entry| entry.email == hash) {
            return Some(true);
        }
        // Only an email that was there by then can have been answered by then.
        let received_ms = u64::try_from(email.received_second)
            .unwrap_or(0)
            .saturating_mul(1_000);
        self.unknown_before_ms
            .is_none_or(|before| received_ms >= before)
            .then_some(false)
    }

    fn push(&mut self, entry: Entry) {
        self.replies.push(entry);
        let too_many = self.replies.len().saturating_sub(MOST_REPLIES);
        for dropped in self.replies.drain(..too_many) {
            self.unknown_before_ms = self.unknown_before_ms.max(Some(dropped.at_ms));
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("writing to String cannot fail");
    }
    text
}

fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// HMAC-SHA256 (RFC 2104) for a key of at most one block.
fn keyed_hash(key: &[u8], text: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    assert!(key.len() <= BLOCK, "the key fits into one block");
    let padded = |pad: u8| {
        let mut block = [pad; BLOCK];
        for (byte, key) in block.iter_mut().zip(key) {
            *byte ^= key;
        }
        block
    };
    let inner = Sha256::new()
        .chain_update(padded(0x36))
        .chain_update(text)
        .finalize();
    Sha256::new()
        .chain_update(padded(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

enum Storage {
    /// For stores that aren't the person's.
    Memory(Option<Document>),
    File {
        path: PathBuf,
        floor: FormatFloor,
    },
    /// This process has no data home, so nothing can be remembered.
    Unavailable,
}

enum Found {
    /// Nothing was ever answered from here.
    Never,
    /// There was a file, and what it said is gone.
    Lost,
    Replies(Document),
}

impl Storage {
    /// An error is a file that must not be replaced: one that a newer version
    /// wrote, that another account could change, or that can't be opened.
    fn load(&self) -> io::Result<Found> {
        let (path, floor) = match self {
            Self::Memory(None) => return Ok(Found::Never),
            Self::Memory(Some(document)) => return Ok(Found::Replies(document.clone())),
            Self::Unavailable => return Err(io::ErrorKind::NotFound.into()),
            Self::File { path, floor } => (path, floor),
        };
        let floor = floor.path().ok_or(io::ErrorKind::NotFound)?;
        let floor = read_floors(floor).map_err(io::Error::other)?;
        let written = floor.get(FORMAT.name).copied();
        FORMAT
            .refuse_newer(written.unwrap_or(0))
            .map_err(io::Error::other)?;
        let bytes = match crate::permission_files::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(match written {
                    Some(_) => Found::Lost,
                    None => Found::Never,
                });
            }
            Err(error) => return Err(error),
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Ok(Found::Lost);
        };
        if let Some(version) = value["version"].as_u64() {
            FORMAT.refuse_newer(version).map_err(io::Error::other)?;
        }
        Ok(match serde_json::from_value::<Document>(value) {
            Ok(document) if document.valid() => Found::Replies(document),
            _ => Found::Lost,
        })
    }

    /// `first` is a store that never existed before.
    fn save(&mut self, document: &Document, first: bool) -> io::Result<()> {
        match self {
            Self::Memory(kept) => {
                *kept = Some(document.clone());
                Ok(())
            }
            Self::Unavailable => Err(io::ErrorKind::NotFound.into()),
            Self::File { path, floor } => {
                if first {
                    // Once the floor names the format, a missing file means
                    // that replies were lost. So there has to be a file first.
                    let empty = Document {
                        replies: Vec::new(),
                        ..document.clone()
                    };
                    write(path, &empty)?;
                }
                floor.raise(FORMAT).map_err(io::Error::other)?;
                write(path, document)
            }
        }
    }
}

fn write(path: &Path, document: &Document) -> io::Result<()> {
    crate::permission_files::check(path)?;
    let bytes = serde_json::to_vec(document).map_err(io::Error::other)?;
    cerebellum_core::file_replace::write_atomically(path, &bytes)
}

/// An entry that [`MailReplies::note`] made.
pub(crate) struct Noted(Entry);

pub(crate) struct MailReplies(Mutex<Storage>);

impl Default for MailReplies {
    fn default() -> Self {
        Self(Mutex::new(Storage::Memory(None)))
    }
}

impl MailReplies {
    /// The file lies in the same folder as the email rules at `rules`, which
    /// also share the format floor.
    pub(crate) fn beside(rules: &Path, floor: FormatFloor) -> Self {
        Self(Mutex::new(Storage::File {
            path: rules.with_file_name(FILE),
            floor,
        }))
    }

    pub(crate) fn unavailable() -> Self {
        Self(Mutex::new(Storage::Unavailable))
    }

    fn storage(&self) -> MutexGuard<'_, Storage> {
        // Each change is complete before the next one can panic.
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Whether the email was answered from here. None if nobody can tell.
    pub(crate) fn answered(&self, email: Answered<'_>) -> Option<bool> {
        match self.storage().load() {
            Ok(Found::Never) => Some(false),
            Ok(Found::Replies(document)) => document.answered(email),
            Ok(Found::Lost) | Err(_) => None,
        }
    }

    /// Whether the next reply can be noted, as far as that shows without
    /// writing.
    pub(crate) fn can_note(&self) -> bool {
        self.storage().load().is_ok()
    }

    /// Note the reply that is about to leave. After an error it must not leave.
    pub(crate) fn note(&self, email: Answered<'_>, now_ms: u64) -> io::Result<Noted> {
        let mut storage = self.storage();
        let (mut document, first) = match storage.load()? {
            Found::Never => (Document::new(None)?, true),
            Found::Lost => (Document::new(Some(now_ms))?, false),
            Found::Replies(document) => (document, false),
        };
        let entry = Entry {
            at_ms: now_ms,
            email: document.hash(email),
        };
        document.push(entry.clone());
        storage.save(&document, first)?;
        Ok(Noted(entry))
    }

    /// Take back the note of a reply that never left. If that fails, the card
    /// for the next reply says that the email was answered, which only makes
    /// the person look twice.
    pub(crate) fn never_left(&self, Noted(noted): Noted) {
        let mut storage = self.storage();
        let Ok(Found::Replies(mut document)) = storage.load() else {
            return;
        };
        let is_noted = |entry: &Entry| entry.at_ms == noted.at_ms && entry.email == noted.email;
        if let Some(index) = document.replies.iter().rposition(is_noted) {
            document.replies.remove(index);
            let _ = storage.save(&document, false);
        }
    }
}
