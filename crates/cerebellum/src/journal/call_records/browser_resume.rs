//! Process-local continuations for held browser consent. Never serialize arguments.

use super::late::{ConsentEnding, HandoffEnding, LateOutcome, Phase};
use super::*;
use crate::browser_session::IdleHold;
use cortexkit_role_tool_provider::late_results::LateEntry;

pub(crate) struct BrowserResume {
    pub frame: Frame,
    pub facts: crate::AcceptedBindFacts,
    pub bind_sequence: u64,
    pub head: Option<((u16, u32), u64)>,
    pub approved: bool,
    pub ask_id: String,
    pub created: Instant,
    pub may_cold_navigate: bool,
    pub idle_hold: Option<IdleHold>,
}

/// Even an action that must never resume (such as a coordinate click) can
/// hold a session for consent. Retain only the pin and its cancellation keys.
#[derive(Debug)]
pub(crate) struct BrowserHold {
    pub idle: IdleHold,
    pub request: (u16, u32, u64),
    pub head_route: (u16, u32),
    pub head_scope: Option<ScopeIdentity>,
}

impl Entry {
    pub(super) fn clear_browser_request(&mut self) {
        if self.browser_hold.is_some() || self.browser_resume.is_some() {
            let local = self.local_mut();
            local.browser_hold = None;
            local.browser_resume = None;
        }
    }
}

/// Withdrawals the wire loop has signalled whose journal settlement has not
/// run yet. The settlement waits its turn off the wire loop, so without this
/// a consent approval arriving in between could still claim and run a call
/// its caller already cancelled, or one whose scope already ended. Its own
/// small lock is never held across the call-record mutex or a disk write.
#[derive(Debug, Default)]
pub(super) struct WithdrawLatch {
    pending: std::sync::Mutex<Latched>,
}

/// Cancelled request addresses, and scopes whose end was announced.
type Latched = (
    std::collections::HashSet<(u16, u32, u64)>,
    std::collections::HashSet<ScopeIdentity>,
);

impl WithdrawLatch {
    fn lock(&self) -> std::sync::MutexGuard<'_, Latched> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn scope(&self, scope: &ScopeIdentity) -> bool {
        self.lock().1.contains(scope)
    }

    pub(super) fn end_scope(&self, scope: &ScopeIdentity) {
        self.lock().1.remove(scope);
    }

    fn holds(&self, resume: &BrowserResume, scope: &ScopeIdentity) -> bool {
        let header = &resume.frame.header;
        let latched = self.lock();
        latched
            .0
            .contains(&(header.channel, header.epoch, header.corr))
            || latched.1.contains(scope)
    }
}

impl std::fmt::Debug for BrowserResume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Arguments can contain typed text and must not enter diagnostics.
        f.debug_struct("BrowserResume")
            .field("approved", &self.approved)
            .finish_non_exhaustive()
    }
}

impl CallRecords {
    pub(crate) fn browser_request_bytes(&self, principal: &str, key: &str) -> Option<usize> {
        self.lock()
            .entries
            .get(&(principal, key) as &dyn KeyParts)?
            .browser_resume
            .as_ref()
            .map(|resume| resume.frame.body.len())
    }
    pub(crate) fn retain_browser_request(
        &self,
        principal: &str,
        key: &str,
        resume: Option<BrowserResume>,
        hold: Option<BrowserHold>,
        tasks: &crate::browser_held::Tasks,
    ) {
        let mut inner = self.lock();
        let (running, running_bytes) = tasks.usage();
        let (count, bytes) = inner
            .entries
            .values()
            .filter_map(|entry| entry.browser_resume.as_ref())
            .fold((0, 0), |(count, bytes), resume| {
                (count + 1, bytes + resume.frame.body.len())
            });
        if let Some(entry) = inner.entries.get_mut(&(principal, key) as &dyn KeyParts) {
            if let Some(hold) = hold {
                entry.browser_hold = Some(Box::new(hold));
            }
            if let Some(resume) = resume.filter(|resume| {
                count + running < CACHE_MAX_REPLIES
                    && bytes
                        .saturating_add(running_bytes)
                        .saturating_add(resume.frame.body.len())
                        <= CACHE_MAX_BYTES
                    && resume.frame.body.len() <= CACHE_MAX_REPLY_BYTES
            }) {
                entry.browser_resume = Some(Box::new(resume));
            }
        }
    }

