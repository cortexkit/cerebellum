use std::collections::HashMap;

use super::super::LAST_MAIL_MS;
use super::*;

pub(in super::super) const MAX_IMAGE_BYTES: usize = 6 * 1024 * 1024;
const MAX_RETIRED: usize = 2 * MAX_KEPT + 10;

#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
impl Progress {
    pub(in super::super) fn encode(&self) -> Result<Vec<u8>, Refusal> {
        serde_json::to_vec(&self.0).map_err(|_| Refusal::InvalidImage)
    }

    pub(in super::super) fn decode(bytes: &[u8], binding: Fingerprint) -> Result<Self, Refusal> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(Refusal::InvalidImage);
        }
        let image: Image = serde_json::from_slice(bytes).map_err(|_| Refusal::InvalidImage)?;
        if image.binding != binding {
            return Err(Refusal::WrongBinding);
        }
        if !image.valid() {
            return Err(Refusal::InvalidImage);
        }
        Ok(Self(image))
    }
}

#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub(in super::super) fn valid_image(bytes: &[u8]) -> bool {
    bytes.len() <= MAX_IMAGE_BYTES
        && serde_json::from_slice::<Image>(bytes).is_ok_and(|image| image.valid())
}

impl Image {
    pub(super) fn live_nonces(&self) -> impl Iterator<Item = Nonce> + '_ {
        // The current accepted position can outlive the members, and a reset
        // can keep members without keeping the current position.
        let accepted = self
            .accepted
            .filter(|key| self.kept.last().is_none_or(|last| last.key != *key));
        let positions_and_refs = [
            accepted,
            self.pending.as_ref().map(|batch| batch.key),
            self.discarded.map(|batch| batch.key),
            self.settled.map(|batch| batch.key),
        ]
        .into_iter()
        .flatten()
        .chain(self.kept.iter().map(|batch| batch.key))
        .flat_map(|key| [key.position, key.batch_ref]);
        let discard_base = self
            .discarded
            .and_then(|discarded| discarded.base)
            .filter(|base| {
                self.accepted.is_none_or(|key| key.position != *base)
                    && !self.kept.iter().any(|batch| batch.key.position == *base)
            });
        positions_and_refs
            .chain(discard_base)
            .chain(self.gap.map(|gap| gap.id))
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub(super) fn mint<F>(&self, draw: F) -> Mint<F> {
        Mint {
            occupied: self
                .live_nonces()
                .chain(self.retired.iter().copied())
                .collect(),
            draw,
        }
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub(super) fn remember_retired(&mut self, before: &Self) {
        let live: HashSet<_> = self.live_nonces().collect();
        let retired: Vec<_> = before
            .live_nonces()
            .filter(|nonce| !live.contains(nonce))
            .collect();
        if !retired.is_empty() {
            self.retired = retired;
        }
    }

    fn valid(&self) -> bool {
        if self.version != VERSION
            || self.admissions.len() > MAX_SEEN
            || self.kept.len() > MAX_KEPT
            || self.retired.len() > MAX_RETIRED
            || self.checked.is_some_and(|times| {
                times.now_ms > LAST_MAIL_MS || times.checked_at_ms > times.now_ms
            })
            || self.receipt_cutoff_second.is_some_and(|second| {
                self.checked
                    .is_none_or(|times| second > times.now_ms / MS_PER_SECOND)
            })
            || (self.needs_baseline && self.gap.is_none_or(|gap| gap.cause == GapCause::Position))
            || self.gap.is_some_and(|gap| {
                gap.from_ms.is_some_and(|from| from > LAST_MAIL_MS)
                    || gap.to_ms.is_some_and(|to| to > LAST_MAIL_MS)
                    || gap
                        .from_ms
                        .zip(gap.to_ms)
                        .is_some_and(|(from, to)| from > to)
            })
            || self.gap.is_some_and(|gap| {
                gap.cause != GapCause::Position
                    && !self.needs_baseline
                    && self.receipt_cutoff_second.is_none_or(|cutoff| {
                        gap.to_ms.is_some_and(|to| to / MS_PER_SECOND > cutoff)
                    })
            })
        {
            return false;
        }
        let mut nonces = HashSet::new();
        if !self
            .live_nonces()
            .chain(self.retired.iter().copied())
            .all(|id| nonces.insert(id))
        {
            return false;
        }
        if self
            .accepted
            .is_some_and(|key| key.revision != self.revision)
            || self
                .discarded
                .is_some_and(|batch| batch.key.revision != self.revision)
            || self.settled.is_some_and(|batch| {
                batch.key.revision >= batch.in_revision || batch.in_revision > self.revision
            })
        {
            return false;
        }
        let mut admissions = HashMap::with_capacity(self.admissions.len());
        for (index, item) in self.admissions.iter().enumerate() {
            if self
                .checked
                .is_none_or(|times| item.received_at_ms > times.checked_at_ms)
                || self
                    .receipt_cutoff_second
                    .is_some_and(|cutoff| item.received_at_ms / MS_PER_SECOND <= cutoff)
                || admissions.insert(item.identity, index).is_some()
            {
                return false;
            }
        }
        if self.receipt_cutoff_second.is_none()
            && ((self.admissions.is_empty()
                && (self.discarded.is_some() || self.settled.is_some()))
                || ((self.accepted.is_some()
                    || self
                        .settled
                        .is_some_and(|batch| batch.disposition == Disposition::Accepted))
                    && !self.admissions.iter().any(|item| item.acknowledged)))
        {
            return false;
        }
        if !self.valid_kept(&admissions) {
            return false;
        }
        if let Some(batch) = &self.pending {
            return self.valid_pending(batch, &admissions);
        }
        true
    }

    fn valid_kept(&self, admissions: &HashMap<Fingerprint, usize>) -> bool {
        if let Some(key) = self.accepted {
            if self.kept.last().is_some_and(|last| last.key != key) {
                return false;
            }
        }
        let mut last_acceptance = 0;
        let mut seen = HashSet::new();
        for batch in &self.kept {
            if batch.key.revision != self.revision
                || batch.accepted_at_ms < last_acceptance
                || self.checked.is_none_or(|times| {
                    batch.accepted_at_ms > times.now_ms
                        || times.now_ms - batch.accepted_at_ms >= BATCH_AGE_MS
                })
                || !(1..=super::super::PAGE_SIZE).contains(&batch.members.len())
            {
                return false;
            }
            last_acceptance = batch.accepted_at_ms;
            let mut last_index = None;
            for member in &batch.members {
                if member.received_at_ms > batch.accepted_at_ms || !seen.insert(member.identity) {
                    return false;
                }
                if let Some(&index) = admissions.get(&member.identity) {
                    let item = &self.admissions[index];
                    if !item.acknowledged
                        || item.received_at_ms != member.received_at_ms
                        || last_index.is_some_and(|last| index <= last)
                    {
                        return false;
                    }
                    last_index = Some(index);
                } else if self
                    .receipt_cutoff_second
                    .is_none_or(|edge| member.received_at_ms / MS_PER_SECOND > edge)
                {
                    return false;
                }
            }
        }
        true
    }

    fn valid_pending(&self, batch: &Frozen, admissions: &HashMap<Fingerprint, usize>) -> bool {
        if batch.key.revision > self.revision
            || (batch.key.revision < self.revision
                && (self.accepted.is_some() || self.discarded.is_some()))
            || self
                .settled
                .is_some_and(|settled| settled.in_revision > batch.key.revision)
            || batch.members.is_empty()
            || batch.members.len() > super::super::PAGE_SIZE
            || self
                .checked
                .is_none_or(|times| batch.checked_at_ms > times.checked_at_ms)
        {
            return false;
        }
        let mut previous = None;
        for member in &batch.members {
            let Some(&index) = admissions.get(&member.identity) else {
                return false;
            };
            let item = &self.admissions[index];
            if previous.is_some_and(|earlier| earlier >= index)
                || item.acknowledged
                || item.received_at_ms > batch.checked_at_ms
            {
                return false;
            }
            previous = Some(index);
        }
        true
    }
}
