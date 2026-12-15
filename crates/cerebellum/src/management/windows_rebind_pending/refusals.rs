//! One-shot agent replies. These files never authorize a rebind.

use super::{
    is_digest, HeldRoot, OsStr, RaisedCard, Store, Value, FORMAT, MAX_RECORD_BYTES, STORE_LOCK,
};
use serde::{Deserialize, Serialize};
use std::io;

const SUFFIX: &str = ".refusal";
pub(super) const MAX_REFUSALS: usize = 32;
pub(super) const RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedRefusal {
    version: u64,
    ask_id: String,
    raised_at_ms: Option<u64>,
    recorded_at_ms: u64,
    reply: Value,
}

impl SavedRefusal {
    fn is_live(&self, now: u64) -> bool {
        now.saturating_sub(self.recorded_at_ms) < RETENTION_MS
    }
}

fn name(conversation: &str) -> String {
    format!(
        "{}{SUFFIX}",
        crate::custody::sha256_hex(conversation.as_bytes())
    )
}

fn read(held: &HeldRoot, name: &OsStr) -> io::Result<Option<SavedRefusal>> {
    let bytes = match held.read_bounded_file(name, MAX_RECORD_BYTES) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let refusal: SavedRefusal = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if refusal.version != FORMAT.version {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(refusal))
}

fn remove(held: &HeldRoot, name: &OsStr) -> io::Result<()> {
    match held.remove_file_no_follow(name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

// Reserve a slot before adding a new reply. Never evict unrelated files.
fn prune(held: &HeldRoot, now: u64, limit: usize, replacing: Option<&OsStr>) -> io::Result<()> {
    let mut live = Vec::new();
    for entry in held.entry_readings()? {
        let name = &entry.name;
        if replacing == Some(name)
            || !name
                .to_str()
                .and_then(|name| name.strip_suffix(SUFFIX))
                .is_some_and(is_digest)
        {
            continue;
        }
        match read(held, name) {
            Ok(Some(refusal)) if refusal.is_live(now) => {
                live.push((refusal.recorded_at_ms, entry.name))
            }
            Ok(None) => {}
            Ok(Some(_)) => remove(held, name)?,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => remove(held, name)?,
            Err(error) => return Err(error),
        }
    }
    live.sort_unstable();
    for (_, name) in live.iter().take(live.len().saturating_sub(limit)) {
        remove(held, name)?;
    }
    Ok(())
}

pub(super) fn sweep(held: &HeldRoot, now: u64) {
    let _ = prune(held, now, MAX_REFUSALS, None);
    if let Ok(entries) = held.entry_readings() {
        for entry in entries {
            let temporary = entry.name.to_str().is_some_and(|name| {
                name.strip_prefix('.')
                    .and_then(|name| name.split_once(".refusal.ck-"))
                    .is_some_and(|(digest, suffix)| is_digest(digest) && suffix.ends_with(".tmp"))
            });
            if temporary {
                let _ = held.remove_file_no_follow(&entry.name);
            }
        }
    }
}

impl Store {
    pub(super) fn save_refusal(
        &self,
        conversation: &str,
        card: &RaisedCard,
        reply: &Value,
        now: u64,
    ) -> io::Result<()> {
        let filename = name(conversation);
        let filename = OsStr::new(&filename);
        let _slot = STORE_LOCK.lock().unwrap();
        let held = self.open(true)?;
        let raised_at_ms = card.lifecycle.raised_at_ms;
        match read(&held, filename) {
            // A replay after the saved preview was consumed must not overwrite
            // the actual refusal with a missing-preview error.
            Ok(Some(earlier))
                if earlier.is_live(now)
                    && (earlier.ask_id == card.elicitation_id
                        || earlier.raised_at_ms > raised_at_ms) =>
            {
                return Ok(())
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
            Err(error) => return Err(error),
        }
        prune(&held, now, MAX_REFUSALS - 1, Some(filename))?;
        self.write(
            &held,
            filename,
            &SavedRefusal {
                version: FORMAT.version,
                ask_id: card.elicitation_id.clone(),
                raised_at_ms,
                recorded_at_ms: now,
                reply: reply.clone(),
            },
        )
    }

    pub(super) fn take_refusal(&self, conversation: &str, now: u64) -> io::Result<Option<Value>> {
        let filename = name(conversation);
        let filename = OsStr::new(&filename);
        let _slot = STORE_LOCK.lock().unwrap();
        let held = match self.open(false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        match read(&held, filename) {
            Ok(Some(refusal)) => {
                remove(&held, filename)?;
                Ok(refusal.is_live(now).then_some(refusal.reply))
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                remove(&held, filename)?;
                Err(error)
            }
            result => result.map(|_| None),
        }
    }
}
