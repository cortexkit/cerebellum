//! Continuations of an explicitly approved takeover, not configuration grants.

use super::*;
use crate::agent_grants::GrantHolder;
use crate::cingulate_client::{answer_time::THIRTY_MINUTES_MS, live_call::SessionKey};
use crate::consent_card::{Scope, Target, TargetKind};
use crate::scope_watch::ScopeKey;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::clock::{MonoInstant, MonotonicClock};
use cerebellum_core::consent::TakeoverAction;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ApprovalKey {
    holder: GrantHolder,
    pid: u32,
    bundle: String,
    generation: String,
}

#[derive(Debug)]
pub(crate) struct Approval {
    key: ApprovalKey,
    id: String,
}

impl Approval {
    fn new(key: &ApprovalKey, id: &str) -> Box<Self> {
        Box::new(Self {
            key: key.clone(),
            id: id.into(),
        })
    }

    /// Begin posting under the same lock used to withdraw or tighten the
    /// approval. Never hold that lock across the sequence of input events.
    pub(crate) fn begin_posting<T>(
        &self,
        grants: &ComputerGrants,
        clock: &impl MonotonicClock,
        scopes: Option<&crate::scope_watch::ScopeRevocation>,
        start: impl FnOnce() -> T,
    ) -> Option<T> {
        let mut state = lock(&grants.state);
        let timed = &mut state.timed_takeover;
        let entry = timed.entries.get(&self.key)?;
        if !timed.enabled
            || entry.id != self.id
            || entry.wall_window.is_none()
            || scopes
                .zip(entry.worker_scope.as_ref())
                .is_some_and(|(scopes, scope)| scopes.timed_scope_ended(scope))
        {
            return None;
        }
        if !entry.is_live(clock.suspend_inclusive_now(), grants.agent_grants.now_ms()) {
            timed.entries.remove(&self.key);
            return None;
        }
        Some(start())
    }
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
    previous_granted_at_ms: Option<u64>,
}

impl Question {
    pub(super) fn approval(&self) -> Box<Approval> {
        Approval::new(&self.key, &self.id)
    }

    pub(super) fn subject(&self) -> Subject {
        Subject::TimedTakeover {
            id: self.id.clone(),
            scope: self.scope.clone(),
            conversation_key: self.conversation.clone(),
        }
    }

    pub(super) fn card_fields(&self) -> (String, String, Target, Scope) {
        (
            format!("Allow mouse control in {} for 30 minutes", self.app),
            format!(
                "Let the agent use your mouse in {} for 30 minutes?",
                self.app
            ),
            Target {
                kind: TargetKind::App,
                label: self.app.clone(),
            },
            Scope::new()
                .with("app", self.key.bundle.as_str())
                .with("takeover", "mouse")
                .with("duration_ms", THIRTY_MINUTES_MS),
        )
    }

    pub(super) fn disclosure(&self) -> String {
        // Cingulate displays the requester separately from these card facts.
        format!(
            "This covers the use of your mouse in {app} for the next 30 minutes. {app} may come to the front while the agent works.",
            app = self.app,
        )
    }

    pub(super) fn app(&self) -> &str {
        &self.app
    }
}

struct Entry {
    id: String,
    expires: MonoInstant,
    wall_window: Option<WallWindow>,
    device_checked: bool,
    worker_scope: Option<ScopeKey>,
}

struct WallWindow {
    granted_at_ms: u64,
    expires_at_ms: u64,
}

impl Entry {
    fn is_live(&self, now: MonoInstant, now_ms: u64) -> bool {
        // The monotonic deadline counts sleep even if the wall clock moves
        // back. The displayed wall window can also end the approval sooner.
        self.expires > now
            && self
                .wall_window
                .as_ref()
                .is_none_or(|window| (window.granted_at_ms..window.expires_at_ms).contains(&now_ms))
    }

    fn matches_worker_scope(&self, current: Option<&ScopeKey>) -> bool {
        self.worker_scope.as_ref() == current
    }
}

