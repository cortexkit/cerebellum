//! Apply the rows from one browser answer without ordering them by delivery.

use super::{lock, upsert_row, AgentGrant, AgentGrantStoreError, AgentGrants};
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;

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
    NotApplied,
}

impl AgentGrants {
    /// Write every row in an answer or write none. Each row's terms (including
    /// its expiry, if any) must come from the frozen choice and answer time.
    /// Pass `None` when the service did not supply an actual answer time, not
    /// the delivery time or a lower bound such as the card's raise time.
    pub(crate) fn apply_browser_answer(
        &self,
        candidates: Vec<(AgentGrant, BrowserAnswerAdmission<'_>)>,
        answered_at_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
        let Some(answered_at_ms) = answered_at_ms.filter(|at| *at <= now_ms) else {
            return Ok(BrowserAnswerWrite::NotApplied);
        };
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
                    || row.expires_at_ms.is_some_and(|expires| {
                        expires <= now_ms
                            || expires > answered_at_ms.saturating_add(THIRTY_MINUTES_MS)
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

        let mut state = lock(&self.state);
        let current = state.as_ref().map_err(Clone::clone)?;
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

        let mut next = current.clone();
        let ids = candidates
            .into_iter()
            .map(|(mut row, _)| {
                row.granted_at_ms = answered_at_ms;
                upsert_row(&mut next, row)
            })
            .collect::<Result<_, _>>()?;
        self.publish(&mut state, next, now_ms)?;
        Ok(BrowserAnswerWrite::Applied(ids))
    }
}

#[cfg(test)]
mod tests;
