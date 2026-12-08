//! Continuations of an explicitly approved takeover, not configuration grants.

use super::*;
use crate::cingulate_client::{answer_time::THIRTY_MINUTES_MS, live_call::SessionKey};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::clock::{MonoInstant, MonotonicClock};
use cerebellum_core::consent::TakeoverAction;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ApprovalKey {
    agent: String,
    pid: u32,
    bundle: String,
    generation: String,
}

impl ApprovalKey {
    fn target(&self) -> ProcessGrant {
        ProcessGrant {
            pid: self.pid,
            bundle_identity: self.bundle.clone(),
            process_generation_evidence: self.generation.clone(),
        }
    }
}

pub(super) struct Question {
    key: ApprovalKey,
    id: String,
    conversation: String,
    scope: SessionKey,
    app: String,
}

impl Question {
    pub(super) fn subject(&self) -> Subject {
        Subject::TimedTakeover {
            id: self.id.clone(),
            scope: self.scope.clone(),
            conversation_key: self.conversation.clone(),
        }
    }

    pub(super) fn disclosure(&self) -> String {
        // Cingulate displays the requester separately from these card facts.
        format!(
            "This covers the use of your mouse in {} for the next 30 minutes.",
            self.app,
        )
    }
}

struct Entry {
    id: String,
    expires: MonoInstant,
    granted_at_ms: Option<u64>,
    device_checked: bool,
}

pub(crate) struct TimedTakeoverRow {
    pub(crate) id: String,
    pub(crate) agent: String,
    pub(crate) target: ProcessGrant,
    pub(crate) granted_at_ms: u64,
    pub(crate) expires_at_ms: u64,
}

#[derive(Default)]
pub(super) struct Approvals {
    enabled: bool,
    entries: HashMap<ApprovalKey, Entry>,
}

impl Approvals {
    fn entry(&mut self, key: ApprovalKey, now: MonoInstant, device_check: bool) -> Option<&Entry> {
        // The freshly resolved target proves any previous process at this PID
        // is gone. Nothing for that process can be carried across PID reuse.
        self.entries.retain(|old, entry| {
            entry.expires > now
                && (old.pid != key.pid
                    || (old.bundle == key.bundle && old.generation == key.generation))
                && (*old != key || !device_check || entry.device_checked)
        });
        Some(match self.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut nonce = [0; 16];
                getrandom::getrandom(&mut nonce).ok()?;
                entry.insert(Entry {
                    id: format!("takeover_{:032x}", u128::from_be_bytes(nonce)),
                    expires: now.saturating_add(TAKEOVER_QUESTION_DEADLINE),
                    granted_at_ms: None,
                    device_checked: device_check,
                })
            }
        })
    }
}

impl ComputerGrants {
    /// Apply the live takeover setting without granting takeover to any caller.
    #[doc(hidden)]
    pub fn set_takeover_timed(&self, enabled: bool) {
        let mut state = lock(&self.state);
        state.timed_takeover.enabled = enabled;
        if !enabled {
            state.timed_takeover.entries.clear();
        }
    }

    pub(crate) async fn require_takeover_dispatch_for_process(
        self: &Arc<Self>,
        action: TakeoverAction,
        target: &ProcessGrant,
        display_name: String,
        context: &ConsentContext,
        cancel: &CancelHandle,
        clock: &impl MonotonicClock,
    ) -> Result<TakeoverDispatch, ConsentRefusal> {
        // A whole-computer permission keeps its ordinary enforcement and never
        // seeds a timed approval. Only the answer to a card offering 30 minutes
        // in the named app can do that.
        if self.agent_grants.store_error().is_some()
            || self
                .authorizing_row(&context.caller, &GrantNeed::Takeover)
                .is_some()
        {
            return self
                .require_takeover_dispatch(action, context, cancel)
                .await;
        }
        let mut question = None;
        if let Some((key, scope)) = approval_key(target, context, cancel) {
            let mut state = lock(&self.state);
            let eligible = state.timed_takeover.enabled
                && !state
                    .takeover_denies
                    .contains(&context.caller.conversation_key)
                && context.route.route_open();
            let entry = eligible
                .then(|| {
                    state.timed_takeover.entry(
                        key.clone(),
                        clock.now(),
                        context.approvals.device_check,
                    )
                })
                .flatten();
            if let Some(entry) = entry {
                if entry.granted_at_ms.is_some() {
                    return Ok(TakeoverDispatch {
                        admission: GrantAdmission::default(),
                        token: OnceDispatchToken::admitted_by_takeover_grant(action),
                        timed: true,
                    });
                }
                question = Some(Question {
                    key,
                    id: entry.id.clone(),
                    scope,
                    conversation: context.caller.conversation_key.clone(),
                    app: display_name,
                });
            }
        }
        let dispatch = self
            .require_takeover_dispatch_inner(action, context, cancel, question.as_ref())
            .await?;
        if let Some(question) = question.as_ref().filter(|_| dispatch.timed()) {
            self.remember_timed_takeover(question, context, cancel, clock.now())?;
        }
        Ok(dispatch)
    }

