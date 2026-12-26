//! Apply the rows from one browser answer without ordering them by delivery.

use super::{
    upsert_row, AgentGrant, AgentGrantStoreError, AgentGrants, BrowserTarget,
    ClassificationUpgrade, GrantHolder, GrantSubject, WebsiteDeadline,
};
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use std::sync::Weak;

/// Evidence for writing one identity. The caller must establish that an
/// answer can mint an absent row: absence alone can't distinguish a new grant
/// from an expired or revoked one.
pub(crate) enum BrowserAnswerAdmission<'a> {
    Insert,
    Replace {
        previous: &'a AgentGrant,
        /// Proven upper bound on the time the previous row was answered, for
        /// example when that exact row was observed before the new card opened.
        /// Legacy row timestamps alone aren't proof: some are based on when
        /// the card was raised rather than when it was answered.
        previous_answer_not_after_ms: u64,
    },
    Unproven,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BrowserAnswerWrite {
    Applied(Vec<String>),
    /// The batch is already stored. Does not confer authority to use it:
    /// call sites must still revalidate against live permission before dispatch.
    AlreadyApplied,
    /// The store saved the durable projection and published the batch, but the
    /// timed deadline passed on the elapsed clock during the save. The batch
    /// grants nothing, but still counts when checking whether a pending
    /// request's observation changed.
    ExpiredDuringSave,
    NotApplied,
}

impl AgentGrants {
    /// Keep the exact stored row for replacement and replay checks, even when
    /// its lease no longer supplies ordering evidence.
    pub(crate) fn browser_answer_row(
        &self,
        holder: &GrantHolder,
        subject: &GrantSubject,
        target: BrowserTarget,
    ) -> Result<Option<AgentGrant>, AgentGrantStoreError> {
        let state = self.state.lock();
        Ok(state
            .stored()
            .as_ref()
            .map_err(Clone::clone)?
            .grants
            .iter()
            .find(|row| {
                &row.holder == holder
                    && &row.subject == subject
                    && row.browser_target == Some(target)
                    && self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
            })
            .cloned())
    }

    /// A live timed answer retains its original wall stamp separately from its
    /// settlement label. Once its issuance ends, neither stamp orders a new
    /// request, though the row still occupies its stored identity.
    pub(crate) fn browser_answer_order_stamp(&self, row: &AgentGrant) -> Option<u64> {
        if !self.temporary_here(row) {
            return Some(row.granted_at_ms);
        }
        let mut state = self.state.lock();
        if state.stored().is_err() {
            return None;
        }
        state.websites.refresh(self);
        state
            .websites
            .issuance(row)
            .map(|lease| lease.answer_stamp_ms)
    }

    /// Publish all new authority in an answer together. Withdrawals can stand
    /// even if the answer cannot add authority. Each row's terms (including
    /// its expiry, if any) must come from the frozen choice and answer time.
    /// Pass `None` when the service did not supply an actual answer time, not
    /// the delivery time or a lower bound such as the card's raise time.
    pub(crate) fn apply_browser_answer(
        &self,
        candidates: Vec<(AgentGrant, BrowserAnswerAdmission<'_>)>,
        answered_at_ms: Option<u64>,
        now_ms: u64,
        deadline: Option<&WebsiteDeadline>,
    ) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
        self.apply_browser_answer_with_classification(
            candidates,
            answered_at_ms,
            now_ms,
            deadline,
            &[],
        )
    }

    pub(crate) fn apply_browser_answer_with_classification(
        &self,
        candidates: Vec<(AgentGrant, BrowserAnswerAdmission<'_>)>,
        answered_at_ms: Option<u64>,
        now_ms: u64,
        deadline: Option<&WebsiteDeadline>,
        waiting: &[Weak<ClassificationUpgrade>],
    ) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
        let Some(answered_at_ms) = answered_at_ms else {
            return Ok(BrowserAnswerWrite::NotApplied);
        };
        self.publish_browser_answer(candidates, answered_at_ms, now_ms, deadline, waiting)
    }