pub(crate) struct TimedTakeoverRow {
    pub(crate) id: String,
    pub(crate) holder: GrantHolder,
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
    fn entry(
        &mut self,
        key: ApprovalKey,
        now: MonoInstant,
        now_ms: u64,
        device_check: bool,
        worker_scope: Option<&ScopeKey>,
    ) -> Option<&Entry> {
        if self.entries.iter().any(|(old, entry)| {
            old.holder == key.holder
                && worker_scope
                    .zip(entry.worker_scope.as_ref())
                    .is_some_and(|(current, recorded)| current.precedes(recorded))
        }) {
            return None;
        }
        // The freshly resolved target proves any previous process at this PID
        // is gone. Nothing for that process can be carried across PID reuse.
        self.entries.retain(|old, entry| {
            entry.is_live(now, now_ms)
                && !(old.holder == key.holder
                    && entry
                        .worker_scope
                        .as_ref()
                        .zip(worker_scope)
                        .is_some_and(|(recorded, current)| recorded.precedes(current)))
                && (old.pid != key.pid
                    || (old.bundle == key.bundle && old.generation == key.generation))
                && (*old != key
                    || ((!device_check || entry.device_checked)
                        && entry.matches_worker_scope(worker_scope)))
        });
        Some(match self.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut nonce = [0; 16];
                getrandom::getrandom(&mut nonce).ok()?;
                entry.insert(Entry {
                    id: format!("takeover_{:032x}", u128::from_be_bytes(nonce)),
                    expires: now.saturating_add(TAKEOVER_QUESTION_DEADLINE),
                    wall_window: None,
                    device_checked: device_check,
                    worker_scope: worker_scope.cloned(),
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
            let worker_scope = match key.holder {
                GrantHolder::Worker { .. } => context.caller.scope.as_ref(),
                GrantHolder::Head { .. } => None,
            };
            let mut state = lock(&self.state);
            if worker_scope_ended(context, worker_scope) {
                return Err(ConsentRefusal::RouteClosed);
            }
            let eligible = state.timed_takeover.enabled
                && !state
                    .takeover_denies
                    .contains(&context.caller.conversation_key)
                && context.route.route_open();
            let entry = eligible
                .then(|| {
                    state.timed_takeover.entry(
                        key.clone(),
                        clock.suspend_inclusive_now(),
                        self.agent_grants.now_ms(),
                        context.approvals.device_check,
                        worker_scope,
                    )
                })
                .flatten();
            if let Some(entry) = entry {
                if entry.wall_window.is_some() && self.agent_grants.revoke_drain.ready() {
                    return Ok(TakeoverDispatch {
                        admission: GrantAdmission::default(),
                        token: OnceDispatchToken::admitted_by_takeover_grant(action),
                        timed: Some(Approval::new(&key, &entry.id)),
                    });
                }
                question = Some(Question {
                    key,
                    id: entry.id.clone(),
                    scope,
                    conversation: context.caller.conversation_key.clone(),
                    app: display_name,
                    previous_granted_at_ms: entry
                        .wall_window
                        .as_ref()
                        .map(|window| window.granted_at_ms),
                });
            }
        }
        let dispatch = self
            .require_takeover_dispatch_inner(action, context, cancel, question.as_ref())
            .await?;
        if let Some(question) = question.as_ref().filter(|_| dispatch.timed()) {
            self.remember_timed_takeover(question, context, cancel, clock.suspend_inclusive_now())?;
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
        if matches!(question.key.holder, GrantHolder::Worker { .. })
            && worker_scope_ended(context, context.caller.scope.as_ref())
        {
            return Err(ConsentRefusal::RouteClosed);
        }
        if cancel.is_cancelled() || *context.drain.borrow() {
            return Err(ConsentRefusal::Cancelled);
        }
        // Revocation and tightening remove the pending entry too. A delayed
        // answer must not restore what the person just withdrew.
        let now_ms = self.agent_grants.now_ms();
        let entries = &mut state.timed_takeover.entries;
        let Some(entry) = entries.get_mut(&question.key) else {
            return Err(ConsentRefusal::GrantedNotExecuted);
        };
        if !entry.is_live(now, now_ms) {
            entries.remove(&question.key);
            return Err(ConsentRefusal::GrantedNotExecuted);
        }
        if entry.id != question.id {
            return Err(ConsentRefusal::GrantedNotExecuted);
        }
        if entry.wall_window.is_none()
            || entry
                .wall_window
                .as_ref()
                .is_some_and(|window| Some(window.granted_at_ms) == question.previous_granted_at_ms)
        {
            entry.wall_window = Some(WallWindow {
                granted_at_ms: now_ms,
                expires_at_ms: now_ms.saturating_add(THIRTY_MINUTES_MS),
            });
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
            let now_ms = self.agent_grants.now_ms();
            state
                .timed_takeover
                .entries
                .retain(|_, entry| entry.is_live(now, now_ms));
            state
                .timed_takeover
                .entries
                .iter()
                .filter_map(|(key, entry)| {
                    let window = entry.wall_window.as_ref()?;
                    agent
                        .is_none_or(|agent| key.holder.agent_id() == agent)
                        .then(|| TimedTakeoverRow {
                            id: entry.id.clone(),
                            holder: key.holder.clone(),
                            target: key.target(),
                            granted_at_ms: window.granted_at_ms,
                            expires_at_ms: window.expires_at_ms,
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

    pub(crate) fn revoke_timed_takeover(
        &self,
        id: &str,
        now: MonoInstant,
        requested_at_ms: Option<u64>,
    ) -> crate::permissions::RevokeOutcome {
        use crate::permissions::RevokeOutcome;
        let mut state = lock(&self.state);
        let now_ms = self.agent_grants.now_ms();
        state
            .timed_takeover
            .entries
            .retain(|_, entry| entry.is_live(now, now_ms));
        let Some(granted_at_ms) = state.timed_takeover.entries.values().find_map(|entry| {
            let window = entry.wall_window.as_ref().filter(|_| entry.id == id)?;
            Some(window.granted_at_ms)
        }) else {
            return RevokeOutcome::NotFound;
        };
        let outcome = RevokeOutcome::for_live_row(granted_at_ms, requested_at_ms);
        if outcome != RevokeOutcome::Revoked {
            return outcome;
        }
        state
            .timed_takeover
            .entries
            .retain(|_, entry| entry.id != id);
        outcome
    }

    pub(crate) fn revoke_timed_takeover_for_agent(
        &self,
        agent: &str,
        requested_at_ms: Option<u64>,
    ) {
        lock(&self.state)
            .timed_takeover
            .entries
            .retain(|key, entry| {
                key.holder.agent_id() != agent
                    || requested_at_ms.is_some_and(|requested| {
                        // Pending cards have not issued an approval. A queued
                        // revoke cannot date them; a direct revoke clears them.
                        entry
                            .wall_window
                            .as_ref()
                            .is_none_or(|window| window.granted_at_ms > requested)
                    })
            });
    }

    pub(crate) fn revoke_timed_takeover_scopes(&self, ended: impl Fn(&ScopeKey) -> bool) {
        lock(&self.state)
            .timed_takeover
            .entries
            .retain(|_, entry| !entry.worker_scope.as_ref().is_some_and(&ended));
    }

    pub(crate) fn has_live_timed_takeover_scope(
        &self,
        key: &ScopeKey,
        clock: &impl MonotonicClock,
    ) -> bool {
        let mut state = lock(&self.state);
        let now = clock.suspend_inclusive_now();
        let now_ms = self.agent_grants.now_ms();
        let entries = &mut state.timed_takeover.entries;
        entries.retain(|_, entry| entry.is_live(now, now_ms));
        entries
            .values()
            .any(|entry| entry.matches_worker_scope(Some(key)))
    }
}

fn worker_scope_ended(context: &ConsentContext, scope: Option<&ScopeKey>) -> bool {
    context
        .timed_worker_scopes
        .as_deref()
        .zip(scope)
        .is_some_and(|(scopes, scope)| scopes.timed_scope_ended(scope))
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
            holder: holder.clone(),
            pid: target.pid,
            bundle: target.bundle_identity.clone(),
            generation: target.process_generation_evidence.clone(),
        },
        live_session.clone(),
    ))
}
