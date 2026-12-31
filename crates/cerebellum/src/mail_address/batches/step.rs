use std::collections::HashMap;

use super::super::{LAST_MAIL_MS, PAGE_SIZE};
use super::*;

impl Progress {
    /// Only for a newly confirmed assignment that has never used notice progress.
    pub(in super::super) fn new(scope: Scope) -> Self {
        Self(Image {
            version: VERSION,
            binding: scope.binding,
            revision: scope.revision,
            receipt_cutoff_second: None,
            checked: None,
            admissions: Vec::new(),
            accepted: None,
            kept: Vec::new(),
            pending: None,
            discarded: None,
            settled: None,
            retired: Vec::new(),
            gap: None,
            needs_baseline: false,
        })
    }

    /// If this assignment used progress before, a missing image is not new progress.
    pub(in super::super) fn missing(scope: Scope, now_ms: u64) -> Result<Proposal<()>, Refusal> {
        if now_ms > LAST_MAIL_MS {
            return Err(Refusal::InvalidScan);
        }
        let Self(mut image) = Self::new(scope);
        let mut mint = image.mint(os_nonce);
        image.record_gap(GapCause::History, now_ms, &mut mint)?;
        Ok(Proposal {
            next: Self(image),
            reply: (),
        })
    }

    /// The assignment owner, not a notice request, establishes the new revision.
    pub(in super::super) fn revise(&self, scope: Scope) -> Result<Proposal<()>, Refusal> {
        self.check_binding(scope.binding)?;
        if scope.revision <= self.0.revision {
            return Err(Refusal::StaleRevision);
        }
        let mut next = self.0.clone();
        next.revision = scope.revision;
        next.accepted = None;
        next.kept.clear();
        next.discarded = None;
        next.remember_retired(&self.0);
        Ok(Proposal {
            next: Self(next),
            reply: (),
        })
    }

    pub(in super::super) fn warning(&self, scope: Scope) -> Result<Option<Warning>, Refusal> {
        self.check_scope(scope)?;
        Ok(self.0.gap.filter(|gap| !gap.seen).map(|gap| Warning {
            gap_id: gap.token(),
            from_ms: gap.from_ms,
            to_ms: gap.to_ms,
        }))
    }

    pub(in super::super) fn revision(&self) -> u64 {
        self.0.revision
    }

    pub(in super::super) fn needs_baseline(&self) -> bool {
        self.0.needs_baseline
    }

    /// The receipt cutoff a completed check could save, not the cutoff it scans from.
    #[cfg(test)]
    pub(in super::super) fn window_cutoff_second(&self, checked_at_ms: u64) -> Option<u64> {
        self.0.window_cutoff_second(checked_at_ms)
    }

