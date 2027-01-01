use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    hash::Hash,
    sync::{Arc, Mutex},
};

use super::{
    super::{
        checks::{Retry, MEMORY_LIMIT},
        index::Route,
    },
    Proof,
};
use crate::mail_address::assigned::scan::Continuation;

const MESSAGES: usize = 1_000;
const CURSORS: usize = 50;

#[derive(Clone, Copy)]
pub(crate) enum NonMatch {
    Excluded,
    Retry,
    Junk,
}

pub(in crate::mail_address) type Learned = Vec<([u8; 32], NonMatch)>;

#[derive(Default)]
pub(in crate::mail_address) struct Memory(Mutex<BTreeMap<String, Entry>>);

struct Entry {
    owner: String,
    revision: u64,
    address: [u8; 32],
    slot: Arc<Mutex<Slot>>,
}

impl Memory {
    pub(super) fn slot(
        &self,
        owner: &str,
        assignment: &str,
        revision: u64,
        address: [u8; 32],
    ) -> Arc<Mutex<Slot>> {
        let mut entries = self.0.lock().unwrap();
        if let Some(entry) = entries.get(assignment) {
            if entry.owner == owner && entry.revision == revision && entry.address == address {
                return Arc::clone(&entry.slot);
            }
            // An older call may have been paused between its fresh read and
            // this lookup. It must not evict the new revision's references.
            if entry.revision >= revision {
                return Arc::default();
            }
        }
        let slot = Arc::default();
        entries.insert(
            assignment.to_owned(),
            Entry {
                owner: owner.to_owned(),
                revision,
                address,
                slot: Arc::clone(&slot),
            },
        );
        slot
    }

    pub(in crate::mail_address::source) fn prune(
        &self,
        routes: &BTreeMap<String, Route>,
        current: impl FnOnce() -> bool,
    ) {
        let mut entries = self.0.lock().unwrap();
        if current() {
            entries.retain(|assignment, entry| {
                routes.get(assignment).is_some_and(|route| {
                    route.owner == entry.owner
                        && route.revision == entry.revision
                        && route.address == entry.address
                })
            });
        }
    }
}

#[derive(Default)]
pub(in crate::mail_address) struct Slot {
    messages: Fifo<String, Proof>,
    cursors: Fifo<String, Cursor>,
    excluded: Fifo<[u8; 32], Option<Retry>>,
}

impl Slot {
    pub(super) fn message(&self, key: &str) -> Option<Proof> {
        self.messages.values.get(key).copied()
    }

    pub(super) fn cursor(&self, key: &str, batch: Option<&str>) -> Option<Cursor> {
        self.cursors
            .values
            .get(key)
            .filter(|c| c.batch.as_deref() == batch)
            .cloned()
    }

    pub(in crate::mail_address) fn excludes(&self, digest: &[u8; 32], now: u64) -> bool {
        self.excluded
            .values
            .get(digest)
            .is_some_and(|retry| retry.is_none_or(|retry| !retry.due(now)))
    }

    pub(super) fn learn(&mut self, excluded: Learned, now: u64) {
        for (digest, fact) in excluded {
            match fact {
                NonMatch::Excluded => {
                    if let Some(old) = self.excluded.values.get_mut(&digest) {
                        *old = None;
                    } else {
                        self.excluded.insert(digest, None, MEMORY_LIMIT);
                    }
                }
                NonMatch::Retry => match self.excluded.values.get_mut(&digest) {
                    Some(Some(retry)) => *retry = Retry::attempted(Some(*retry), now),
                    Some(None) => {}
                    None => {
                        self.excluded.insert(
                            digest,
                            Some(Retry::attempted(None, now)),
                            MEMORY_LIMIT,
                        );
                    }
                },
                NonMatch::Junk => {}
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Cursor {
    pub(super) batch: Option<String>,
    pub(super) newest: i64,
    pub(super) continuation: Arc<Continuation>,
}

#[derive(Default)]
pub(super) struct Pending {
    pub(super) slot: Option<Arc<Mutex<Slot>>>,
    pub(super) messages: Vec<(String, Proof)>,
    pub(super) cursor: Option<(String, Cursor)>,
}

impl Pending {
    pub(super) fn save(self) {
        if let Some(slot) = self.slot {
            let mut slot = slot.lock().unwrap();
            for (key, proof) in self.messages {
                slot.messages.insert(key, proof, MESSAGES);
            }
            if let Some((key, cursor)) = self.cursor {
                slot.cursors.insert(key, cursor, CURSORS);
            }
        }
    }
}

struct Fifo<K, V> {
    values: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for Fifo<K, V> {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: Eq + Hash + Clone, V> Fifo<K, V> {
    fn insert(&mut self, key: K, value: V, limit: usize) {
        if self.values.contains_key(&key) {
            return;
        }
        if self.values.len() == limit {
            if let Some(oldest) = self.order.pop_front() {
                self.values.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.values.insert(key, value);
    }
}

pub(super) fn nonce() -> Result<String, super::Refusal> {
    use std::fmt::Write;
    let mut token = String::with_capacity(48);
    let mut random = [0; 24];
    getrandom::getrandom(&mut random).map_err(|_| super::Refusal::SourceUnavailable)?;
    for byte in random {
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}
