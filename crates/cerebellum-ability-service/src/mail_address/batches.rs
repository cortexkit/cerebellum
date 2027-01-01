//! Provider-local progress for one checked Apple Mail assignment.

mod image;
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
mod step;
#[cfg(test)]
mod tests;

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
use super::source::progress::{Fault, ProgressFile};
#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub(super) use image::valid_image;
pub(super) use image::MAX_IMAGE_BYTES;

const MAX_SEEN: usize = 20_000;
const MAX_KEPT: usize = 40;
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
const WINDOW_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const BATCH_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1_000;
const MS_PER_SECOND: u64 = 1_000;
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) fn within_window(second: u64, now_ms: u64) -> bool {
    now_ms
        .checked_sub(WINDOW_MS)
        .is_none_or(|edge| second > edge / MS_PER_SECOND)
}
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) fn clock_ahead(previous_ms: u64, now_ms: u64) -> bool {
    previous_ms.saturating_sub(now_ms) > 3_600_000
}
pub(super) const VERSION: u32 = cerebellum_core::format_floor::MAIL_SOURCE_FORMAT.version as u32;

type Fingerprint = [u8; 32];
type Nonce = [u8; 16];

/// Attested by the local service, not by the notice consumer.
#[derive(Clone, Copy)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) struct Scope {
    pub(super) binding: Fingerprint,
    pub(super) revision: u64,
}

#[derive(Clone, Copy)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(crate) struct Item {
    pub(super) identity: Fingerprint,
    pub(super) evidence: Fingerprint,
    pub(super) received_at_ms: u64,
}

#[derive(Clone, Copy)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) struct Scan<'a> {
    pub(super) oldest_undecided: Option<u64>,
    pub(super) checked_at_ms: u64,
    pub(super) eligible: &'a [Item],
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) enum Observation<'a> {
    Complete(Scan<'a>),
    Unavailable,
    ProofLost,
    ClockUncertain {
        far_in_memory: bool,
    },
    /// The service has resolved the outstanding submission and checked that
    /// the new receipt cutoff excludes omitted previously seen identities from
    /// every later notice scan. A complete scan alone does not prove that.
    Reconciled(Scan<'a>),
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) enum Selection {
    None,
    Frozen(Vec<Item>),
    Fresh(Vec<Item>),
}

#[derive(Clone, Copy)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) struct Request<'a> {
    pub(super) revision: u64,
    pub(super) accepted_position: Option<&'a str>,
    pub(super) discard_batch_ref: Option<&'a str>,
    pub(super) settle_previous: Option<SettlementRequest<'a>>,
}

#[derive(Clone, Copy)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) struct SettlementRequest<'a> {
    pub(super) revision: u64,
    pub(super) position: &'a str,
    pub(super) batch_ref: &'a str,
    pub(super) disposition: Disposition,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Disposition {
    Accepted,
    Discard,
}

#[derive(PartialEq, Eq)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) enum Reply {
    Batch {
        position: String,
        batch_ref: String,
        count: usize,
        checked_at_ms: u64,
    },
    Nothing {
        position: Option<String>,
        more: bool,
    },
    NotNow(NotNow),
}

#[derive(PartialEq, Eq)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) enum NotNow {
    Unavailable,
    PositionReset,
    BatchChanged {
        revision: Option<u64>,
        position: String,
        batch_ref: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) enum Refusal {
    WrongBinding,
    StaleRevision,
    WrongRequest,
    SettlementRefused,
    InvalidScan,
    Entropy,
    Collision,
    InvalidImage,
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) struct Warning {
    pub(super) gap_id: String,
    pub(super) from_ms: Option<u64>,
    pub(super) to_ms: Option<u64>,
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) enum Handoff {
    Unchanged(Reply),
    Proposed(Box<Proposal<Reply>>),
}