    pub(in super::super) fn admissions(&self) -> impl Iterator<Item = (Fingerprint, u64)> + '_ {
        self.0
            .admissions
            .iter()
            .map(|mail| (mail.identity, mail.received_at_ms / MS_PER_SECOND))
    }

    pub(in super::super) fn time_current(&self, now_ms: u64) -> bool {
        self.0.checked.is_none_or(|times| times.now_ms <= now_ms)
    }

    pub(in super::super) fn clock_reset_due(&self, now_ms: u64) -> bool {
        self.0
            .checked
            .map(|times| times.now_ms)
            .into_iter()
            .chain(self.0.gap.and_then(|gap| gap.to_ms))
            .any(|previous| clock_ahead(previous, now_ms))
    }

    pub(in super::super) fn expired_pending(&self, now_ms: u64) -> bool {
        self.0
            .pending
            .as_ref()
            .is_some_and(|batch| proof_expired(batch.checked_at_ms, now_ms))
    }

    pub(in super::super) fn saved_cutoff_second(&self) -> Option<u64> {
        self.0.receipt_cutoff_second
    }

    /// These identities only narrow a fresh checked listing; they do not authorize reading items.
    pub(in super::super) fn members(
        &self,
        batch_ref: &str,
        now_ms: u64,
    ) -> Option<Vec<Fingerprint>> {
        let image = &self.0;
        if now_ms > LAST_MAIL_MS || image.checked.is_none_or(|times| times.now_ms > now_ms) {
            return None;
        }
        if let Some(batch) = image.pending.as_ref().filter(|batch| {
            batch.key.revision == image.revision
                && !image.needs_baseline
                && !batch.changed
                && !proof_expired(batch.checked_at_ms, now_ms)
                && batch.key.batch_ref() == batch_ref
        }) {
            return Some(batch.members.iter().map(|member| member.identity).collect());
        }
        image
            .kept
            .iter()
            .find(|batch| {
                !proof_expired(batch.accepted_at_ms, now_ms) && batch.key.batch_ref() == batch_ref
            })
            .map(|batch| batch.members.iter().map(|member| member.identity).collect())
    }

    pub(in super::super) fn acknowledge_gap(
        &self,
        scope: Scope,
        gap_id: &str,
    ) -> Result<Option<Proposal<()>>, Refusal> {
        self.check_scope(scope)?;
        let Some(mut gap) = self.0.gap.filter(|gap| gap.token() == gap_id) else {
            return Err(Refusal::WrongRequest);
        };
        if gap.seen {
            return Ok(None);
        }
        gap.seen = true;
        let mut next = self.0.clone();
        next.gap = Some(gap);
        Ok(Some(Proposal {
            next: Self(next),
            reply: (),
        }))
    }

    pub(in super::super) fn next_batch(
        &self,
        scope: Scope,
        request: Request<'_>,
        observation: Observation<'_>,
        now_ms: u64,
    ) -> Result<Handoff, Refusal> {
        self.with_entropy(scope, request, observation, now_ms, os_nonce)
    }

    /// Project the same selection as `next_batch` without minting a reference
    /// or advancing progress. Only these members can contribute to the reply.
    pub(in super::super) fn selection(
        &self,
        request: Request<'_>,
        scan: &Scan<'_>,
        now_ms: u64,
    ) -> Result<Selection, Refusal> {
        let image = &self.0;
        if image.needs_baseline
            || image
                .lost_proof(&Observation::Complete(*scan), now_ms)
                .is_some()
        {
            return Ok(Selection::None);
        }
        let intent = image.intent(request)?;
        if matches!(
            intent,
            Intent::ReportOld(_) | Intent::UnknownSettlement | Intent::UnknownPosition
        ) {
            return Ok(Selection::None);
        }
        image.check_times(scan, now_ms)?;
        let Some(items) = scanned_items(scan)? else {
            return Ok(Selection::None);
        };
        if proof_expired(scan.checked_at_ms, now_ms) {
            return Ok(Selection::None);
        }
        image.check_receipts(&items)?;
        let mut next = image.clone();
        if !next.advance(intent, scan, now_ms) {
            return Ok(Selection::None);
        }
        if let Some(batch) = &next.pending {
            if batch.changed {
                return Ok(Selection::None);
            }
            let members = batch
                .members
                .iter()
                .map(|member| {
                    let admission = next
                        .admissions
                        .iter()
                        .find(|item| item.identity == member.identity)?;
                    Some(Item {
                        identity: member.identity,
                        evidence: member.evidence,
                        received_at_ms: admission.received_at_ms,
                    })
                })
                .collect::<Option<_>>()
                .ok_or(Refusal::InvalidImage)?;
            return Ok(Selection::Frozen(members));
        }
        Ok(Selection::Fresh(
            next.select_members(&items).copied().collect(),
        ))
    }

    fn check_binding(&self, binding: Fingerprint) -> Result<(), Refusal> {
        if self.0.binding != binding {
            return Err(Refusal::WrongBinding);
        }
        Ok(())
    }

    fn check_scope(&self, scope: Scope) -> Result<(), Refusal> {
        self.check_binding(scope.binding)?;
        if self.0.revision != scope.revision {
            return Err(Refusal::StaleRevision);
        }
        Ok(())
    }

    pub(super) fn with_entropy(
        &self,
        scope: Scope,
        request: Request<'_>,
        observation: Observation<'_>,
        now_ms: u64,
        entropy: impl FnMut() -> Result<Nonce, Refusal>,
    ) -> Result<Handoff, Refusal> {
        self.check_scope(scope)?;
        if request.revision != scope.revision {
            return Err(Refusal::StaleRevision);
        }
        request.validate()?;
        // After a failed scan, record_gap can save now_ms as the end of the
        // interval when notices may have been missed. Check it before that write.
        if now_ms > LAST_MAIL_MS {
            return Err(Refusal::InvalidScan);
        }
        let image = &self.0;
        let mut mint = image.mint(entropy);

        if let Observation::ClockUncertain { far_in_memory } = observation {
            if far_in_memory || self.clock_reset_due(now_ms) {
                let mut next = image.clone();
                // Timestamps far ahead of the corrected clock cannot anchor a baseline.
                next.checked = None;
                next.receipt_cutoff_second = None;
                next.admissions.clear();
                next.accepted = None;
                next.pending = None;
                next.kept.clear();
                next.discarded = None;
                next.settled = None;
                next.record_gap(GapCause::Clock, now_ms, &mut mint)?;
                return Ok(self.propose(next, Reply::NotNow(NotNow::PositionReset)));
            }
        }

        if let Observation::Reconciled(scan) = observation {
            if !image.needs_baseline || !request.is_null() {
                return Err(Refusal::WrongRequest);
            }
            return self.reconcile(scan, now_ms, &mut mint);
        }
        if image.needs_baseline {
            return Ok(Handoff::Unchanged(Reply::NotNow(NotNow::PositionReset)));
        }
        let intent = image.intent(request)?;
        if let Some(cause) = image.lost_proof(&observation, now_ms) {
            return self.reset(cause, now_ms, &mut mint);
        }
        match intent {
            Intent::ReportOld(key) => return Ok(Handoff::Unchanged(key.changed(scope.revision))),
            // Only intact history can tell Automations to retry from its current
            // position. Lost history requires a new baseline instead.
            Intent::UnknownSettlement => return Err(Refusal::SettlementRefused),
            Intent::UnknownPosition => return self.reset(GapCause::Position, now_ms, &mut mint),
            _ => {}
        }
        let Observation::Complete(scan) = observation else {
            let reply = if intent == Intent::Keep {
                image
                    .pending
                    .as_ref()
                    .filter(|batch| batch.changed)
                    .map(|batch| batch.key.changed(scope.revision))
            } else {
                None
            };
            return Ok(Handoff::Unchanged(
                reply.unwrap_or(Reply::NotNow(NotNow::Unavailable)),
            ));
        };
        image.check_times(&scan, now_ms)?;
        let Some(items) = scanned_items(&scan)? else {
            return self.reset(GapCause::Capacity, now_ms, &mut mint);
        };
        // Check the age after validating the scan, before acknowledging a
        // position or freezing a batch from the scan results.
        if proof_expired(scan.checked_at_ms, now_ms) {
            return self.reset(GapCause::History, now_ms, &mut mint);
        }
        image.check_receipts(&items)?;
        let mut next = image.clone();
        if !next.advance(intent, &scan, now_ms) {
            return self.reset(GapCause::Capacity, now_ms, &mut mint);
        }
        let reply = next.reply(&scan, &items, &mut mint)?;
        Ok(self.propose(next, reply))
    }

    fn propose(&self, mut next: Image, reply: Reply) -> Handoff {
        next.remember_retired(&self.0);
        if self.0 == next {
            Handoff::Unchanged(reply)
        } else {
            Handoff::Proposed(Box::new(Proposal {
                next: Self(next),
                reply,
            }))
        }
    }

    fn reset(
        &self,
        cause: GapCause,
        now_ms: u64,
        mint: &mut Mint<impl FnMut() -> Result<Nonce, Refusal>>,
    ) -> Result<Handoff, Refusal> {
        let mut next = self.0.clone();
        next.record_gap(cause, now_ms, mint)?;
        Ok(self.propose(next, Reply::NotNow(NotNow::PositionReset)))
    }

    fn reconcile(
        &self,
        scan: Scan<'_>,
        now_ms: u64,
        mint: &mut Mint<impl FnMut() -> Result<Nonce, Refusal>>,
    ) -> Result<Handoff, Refusal> {
        if self.0.check_times(&scan, now_ms).is_err()
            || proof_expired(scan.checked_at_ms, now_ms)
            || self.0.checked.is_some_and(|times| times.now_ms > now_ms)
            || self
                .0
                .gap
                .and_then(|gap| gap.to_ms)
                .is_some_and(|to| to > now_ms)
        {
            return Ok(Handoff::Unchanged(Reply::NotNow(NotNow::PositionReset)));
        }
        if scanned_items(&scan)?.is_none() {
            return Ok(Handoff::Unchanged(Reply::NotNow(NotNow::PositionReset)));
        }
        // Exclude the whole reset second (Apple Mail only proves receipt order
        // between seconds), and never move the previously established floor back.
        let cutoff = self
            .0
            .admissions
            .iter()
            .map(|item| item.received_at_ms / MS_PER_SECOND)
            .chain(self.0.receipt_cutoff_second)
            .fold(now_ms / MS_PER_SECOND, u64::max);
        let mut next = self.0.clone();
        // The baseline also retires mail received while a restart was pending.
        // An acknowledgement of the old interval does not cover that extension.
        if let Some(gap) = next.gap.as_mut().filter(|gap| gap.to_ms != Some(now_ms)) {
            gap.to_ms = Some(now_ms);
            if gap.seen {
                gap.id = mint.nonce()?;
                gap.seen = false;
            }
        }
        next.receipt_cutoff_second = Some(cutoff);
        next.checked = Some(CheckTimes {
            checked_at_ms: scan.checked_at_ms,
            now_ms,
        });
        // The cutoff covers every member of this baseline and the retired
        // admissions. A subsequent scan may only admit strictly later receipts.
        next.admissions.clear();
        next.accepted = None;
        next.pending = None;
        next.discarded = None;
        next.settled = None;
        next.expire_kept(now_ms);
        next.needs_baseline = false;
        let reply = next.nothing();
        Ok(self.propose(next, reply))
    }
}

