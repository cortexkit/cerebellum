//! Evidence from one assignment's checked Inbox, without mail text.

use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use sha2::{Digest, Sha256};
use subc_protocol::MachineId;

use super::super::{assigned_rules::Rules, batches, LAST_MAIL_MS};

type Digest32 = [u8; 32];
pub(in crate::mail_address) type Key = (u64, u64);
pub(in crate::mail_address) type Known = HashMap<Key, Fact>;
pub(in crate::mail_address) const MEMORY_LIMIT: usize = 50_000;
const QUICK_RETRY_MS: u64 = 10 * 60_000;
const SLOW_RETRY_MS: u64 = 60 * 60_000;

#[derive(Clone, Copy)]
pub(crate) enum Fact {
    Match(Digest32),
    Excluded,
    Unreadable,
}

#[derive(Clone, Copy)]
pub(in crate::mail_address) struct Retry {
    first_ms: u64,
    tried_ms: u64,
}

impl Retry {
    pub(in crate::mail_address) fn attempted(old: Option<Self>, now: u64) -> Self {
        Self {
            first_ms: old.map_or(now, |old| old.first_ms),
            tried_ms: now,
        }
    }

    fn quick(self, now: u64) -> bool {
        now.saturating_sub(self.first_ms) < QUICK_RETRY_MS
    }

    pub(in crate::mail_address) fn due(self, now: u64) -> bool {
        self.quick(now) || now.saturating_sub(self.tried_ms) >= SLOW_RETRY_MS
    }

    pub(in crate::mail_address) fn holds_edge(self, second: u64, now: u64) -> bool {
        self.quick(now) || super::super::batches::within_window(second, now)
    }
}
pub(in crate::mail_address) type Gate = Arc<dyn Fn() -> bool + Send + Sync>;
pub(super) type Clock = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

pub(crate) struct Question {
    pub(in crate::mail_address) machine: Arc<MachineId>,
    pub(in crate::mail_address) address_id: String,
    pub(in crate::mail_address) address: String,
    pub(in crate::mail_address) rules: Arc<Rules>,
    pub(super) effective_ms: u64,
    pub(super) activation: u64,
    pub(super) progress: Arc<batches::Progress>,
    pub(in crate::mail_address) known: Arc<Known>,
    pub(super) previous: Arc<Known>,
    pub(super) previous_retries: Arc<HashMap<Key, Retry>>,
    pub(super) retries: Arc<HashMap<Key, Retry>>,
    pub(super) attempted: Arc<HashSet<Key>>,
    pub(super) wall: Clock,
    pub(super) not_before_ms: Option<u64>,
    pub(in crate::mail_address) open: Gate,
}

pub(crate) struct Reread {
    pub(in crate::mail_address) machine: Arc<MachineId>,
    pub(in crate::mail_address) address_id: String,
    pub(in crate::mail_address) address: String,
    pub(in crate::mail_address) rules: Rules,
    pub(in crate::mail_address) members: Vec<batches::Item>,
    pub(in crate::mail_address) open: Gate,
}

pub(crate) enum Piece {
    Learned {
        moment: u64,
        edge: u64,
        facts: Vec<(Key, Fact)>,
    },
    Complete {
        moment: u64,
        edge: u64,
        eligible: Vec<batches::Item>,
        lost_at_second: Option<u64>,
        oldest_undecided: Option<u64>,
    },
    ClockWrong,
}

pub(super) fn clock() -> Option<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
    .filter(|&time| time <= LAST_MAIL_MS)
}

pub(super) fn binding(machine: &MachineId, owner: &str, address_id: Digest32) -> Digest32 {
    // The address identifier itself commits to the local account, server and
    // address. The fresh settings check still has to resolve it before reading.
    let mut digest = fingerprint(
        b"cerebellum/assigned-mail/progress/v1\0",
        [machine.as_str(), owner],
    );
    digest.update(address_id);
    digest.finalize().into()
}

fn fingerprint<'a>(domain: &[u8], strings: impl IntoIterator<Item = &'a str>) -> Sha256 {
    let mut digest = Sha256::new();
    digest.update(domain);
    for text in strings {
        digest.update((text.len() as u64).to_le_bytes());
        digest.update(text.as_bytes());
    }
    digest
}

pub(in crate::mail_address) fn identity(account: &str, (number, second): Key) -> Digest32 {
    let mut digest = fingerprint(b"cerebellum/assigned-mail/identity/v1\0", [account]);
    digest.update(number.to_le_bytes());
    digest.update(second.to_le_bytes());
    digest.finalize().into()
}

impl Question {
    pub(in crate::mail_address) fn moment(&self) -> Option<u64> {
        (self.wall)().filter(|&ms| {
            (self.effective_ms..=LAST_MAIL_MS).contains(&ms)
                && self.not_before_ms.is_none_or(|old| ms >= old)
                && self.progress.time_current(ms)
        })
    }

    pub(in crate::mail_address) fn edge(&self) -> u64 {
        // Time spent away cannot prove that the intervening mail was checked.
        self.activation
            .max(self.progress.saved_cutoff_second().unwrap_or_default())
    }

    pub(in crate::mail_address) fn should_read(&self, key: &Key, moment: u64) -> bool {
        if self.known.contains_key(key) || self.attempted.contains(key) {
            return false;
        }
        self.retries
            .get(key)
            .is_none_or(|retry| retry.holds_edge(key.1, moment) && retry.due(moment))
    }

    pub(in crate::mail_address) fn complete(
        &self,
        account: &str,
        moment: u64,
        edge: u64,
        ordered: Vec<Key>,
        dated: bool,
    ) -> Piece {
        let mut present = HashSet::with_capacity(ordered.len());
        let mut seconds = HashSet::with_capacity(ordered.len());
        let mut eligible = Vec::new();
        let mut oldest_undecided = None;
        for key @ (_, second) in ordered {
            let identity = identity(account, key);
            present.insert(identity);
            if !self.previous.contains_key(&key) && !self.previous_retries.contains_key(&key) {
                seconds.insert(second);
            }
            if let Some(Fact::Match(evidence)) = self.known.get(&key).copied() {
                eligible.push(batches::Item {
                    identity,
                    evidence,
                    received_at_ms: second * 1_000,
                });
            }
            if self
                .retries
                .get(&key)
                .is_some_and(|retry| retry.holds_edge(second, moment))
            {
                oldest_undecided =
                    Some(oldest_undecided.map_or(second, |old: u64| old.min(second)));
            }
        }
        // An undated number may still be one of the recorded admissions.
        let lost_at_second = dated
            .then(|| proof_lost(&self.progress, edge, &present, &seconds))
            .flatten();
        Piece::Complete {
            moment,
            edge,
            eligible,
            lost_at_second,
            oldest_undecided,
        }
    }
}

fn proof_lost(
    progress: &batches::Progress,
    edge: u64,
    present: &HashSet<Digest32>,
    seconds: &HashSet<u64>,
) -> Option<u64> {
    let mut collision = None;
    for (identity, second) in progress.admissions().filter(|&(_, second)| second > edge) {
        if present.contains(&identity) {
            return None;
        }
        if seconds.contains(&second) {
            collision = Some(collision.map_or(second, |earlier: u64| earlier.max(second)));
        }
    }
    collision
}