    pub(crate) fn approved_browser_requests(&self) -> Vec<(String, String)> {
        self.lock()
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry
                    .browser_resume
                    .as_ref()
                    .is_some_and(|resume| resume.approved)
            })
            .map(|(key, _)| (key.0.to_string(), key.1.to_string()))
            .collect()
    }

    /// Claim custody before dispatch. Scope end, withdrawal and a second drain
    /// all compete under the same lock; only the winner may run the request.
    pub(crate) fn claim_browser_request(
        &self,
        principal: &str,
        call_key: &str,
        now: u64,
        admitted: impl FnOnce(&BrowserResume) -> bool,
    ) -> Result<Option<BrowserResume>, CallRecordError> {
        let mut inner = self.lock();
        let key = Key::from((principal, call_key));
        let Some(entry) = inner.entries.get(&key) else {
            return Ok(None);
        };
        let Some(held) = entry.record.handoff.as_ref() else {
            return Ok(None);
        };
        if !matches!(held.phase, Phase::Pending)
            || entry.held_dispatched
            || entry.consent_ended
            || inner.ended_scopes.contains(&held.scope)
            || !entry
                .browser_resume
                .as_ref()
                .is_some_and(|resume| resume.approved)
            || self
                .latch
                .holds(entry.browser_resume.as_ref().unwrap(), &held.scope)
        {
            return Ok(None);
        }
        let resume = entry.browser_resume.as_ref().unwrap();
        if resume.created.elapsed() > CACHE_MAX_AGE || !admitted(resume) {
            self.finish_held_locked(
                &mut inner,
                &key,
                LateOutcome::Consent(ConsentEnding::Approved),
                now,
            )?;
            return Ok(None);
        }
        let mut record = entry.record.to_record(&key);
        // Page text must never reach durable records. Call-record format 6
        // already understands Unknown; after a restart it conservatively
        // becomes outcome_unknown, without requiring a newer call-record reader.
        // The actual reply is delivered only from the bounded memory cache.
        record.handoff.as_mut().unwrap().phase = Phase::Result {
            outcome: LateOutcome::Handoff(HandoffEnding::Unknown),
            settled_at: now,
        };
        record.outcome = Some("unknown".into());
        record.state = CallState::Unknown;
        record.refusal_reason = None;
        record.settled_at_ms = Some(now);
        self.write(&mut inner, &record, now)?;
        let ask_id = record.handoff.as_ref().unwrap().consent.clone().unwrap();
        let row = Row::from_record(record, &mut inner.shared);
        let entry = inner.entries.get_mut(&key).unwrap();
        entry.record = row;
        let local = entry.local_mut();
        local.held_dispatched = true;
        if let Some(resume) = local.browser_resume.as_mut() {
            resume.idle_hold = local.browser_hold.take().map(|hold| hold.idle);
            resume.ask_id = ask_id;
        }
        Ok(local.browser_resume.take().map(|resume| *resume))
    }

    /// Drop the executable request before waiting for the consent session's
    /// lock, so a concurrent answer can save a grant but cannot run the call.
    pub(crate) fn prevent_consent_resume(&self, principal: &str, call_key: &str) {
        if let Some(entry) = self
            .lock()
            .entries
            .get_mut(&(principal, call_key) as &dyn KeyParts)
        {
            if entry
                .record
                .handoff
                .as_ref()
                .is_some_and(|held| held.is_consent() && matches!(held.phase, Phase::Pending))
            {
                entry.clear_browser_request();
            }
        }
    }

    pub(crate) fn stoppable_consent(&self, principal: &str, call_key: &str) -> Option<String> {
        let inner = self.lock();
        let entry = inner.entries.get(&(principal, call_key) as &dyn KeyParts)?;
        match entry.record.handoff.as_ref() {
            Some(held) if matches!(held.phase, Phase::Pending) => held.consent.clone(),
            _ => entry.cancelled_wait.clone(),
        }
    }

    pub(crate) fn note_cancelled_wait(&self, principal: &str, call_key: &str, id: &str) {
        if let Some(entry) = self
            .lock()
            .entries
            .get_mut(&(principal, call_key) as &dyn KeyParts)
        {
            entry.cancelled_wait = Some(id.to_owned());
        }
    }

    /// End the hold and release its request, without changing the card.
    pub(crate) fn abandon_held_call(
        &self,
        principal: &str,
        call_key: &str,
        now: u64,
    ) -> Result<(), CallRecordError> {
        let mut inner = self.lock();
        let key = Key::from((principal, call_key));
        let Some(entry) =
            inner.entries.get_mut(&key).filter(|entry| {
                entry.browser_resume.is_some()
                    || entry.browser_hold.is_some()
                    || entry.record.handoff.as_ref().is_some_and(|held| {
                        held.is_consent() && matches!(held.phase, Phase::Pending)
                    })
            })
        else {
            return Ok(());
        };
        entry.clear_browser_request();
        self.finish_held_locked(
            &mut inner,
            &key,
            LateOutcome::Consent(ConsentEnding::Withdrawn),
            now,
        )
    }

    pub(crate) fn abandon_browser_route(&self, channel: u16, epoch: u32, now: u64) {
        let keys: Vec<_> = self
            .lock()
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry.browser_hold.as_ref().is_some_and(|hold| {
                    (hold.request.0, hold.request.1) == (channel, epoch)
                        || hold.head_route == (channel, epoch)
                }) || entry.browser_resume.as_ref().is_some_and(|resume| {
                    (resume.frame.header.channel, resume.frame.header.epoch) == (channel, epoch)
                        || resume
                            .head
                            .is_some_and(|(route, _)| route == (channel, epoch))
                })
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            let mut inner = self.lock();
            let approved = inner
                .entries
                .get_mut(&key)
                .and_then(|entry| {
                    entry.browser_hold = None;
                    entry.browser_resume.take()
                })
                .is_some_and(|resume| resume.approved);
            // Closing a route is not proof that its scope ended. Leave an
            // unanswered card answerable, but discard its executable request.
            if approved {
                let _ = self.finish_held_locked(
                    &mut inner,
                    &key,
                    LateOutcome::Consent(ConsentEnding::Approved),
                    now,
                );
            }
        }
    }

    /// Mark a cancelled request before its settlement is handed off, so no
    /// consent claim can take it in the meantime. Touches no call record.
    pub(crate) fn latch_correlation(&self, address: (u16, u32, u64)) {
        self.latch.lock().0.insert(address);
    }

    /// [`Self::latch_correlation`] for a scope whose end the daemon announced.
    pub(crate) fn latch_scope(&self, scope: &ScopeIdentity) {
        self.latch.lock().1.insert(scope.clone());
    }

    pub(crate) fn abandon_browser_correlation(
        &self,
        channel: u16,
        epoch: u32,
        corr: u64,
        now: u64,
    ) {
        let keys: Vec<_> = self
            .lock()
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry
                    .browser_hold
                    .as_ref()
                    .is_some_and(|hold| hold.request == (channel, epoch, corr))
                    || entry.browser_resume.as_ref().is_some_and(|resume| {
                        let header = &resume.frame.header;
                        (header.channel, header.epoch, header.corr) == (channel, epoch, corr)
                    })
            })
            .map(|(key, _)| key.clone())
            .collect();
        for Key(principal, key) in keys {
            let _ = self.abandon_held_call(&principal, &key, now);
        }
        self.latch.lock().0.remove(&(channel, epoch, corr));
    }

    pub(crate) fn finish_browser_request(
        &self,
        principal: &str,
        call_key: &str,
        mut reply: Frame,
        evidence: DispatchEvidence,
        release: crate::grant_enforcement::reply_release::Release,
        now: u64,
    ) -> Result<(), CallRecordError> {
        let mut inner = self.lock();
        let key = Key::from((principal, call_key));
        let Some(entry) = inner.entries.get(&key) else {
            return Ok(());
        };
        // A continuation may itself start a login handoff. If that handoff is
        // still pending, do not turn this reply into a final result.
        if entry
            .record
            .handoff
            .as_ref()
            .is_some_and(|held| matches!(held.phase, Phase::Pending))
        {
            return Ok(());
        }
        let value: Value = serde_json::from_slice(&reply.body)
            .unwrap_or_else(|_| json!({"outcome":"outcome_unknown"}));
        let notice_outcome =
            crate::event_publish::late_result_outcome(&value, reply.header.ty == FrameType::Error)
                .to_owned();
        let mut body = value.get("structuredContent").cloned().unwrap_or(value);
        let dispatched = evidence.committed || evidence.gate_dispatched;
        if reply.header.ty == FrameType::Error && !dispatched {
            body = json!({"outcome":"not_started","reason":body["code"],"detail":{"refusal":body}});
        } else if matches!(
            body["outcome"].as_str(),
            Some(
                "stale_snapshot"
                    | "ref_not_found"
                    | "ref_ambiguous"
                    | "classification_unavailable"
                    | "credential_form_submit"
                    | "financial_form_submit"
                    | "authorization_denied"
                    | "consent_unavailable"
                    | "invalid_request"
                    | "refused"
            )
        ) && body["input_dispatched"] != true
            && !dispatched
        {
            let reason = body
                .get("reason")
                .filter(|reason| reason.is_string())
                .cloned()
                .unwrap_or_else(|| body["outcome"].clone());
            body = json!({"outcome":"not_started","reason":reason,"detail":{"refusal":body}});
        }
        if entry.record.handoff.as_ref().is_some_and(|held| {
            held.is_consent()
                && matches!(
                    held.phase,
                    Phase::Result {
                        outcome: LateOutcome::Handoff(HandoffEnding::Unknown),
                        ..
                    }
                )
        }) {
            let settlement = Settlement::from_reply_with_release(
                &reply,
                DispatchEvidence {
                    refused_before_dispatch: !dispatched && body["outcome"] == "not_started",
                    ..evidence
                },
                release.clone(),
            );
            let mut record = entry.record.to_record(&key);
            record.state = settlement.state;
            record.outcome = settlement.outcome;
            record.refusal_reason = settlement.refusal_reason;
            record.settled_at_ms = Some(now);
            // Write the observed outcome, not the response body. The handoff
            // still reports outcome_unknown after restart, when the body is gone.
            let _ = self.write(&mut inner, &record, now);
            let row = Row::from_record(record, &mut inner.shared);
            inner.entries.get_mut(&key).unwrap().record = row;
        }
        // A continuation has no initial recipient for an initial-only reply.
        // Keep the durable settlement, but do not offer the picture as an overlay.
        let retained = release.retain_body().then(|| {
            let body = serde_json::to_vec(&body).expect("browser result serializes");
            crate::egress::replace_body(&mut reply, body);
            reply
        });
        let freed = inner.entries[&key].reply_bytes;
        inner.cached_bytes -= freed;
        inner.cached.retain(|cached| cached != &key);
        let entry = inner.entries.get_mut(&key).unwrap();
        entry.reply = None;
        entry.reply_bytes = 0;
        entry.cached_at = None;
        entry.resumed_result = true;
        if let Some(reply) = retained.filter(|reply| reply.body.len() <= CACHE_MAX_REPLY_BYTES) {
            let size = reply.body.len();
            entry.reply = Some(CachedReply(Arc::new(RetainedReply {
                frame: reply,
                action: entry
                    .replay_tool
                    .as_ref()
                    .map(|tool| (*tool.action).clone()),
                release,
                outcome: entry.record.outcome(),
                input_posted: None,
                #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
                picture_text_original_len: None,
            })));
            entry.reply_bytes = size;
            entry.cached_at = Some(Instant::now());
            inner.cached_bytes += size;
            inner.cached.push_back(key.clone());
        }
        while inner.cached.len() > CACHE_MAX_REPLIES || inner.cached_bytes > CACHE_MAX_BYTES {
            let Some(oldest) = inner.cached.pop_front() else {
                break;
            };
            if let Some(entry) = inner.entries.get_mut(&oldest) {
                entry.reply = None;
                entry.cached_at = None;
                inner.cached_bytes -= std::mem::take(&mut entry.reply_bytes);
            }
        }
        super::late::next_seq(&mut inner, &key);
        self.bound_late(&mut inner, now)?;
        self.publish_late_notice(&inner, &key, &notice_outcome);
        if let Some(display) = self.display.get().and_then(std::sync::Weak::upgrade) {
            display.completed(principal, call_key, &body);
        }
        Ok(())
    }

    pub(super) fn retained_browser_result(inner: &Inner, late: &LateEntry) -> Option<CachedReply> {
        if late.kind == cortexkit_role_tool_provider::late_results::kinds::EXPIRED {
            return None;
        }
        let entry = inner
            .entries
            .get(&(late.custodian.as_str(), late.call_key.as_str()) as &dyn KeyParts)?;
        (entry.resumed_result
            && entry
                .cached_at
                .is_some_and(|at| at.elapsed() <= CACHE_MAX_AGE))
        .then(|| entry.reply.clone())
        .flatten()
    }

    pub(super) fn overlay_browser_result(late: &mut LateEntry, reply: CachedReply) -> bool {
        if let Some(result) = reply.result().filter(|_| reply.permits_disclosure()) {
            if result["outcome"] == "not_started" {
                late.kind = "not_started".into();
                late.reason = result["reason"].as_str().map(str::to_owned);
            }
            late.result = Some(result);
            true
        } else {
            false
        }
    }

    /// Drop a resumed browser reply once its late result is acknowledged.
    /// Until then a consumer that lost a late_results response can pull the
    /// same observed result again, within the cache's memory bounds.
    pub(super) fn release_resumed_reply(inner: &mut Inner, key: &Key) {
        if let Some(entry) = inner
            .entries
            .get_mut(key)
            .filter(|entry| entry.resumed_result)
        {
            entry.reply = None;
            entry.cached_at = None;
            inner.cached_bytes -= std::mem::take(&mut entry.reply_bytes);
        }
    }

    #[cfg(test)]
    pub(crate) fn browser_request_count(&self) -> usize {
        self.lock()
            .entries
            .values()
            .filter(|entry| entry.browser_resume.is_some())
            .count()
    }
}