impl Request<'_> {
    pub(in super::super) fn validate(&self) -> Result<(), Refusal> {
        let mut tokens = self
            .accepted_position
            .into_iter()
            .chain(self.discard_batch_ref)
            .chain(
                self.settle_previous
                    .as_ref()
                    .into_iter()
                    .flat_map(|settle| [settle.position, settle.batch_ref]),
            );
        if tokens.any(|token| token.is_empty() || token.len() > 256 || !token.is_ascii())
            || self.settle_previous.as_ref().is_some_and(|earlier| {
                earlier.revision >= self.revision
                    || self.accepted_position.is_some()
                    || self.discard_batch_ref.is_some()
            })
        {
            Err(Refusal::WrongRequest)
        } else {
            Ok(())
        }
    }

    pub(in super::super) fn is_null(&self) -> bool {
        self.accepted_position.is_none()
            && self.discard_batch_ref.is_none()
            && self.settle_previous.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent {
    Keep,
    Accept,
    Discard,
    Settle(Disposition),
    ReportOld(BatchKey),
    UnknownSettlement,
    UnknownPosition,
}

impl Image {
    fn advance(&mut self, intent: Intent, scan: &Scan<'_>, now_ms: u64) -> bool {
        self.checked = Some(CheckTimes {
            checked_at_ms: scan.checked_at_ms,
            now_ms,
        });
        self.apply(intent, now_ms);
        self.expire_kept(now_ms);
        // Admit against the previous receipt cutoff. Newly found mail prevents
        // that cutoff from passing it until Automations confirms its position.
        self.admit(scan);
        self.advance_window(scan);
        self.admissions.len() <= MAX_SEEN
    }

    fn intent(&self, request: Request<'_>) -> Result<Intent, Refusal> {
        let pending = self.pending.as_ref();
        if let Some(old) = pending.filter(|batch| batch.key.revision < self.revision) {
            return Ok(match request.settle_previous {
                Some(settle) if old.key.matches(&settle) => Intent::Settle(settle.disposition),
                _ => Intent::ReportOld(old.key),
            });
        }
        if let Some(settle) = request.settle_previous {
            return match self.settled {
                Some(prior)
                    if prior.key.matches(&settle) && prior.disposition == settle.disposition =>
                {
                    Ok(Intent::Keep)
                }
                _ => Ok(Intent::UnknownSettlement),
            };
        }

        let accepted = self.accepted.map(BatchKey::position);
        if let Some(discard) = request.discard_batch_ref {
            if self.discarded.is_some_and(|prior| {
                prior.key.batch_ref() == discard
                    && prior.base.map(|id| token(Domain::Position, id)).as_deref()
                        == request.accepted_position
            }) {
                return Ok(Intent::Keep);
            }
            return if request.accepted_position == accepted.as_deref()
                && pending.is_some_and(|batch| batch.changed && batch.key.batch_ref() == discard)
            {
                Ok(Intent::Discard)
            } else {
                Err(Refusal::WrongRequest)
            };
        }
        match request.accepted_position {
            None => Ok(Intent::Keep),
            Some(position) if accepted.as_deref() == Some(position) => Ok(Intent::Keep),
            Some(position) if pending.is_some_and(|batch| batch.key.position() == position) => {
                Ok(Intent::Accept)
            }
            Some(_) => Ok(Intent::UnknownPosition),
        }
    }

    fn check_times(&self, scan: &Scan<'_>, now_ms: u64) -> Result<(), Refusal> {
        if scan.checked_at_ms > now_ms
            || self
                .checked
                .is_some_and(|times| scan.checked_at_ms < times.checked_at_ms)
        {
            return Err(Refusal::InvalidScan);
        }
        Ok(())
    }

    fn lost_proof(&self, observation: &Observation<'_>, now_ms: u64) -> Option<GapCause> {
        if matches!(observation, Observation::ClockUncertain { .. })
            || self.checked.is_some_and(|times| times.now_ms > now_ms)
            || matches!(observation, Observation::Complete(scan) if scan.checked_at_ms > now_ms)
        {
            return Some(GapCause::Clock);
        }
        if matches!(observation, Observation::ProofLost)
            || self
                .pending
                .as_ref()
                .is_some_and(|batch| proof_expired(batch.checked_at_ms, now_ms))
        {
            return Some(GapCause::History);
        }
        None
    }

    fn record_gap(
        &mut self,
        cause: GapCause,
        now_ms: u64,
        mint: &mut Mint<impl FnMut() -> Result<Nonce, Refusal>>,
    ) -> Result<(), Refusal> {
        if cause == GapCause::Position && self.gap.is_some_and(|gap| !gap.seen) {
            return Ok(());
        }
        self.needs_baseline |= cause != GapCause::Position;
        let (from_ms, to_ms) = if cause == GapCause::Clock {
            (None, None)
        } else {
            (self.checked.map(|times| times.checked_at_ms), Some(now_ms))
        };
        self.gap = Some(Gap {
            id: mint.nonce()?,
            cause,
            from_ms,
            to_ms,
            seen: false,
        });
        Ok(())
    }

    fn check_receipts(&self, items: &HashMap<Fingerprint, &Item>) -> Result<(), Refusal> {
        let receipts = self
            .admissions
            .iter()
            .map(|item| (item.identity, item.received_at_ms))
            .chain(self.kept.iter().flat_map(|batch| {
                batch
                    .members
                    .iter()
                    .map(|item| (item.identity, item.received_at_ms))
            }));
        for (identity, received_at_ms) in receipts {
            if items
                .get(&identity)
                .is_some_and(|current| current.received_at_ms != received_at_ms)
            {
                return Err(Refusal::InvalidScan);
            }
        }
        Ok(())
    }

    fn window_cutoff_second(&self, checked_at_ms: u64) -> Option<u64> {
        if self.pending.is_some() {
            return self.receipt_cutoff_second;
        }
        let edge = checked_at_ms
            .checked_sub(WINDOW_MS)
            .map(|ms| ms / MS_PER_SECOND);
        let oldest_unconfirmed = self
            .admissions
            .iter()
            .filter(|item| !item.acknowledged)
            .map(|item| item.received_at_ms / MS_PER_SECOND)
            .min();
        // The edge is exclusive and receipts have second precision. Keep
        // the entire second containing the earliest unconfirmed admission.
        let edge = match oldest_unconfirmed {
            Some(second) => edge
                .zip(second.checked_sub(1))
                .map(|(edge, limit)| edge.min(limit)),
            None => edge,
        };
        self.receipt_cutoff_second.max(edge)
    }

    fn advance_window(&mut self, scan: &Scan<'_>) {
        let edge = self.window_cutoff_second(scan.checked_at_ms);
        // Keep receipts in range while missing headers or unreadable messages are being retried.
        let edge = match scan.oldest_undecided {
            Some(second) => edge
                .zip(second.checked_sub(1))
                .map(|(edge, limit)| edge.min(limit)),
            None => edge,
        };
        self.receipt_cutoff_second = self.receipt_cutoff_second.max(edge);
        if let Some(cutoff) = self.receipt_cutoff_second {
            self.admissions
                .retain(|item| item.received_at_ms / MS_PER_SECOND > cutoff);
        }
    }

    fn admit(&mut self, scan: &Scan<'_>) {
        let mut known: HashSet<_> = self.admissions.iter().map(|item| item.identity).collect();
        // Walk the supplied order, not the lookup index. Previously admitted
        // items keep their original slots even if temporarily ineligible.
        for item in scan.eligible {
            if self
                .receipt_cutoff_second
                .is_some_and(|cutoff| item.received_at_ms / MS_PER_SECOND <= cutoff)
                || !known.insert(item.identity)
            {
                continue;
            }
            self.admissions.push(Admission {
                identity: item.identity,
                received_at_ms: item.received_at_ms,
                acknowledged: false,
            });
        }
    }

    fn expire_kept(&mut self, now_ms: u64) {
        let excess = self.kept.len().saturating_sub(MAX_KEPT);
        self.kept.drain(..excess);
        self.kept
            .retain(|batch| !proof_expired(batch.accepted_at_ms, now_ms));
    }

    fn apply(&mut self, intent: Intent, now_ms: u64) {
        if !matches!(intent, Intent::Accept | Intent::Discard | Intent::Settle(_)) {
            return;
        }
        let batch = self
            .pending
            .take()
            .expect("only a matched pending batch can be settled");
        let mut kept = Vec::new();
        if matches!(
            intent,
            Intent::Accept | Intent::Settle(Disposition::Accepted)
        ) {
            let members: HashSet<_> = batch.members.iter().map(|member| member.identity).collect();
            for entry in &mut self.admissions {
                if members.contains(&entry.identity) {
                    entry.acknowledged = true;
                    if intent == Intent::Accept {
                        kept.push(KeptMember {
                            identity: entry.identity,
                            received_at_ms: entry.received_at_ms,
                        });
                    }
                }
            }
        }
        match intent {
            Intent::Accept => {
                self.accepted = Some(batch.key);
                self.kept.push(Kept {
                    key: batch.key,
                    accepted_at_ms: now_ms,
                    members: kept,
                });
            }
            Intent::Discard => {
                self.discarded = Some(Discarded {
                    key: batch.key,
                    base: self.accepted.map(|key| key.position),
                })
            }
            Intent::Settle(disposition) => {
                self.settled = Some(Settled {
                    key: batch.key,
                    in_revision: self.revision,
                    disposition,
                })
            }
            _ => unreachable!("intent does not settle a batch"),
        }
    }

    fn reply(
        &mut self,
        scan: &Scan<'_>,
        items: &HashMap<Fingerprint, &Item>,
        mint: &mut Mint<impl FnMut() -> Result<Nonce, Refusal>>,
    ) -> Result<Reply, Refusal> {
        if let Some(batch) = &mut self.pending {
            batch.changed |= batch.members.iter().any(|member| {
                items
                    .get(&member.identity)
                    .is_none_or(|item| item.evidence != member.evidence)
            });
            return Ok(if batch.changed {
                batch.key.changed(self.revision)
            } else {
                batch.reply()
            });
        }

        let members: Vec<_> = self
            .select_members(items)
            .map(|item| Member {
                identity: item.identity,
                evidence: item.evidence,
            })
            .collect();
        if members.is_empty() {
            return Ok(self.nothing());
        }
        let batch = Frozen {
            key: BatchKey {
                revision: self.revision,
                position: mint.nonce()?,
                batch_ref: mint.nonce()?,
            },
            checked_at_ms: scan.checked_at_ms,
            members,
            changed: false,
        };
        let reply = batch.reply();
        self.pending = Some(batch);
        Ok(reply)
    }

    fn select_members<'a, 'b>(
        &'b self,
        items: &'b HashMap<Fingerprint, &'a Item>,
    ) -> impl Iterator<Item = &'a Item> + 'b {
        self.admissions
            .iter()
            .filter(|item| !item.acknowledged)
            .filter_map(|item| items.get(&item.identity).copied())
            .take(PAGE_SIZE)
    }

    fn nothing(&self) -> Reply {
        Reply::Nothing {
            position: self.accepted.map(BatchKey::position),
            more: false,
        }
    }
}

impl Frozen {
    fn reply(&self) -> Reply {
        Reply::Batch {
            position: self.key.position(),
            batch_ref: self.key.batch_ref(),
            count: self.members.len(),
            checked_at_ms: self.checked_at_ms,
        }
    }
}

fn proof_expired(checked_at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(checked_at_ms) >= BATCH_AGE_MS
}

fn scanned_items<'a>(scan: &Scan<'a>) -> Result<Option<HashMap<Fingerprint, &'a Item>>, Refusal> {
    if scan.eligible.len() > MAX_SEEN {
        return Ok(None);
    }
    let mut items = HashMap::with_capacity(scan.eligible.len());
    for item in scan.eligible {
        if item.received_at_ms > scan.checked_at_ms || items.insert(item.identity, item).is_some() {
            return Err(Refusal::InvalidScan);
        }
    }
    Ok(Some(items))
}