/// A pending transition does not expose its reply until the file is durable.
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) struct Proposal<T> {
    next: Progress,
    reply: T,
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
impl<T> Proposal<T> {
    #[cfg(any(test, ability_fixtures))]
    pub(super) fn commit(self, file: &ProgressFile) -> Result<(Progress, T), Fault> {
        self.commit_if(file, || true).map_err(|(fault, _)| fault)
    }

    pub(super) fn commit_if(
        self,
        file: &ProgressFile,
        open: impl FnMut() -> bool,
    ) -> Result<(Progress, T), (Fault, Box<Self>)> {
        if self.next.0.binding != file.scope(self.next.0.revision).binding {
            return Err((Fault::Foreign, Box::new(self)));
        }
        if let Err(fault) = file.save_if(&self.next, open) {
            return Err((fault, Box::new(self)));
        }
        Ok((self.next, self.reply))
    }

    #[cfg(test)]
    pub(super) fn next(&self) -> &Progress {
        &self.next
    }

    #[cfg(test)]
    pub(super) fn publish(self) -> (Progress, T) {
        (self.next, self.reply)
    }
}

#[derive(Clone, PartialEq, Eq)]
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub(super) struct Progress(Image);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    version: u32,
    binding: Fingerprint,
    revision: u64,
    #[serde(deserialize_with = "present")]
    receipt_cutoff_second: Option<u64>,
    #[serde(deserialize_with = "present")]
    checked: Option<CheckTimes>,
    admissions: Vec<Admission>,
    #[serde(deserialize_with = "present")]
    accepted: Option<BatchKey>,
    kept: Vec<Kept>,
    #[serde(deserialize_with = "present")]
    pending: Option<Frozen>,
    #[serde(deserialize_with = "present")]
    discarded: Option<Discarded>,
    #[serde(deserialize_with = "present")]
    settled: Option<Settled>,
    retired: Vec<Nonce>,
    #[serde(deserialize_with = "present")]
    gap: Option<Gap>,
    needs_baseline: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckTimes {
    checked_at_ms: u64,
    now_ms: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    identity: Fingerprint,
    received_at_ms: u64,
    acknowledged: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchKey {
    revision: u64,
    position: Nonce,
    batch_ref: Nonce,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frozen {
    key: BatchKey,
    checked_at_ms: u64,
    members: Vec<Member>,
    changed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    identity: Fingerprint,
    evidence: Fingerprint,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    key: BatchKey,
    accepted_at_ms: u64,
    members: Vec<KeptMember>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptMember {
    identity: Fingerprint,
    received_at_ms: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Discarded {
    key: BatchKey,
    #[serde(deserialize_with = "present")]
    base: Option<Nonce>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settled {
    key: BatchKey,
    in_revision: u64,
    disposition: Disposition,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Gap {
    id: Nonce,
    cause: GapCause,
    #[serde(deserialize_with = "present")]
    from_ms: Option<u64>,
    #[serde(deserialize_with = "present")]
    to_ms: Option<u64>,
    seen: bool,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<T, D::Error> {
    T::deserialize(input)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum GapCause {
    Position,
    History,
    Clock,
    Capacity,
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
enum Domain {
    Position,
    Batch,
    Gap,
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
fn token(domain: Domain, nonce: Nonce) -> String {
    let prefix = match domain {
        Domain::Position => "mp-",
        Domain::Batch => "mb-",
        Domain::Gap => "mg-",
    };
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(nonce))
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
impl BatchKey {
    fn position(self) -> String {
        token(Domain::Position, self.position)
    }

    fn batch_ref(self) -> String {
        token(Domain::Batch, self.batch_ref)
    }

    fn matches(self, request: &SettlementRequest<'_>) -> bool {
        self.revision == request.revision
            && self.position() == request.position
            && self.batch_ref() == request.batch_ref
    }

    fn changed(self, current_revision: u64) -> Reply {
        Reply::NotNow(NotNow::BatchChanged {
            revision: (self.revision != current_revision).then_some(self.revision),
            position: self.position(),
            batch_ref: self.batch_ref(),
        })
    }
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
impl Gap {
    fn token(self) -> String {
        token(Domain::Gap, self.id)
    }
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
fn os_nonce() -> Result<Nonce, Refusal> {
    let mut nonce = [0; 16];
    getrandom::getrandom(&mut nonce).map_err(|_| Refusal::Entropy)?;
    Ok(nonce)
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
struct Mint<F> {
    occupied: HashSet<Nonce>,
    draw: F,
}

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
impl<F: FnMut() -> Result<Nonce, Refusal>> Mint<F> {
    fn nonce(&mut self) -> Result<Nonce, Refusal> {
        let nonce = (self.draw)()?;
        if !self.occupied.insert(nonce) {
            return Err(Refusal::Collision);
        }
        Ok(nonce)
    }
}