    /// Old cards without an answer timestamp can still make an isolated first
    /// insert. The card's raise time bounds the lifetime, not answer order.
    pub(crate) fn insert_legacy_browser_answer(
        &self,
        row: AgentGrant,
        now_ms: u64,
        deadline: Option<&WebsiteDeadline>,
    ) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
        let start = row.granted_at_ms;
        self.publish_browser_answer(
            vec![(row, BrowserAnswerAdmission::Insert)],
            start,
            now_ms,
            deadline,
            &[],
        )
    }

    /// An isolated legacy multi-site answer uses one conservative start for
    /// every row. The original raise time bounds expiry, not answer order.
    pub(crate) fn insert_legacy_browser_answers(
        &self,
        rows: Vec<AgentGrant>,
        raised_at_ms: u64,
        now_ms: u64,
        deadline: Option<&WebsiteDeadline>,
    ) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
        let start = deadline.map_or(raised_at_ms, |deadline| deadline.granted_at_ms);
        if rows.iter().any(|row| row.granted_at_ms != start) {
            return Ok(BrowserAnswerWrite::NotApplied);
        }
        self.publish_browser_answer(
            rows.into_iter()
                .map(|row| (row, BrowserAnswerAdmission::Insert))
                .collect(),
            raised_at_ms,
            now_ms,
            deadline,
            &[],
        )
    }

    fn publish_browser_answer(
        &self,
        candidates: Vec<(AgentGrant, BrowserAnswerAdmission<'_>)>,
        answered_at_ms: u64,
        now_ms: u64,
        deadline: Option<&WebsiteDeadline>,
        waiting: &[Weak<ClassificationUpgrade>],
    ) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
        // A temporary grant's lease comes only from a verified elapsed
        // acceptance reading, so a wall stamp later than this computer's wall
        // clock (one set back since) does not refuse it. Every other answer
        // still needs a stamp no later than now.
        if deadline.is_none() && answered_at_ms > now_ms {
            return Ok(BrowserAnswerWrite::NotApplied);
        }
        let granted_at_ms = deadline.map_or(answered_at_ms, |deadline| deadline.granted_at_ms);
        let Some((first, _)) = candidates.first() else {
            return Ok(BrowserAnswerWrite::NotApplied);
        };
        if first.browser_target.is_none()
            || first.card_ref.as_ref().is_none_or(String::is_empty)
            || candidates.iter().enumerate().any(|(index, (row, _))| {
                row.browser_target != first.browser_target
                    || row.holder != first.holder
                    || row.card_ref != first.card_ref
                    || row.machine_uuid != first.machine_uuid
                    || row.expires_at_ms != deadline.map(|deadline| deadline.wall_ms)
                    // The wall expiry only labels the row: the lease's elapsed
                    // deadline is checked below, before and after the save.
                    || row.expires_at_ms.is_some_and(|expires| {
                        answered_at_ms.checked_add(THIRTY_MINUTES_MS).is_none()
                            || !expires.checked_sub(granted_at_ms).is_some_and(|duration| {
                                (1..=THIRTY_MINUTES_MS).contains(&duration)
                            })
                    })
                    || candidates[..index]
                        .iter()
                        .any(|(other, _)| row.same_identity(other))
            })
        {
            return Ok(BrowserAnswerWrite::NotApplied);
        }
        if self.machine_uuid.as_deref() != Some(first.machine_uuid.as_str()) {
            return Err(AgentGrantStoreError::NoMachineIdentity);
        }

        let mut state = self.state.write();
        self.while_removals_are_known(|| {
            self.recover_for_write(&mut state)?;
            let current = state.stored().as_ref().map_err(Clone::clone)?;
            let mut already_applied = 0;
            for (row, admission) in &candidates {
                let existing = current.grants.iter().find(|old| old.same_identity(row));
                if existing.is_some_and(|old| old.card_ref == row.card_ref) {
                    already_applied += 1;
                    continue;
                }
                match (existing, admission) {
                    (None, BrowserAnswerAdmission::Insert) => {}
                    (
                        Some(old),
                        BrowserAnswerAdmission::Replace {
                            previous,
                            previous_answer_not_after_ms,
                        },
                    ) if old == *previous && *previous_answer_not_after_ms < answered_at_ms => {}
                    _ => return Ok(BrowserAnswerWrite::NotApplied),
                }
            }
            if already_applied != 0 {
                // A partial replay must not recreate rows lost to revocation or
                // replace rows from a different answer.
                return Ok(if already_applied == candidates.len() {
                    BrowserAnswerWrite::AlreadyApplied
                } else {
                    BrowserAnswerWrite::NotApplied
                });
            }

            // One answer counts as a whole: if a part of it was removed since, the
            // person is asked again about all of it.
            let now = self.moment();
            if candidates
                .iter()
                .any(|(row, _)| !state.removals.permit(row, now))
            {
                return Ok(BrowserAnswerWrite::NotApplied);
            }

            let mut next = current.clone();
            let ids: Vec<_> = candidates
                .into_iter()
                .map(|(mut row, _)| {
                    row.granted_at_ms = granted_at_ms;
                    upsert_row(&mut next, row)
                })
                .collect::<Result<_, _>>()?;
            if deadline.is_some_and(|deadline| !state.websites.permits_write(self, deadline)) {
                return Ok(BrowserAnswerWrite::NotApplied);
            }
            self.publish_with_classification(&mut state, next, now_ms, &ids, deadline, waiting)?;
            // The deadline was checked before the durable write, which can take
            // long enough for it to pass. Sample the elapsed clock again before any
            // other caller can take the state lock and see these rows. The sample
            // also drops their now-dead leases, so they never authorize anything.
            if deadline.is_some_and(|deadline| !state.websites.permits_write(self, deadline)) {
                return Ok(BrowserAnswerWrite::ExpiredDuringSave);
            }
            Ok(BrowserAnswerWrite::Applied(ids))
        })
    }
}

#[cfg(test)]
mod tests;