    fn remember_timed_takeover(
        &self,
        question: &Question,
        context: &ConsentContext,
        cancel: &CancelHandle,
        now: MonoInstant,
    ) -> Result<(), ConsentRefusal> {
        let mut state = lock(&self.state);
        if !context.route.route_open() {
            return Err(ConsentRefusal::RouteClosed);
        }
        if cancel.is_cancelled() || *context.drain.borrow() {
            return Err(ConsentRefusal::Cancelled);
        }
        // Revocation and tightening remove the pending entry too. A delayed
        // answer must not restore what the person just withdrew.
        let Some(entry) = state.timed_takeover.entries.get_mut(&question.key) else {
            return Err(ConsentRefusal::GrantedNotExecuted);
        };
        if entry.id != question.id || entry.expires <= now {
            return Err(ConsentRefusal::GrantedNotExecuted);
        }
        if entry.granted_at_ms.is_none() {
            entry.granted_at_ms = Some(self.agent_grants.now_ms());
            entry.expires = now.saturating_add(Duration::from_millis(THIRTY_MINUTES_MS));
        }
        Ok(())
    }

    pub(crate) fn timed_takeover_rows(
        &self,
        agent: Option<&str>,
        now: MonoInstant,
        target_ended: impl Fn(&ProcessGrant) -> bool,
    ) -> Vec<TimedTakeoverRow> {
        let rows: Vec<_> = {
            let mut state = lock(&self.state);
            state
                .timed_takeover
                .entries
                .retain(|_, entry| entry.expires > now);
            state
                .timed_takeover
                .entries
                .iter()
                .filter_map(|(key, entry)| {
                    let granted_at_ms = entry.granted_at_ms?;
                    agent
                        .is_none_or(|agent| key.agent == agent)
                        .then(|| TimedTakeoverRow {
                            id: entry.id.clone(),
                            agent: key.agent.clone(),
                            target: key.target(),
                            granted_at_ms,
                            expires_at_ms: granted_at_ms.saturating_add(THIRTY_MINUTES_MS),
                        })
                })
                .collect()
        };
        // A permissions read also discards exited processes, without polling
        // or holding the grants mutex across platform calls.
        let (gone, live): (Vec<_>, Vec<_>) =
            rows.into_iter().partition(|row| target_ended(&row.target));
        if !gone.is_empty() {
            let ids: HashSet<_> = gone.into_iter().map(|row| row.id).collect();
            lock(&self.state)
                .timed_takeover
                .entries
                .retain(|_, entry| !ids.contains(&entry.id));
        }
        live
    }

    pub(crate) fn revoke_timed_takeover(&self, id: &str, now: MonoInstant) -> bool {
        let mut state = lock(&self.state);
        let Some(agent) = state
            .timed_takeover
            .entries
            .iter()
            .find_map(|(key, entry)| {
                (entry.id == id && entry.granted_at_ms.is_some() && entry.expires > now)
                    .then(|| key.agent.clone())
            })
        else {
            return false;
        };
        state
            .timed_takeover
            .entries
            .retain(|key, _| key.agent != agent);
        true
    }

    pub(crate) fn revoke_timed_takeover_for_agent(&self, agent: &str) {
        lock(&self.state)
            .timed_takeover
            .entries
            .retain(|key, _| key.agent != agent);
    }
}

fn approval_key(
    target: &ProcessGrant,
    context: &ConsentContext,
    cancel: &CancelHandle,
) -> Option<(ApprovalKey, SessionKey)> {
    if context.unattended
        || context.agent_run
        || crate::codemode::active()
        || cancel.is_cancelled()
        || *context.drain.borrow()
    {
        return None;
    }
    target.validate().ok()?;
    let holder = context.caller.holder.as_ref()?;
    let scope = context.caller.scope.as_ref()?;
    let live = context.carrier.as_ref()?.live().ok()?;
    let live_session = live.session();
    if live.agent_id() != Some(holder.agent_id())
        || live_session.scope_ref != scope.scope_ref
        || live_session.scope_epoch != scope.scope_epoch
        || serde_json::from_str::<subc_protocol::Principal>(&live_session.owner)
            .ok()
            .as_ref()
            != Some(&scope.owner)
        || !live.is_held()
    {
        return None;
    }
    Some((
        ApprovalKey {
            agent: holder.agent_id().to_owned(),
            pid: target.pid,
            bundle: target.bundle_identity.clone(),
            generation: target.process_generation_evidence.clone(),
        },
        live_session.clone(),
    ))
}
