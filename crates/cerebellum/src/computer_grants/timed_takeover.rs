//! Continuations of an explicitly approved takeover, not configuration grants.

use super::*;
use crate::agent_grants::GrantHolder;
use crate::cingulate_client::answer_time::{self, Applying, THIRTY_MINUTES_MS};
use crate::cingulate_client::live_call::SessionKey;
use crate::consent_card::{Fact, Said, Scope, Target, TargetKind};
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

#[derive(Clone, Debug)]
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
        let reading = grants.takeover_reading(clock.suspend_inclusive_now());
        if !entry.is_live(&self.key, &reading) {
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

/// The app that a timed takeover card asks about: its cleaned name, and its
/// code for the publisher and app facts.
pub(crate) struct TimedApp {
    pub(crate) name: String,
    pub(crate) code: Arc<dyn AppCode>,
}

#[cfg(test)]
impl From<&str> for TimedApp {
    fn from(name: &str) -> Self {
        Self {
            name: name.into(),
            code: Arc::new(SignedByFixtureTeam),
        }
    }
}

pub(super) struct Question {
    key: ApprovalKey,
    id: String,
    conversation: String,
    scope: SessionKey,
    app: TimedApp,
    previous_granted_at_ms: Option<u64>,
}

impl Question {
    /// A question about an app that nobody asked, for tests of its card.
    #[cfg(test)]
    pub(super) fn sample(app: &str, bundle: &str) -> Self {
        Self {
            key: ApprovalKey {
                holder: GrantHolder::Head {
                    agent_id: "agent-cedar".into(),
                },
                pid: 7,
                bundle: bundle.into(),
                generation: "1".into(),
            },
            id: "takeover_sample".into(),
            conversation: "conversation".into(),
            scope: SessionKey {
                owner: "owner".into(),
                scope_ref: "scope".into(),
                scope_epoch: 1,
            },
            app: app.into(),
            previous_granted_at_ms: None,
        }
    }

    pub(super) fn approval(&self) -> Box<Approval> {
        Approval::new(&self.key, &self.id)
    }

    /// Record before filing this question's card that Approvals decides on its
    /// device check.
    pub(super) fn leave_device_check_to_approvals(&self, state: &mut GrantState) {
        if let Some(entry) = state
            .timed_takeover
            .entries
            .get_mut(&self.key)
            .filter(|entry| entry.id == self.id)
        {
            entry.own_device_check = None;
        }
    }

    /// Let the answer to this card start the approval even though no call waits
    /// for it: a program's call has already ended with its pending reply when the
    /// person answers, and the program repeats it afterwards.
    pub(super) fn keep_late_answer(&self, state: &mut GrantState, card: &str) {
        if let Some(entry) = state
            .timed_takeover
            .entries
            .get_mut(&self.key)
            .filter(|entry| entry.id == self.id)
        {
            entry.program_card = Some(card.to_owned());
        }
    }

    pub(super) fn subject(&self) -> Subject {
        Subject::TimedTakeover {
            id: self.id.clone(),
            scope: self.scope.clone(),
            conversation_key: self.conversation.clone(),
        }
    }

    pub(super) fn card_fields(&self) -> (Said, Said, Target, Scope) {
        (
            Said::no_phrase_yet(format!(
                "Allow mouse control in {} for 30 minutes",
                self.app()
            )),
            Said::no_phrase_yet(format!(
                "Allow use of your mouse in {} for 30 minutes?",
                self.app()
            )),
            Target {
                kind: TargetKind::App,
                label: Said::as_written(self.app()),
            },
            Scope::new()
                .with("app", self.key.bundle.as_str())
                .with("takeover", "mouse")
                .with("duration_ms", THIRTY_MINUTES_MS),
        )
    }

    pub(super) fn disclosure(&self) -> Said {
        // Cingulate displays the requester separately from these card facts.
        Said::no_phrase_yet(format!(
            "This covers the use of your mouse in {app} for the next 30 minutes. {app} may come to the front during that time.",
            app = self.app(),
        ))
    }

    pub(super) fn provenance(&self) -> [Fact; 2] {
        self.app.code.provenance().facts(&self.key.bundle)
    }

    pub(super) fn app(&self) -> &str {
        &self.app.name
    }
}

struct Entry {
    id: String,
    expires: MonoInstant,
    wall_window: Option<WallWindow>,
    /// Whether our own setting asked for the device check on this approval's
    /// card, or `None` once a card was filed for which Approvals decides.
    own_device_check: Option<bool>,
    worker_scope: Option<ScopeKey>,
    /// The card that a program of the Fonso's chat asked with, if one did.
    program_card: Option<String>,
}

/// The 30 minutes of one answer, on both clocks.
struct Window {
    wall: WallWindow,
    left_ms: u64,
}

impl Window {
    /// From the answer, on each clock, like a saved yes for 30 minutes. `None`
    /// when they have passed or can't be measured.
    fn of_answer(answered: Option<Applying>, at: &Reading<'_>) -> Option<Self> {
        answer_time::applying_again(answered, || {
            let uptime_ms = at.now.as_nanos() / 1_000_000;
            let (granted_at_ms, expires_at_ms) = answer_time::thirty_minute_window(at.now_ms)?;
            Some(Self {
                wall: WallWindow {
                    granted_at_ms,
                    expires_at_ms,
                },
                left_ms: answer_time::thirty_minutes_left(uptime_ms)?,
            })
        })
    }
}

struct WallWindow {
    granted_at_ms: u64,
    expires_at_ms: u64,
}

/// What decides at one moment whether an approval still counts.
struct Reading<'a> {
    now: MonoInstant,
    now_ms: u64,
    /// Knows which agents no longer exist.
    agents: &'a crate::agent_grants::AgentGrants,
}

impl Entry {
    fn is_live(&self, key: &ApprovalKey, at: &Reading<'_>) -> bool {
        // The monotonic deadline counts sleep even if the wall clock moves
        // back. The displayed wall window can also end the approval sooner.
        self.expires > at.now
            && self.wall_window.as_ref().is_none_or(|window| {
                (window.granted_at_ms..window.expires_at_ms).contains(&at.now_ms)
            })
            && !at.agents.has_ended(key.holder.agent_id())
    }

    /// Whether our own setting still lets this approval or open question
    /// count. Switching the setting on must not leave a permission that was
    /// given without the check. When Approvals decides, our setting says
    /// nothing about the check, so changing it must not end an approval that
    /// was valid when it was given.
    fn satisfies_device_check(&self, setting: bool) -> bool {
        self.own_device_check
            .is_none_or(|checked| checked || !setting)
    }

    fn start(&mut self, window: Window, now: MonoInstant) {
        self.expires = now.saturating_add(Duration::from_millis(window.left_ms));
        self.wall_window = Some(window.wall);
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
        at: &Reading<'_>,
        device_check: bool,
        worker_scope: Option<&ScopeKey>,
    ) -> Option<&Entry> {
        if at.agents.has_ended(key.holder.agent_id()) {
            return None;
        }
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
            entry.is_live(old, at)
                && !(old.holder == key.holder
                    && entry
                        .worker_scope
                        .as_ref()
                        .zip(worker_scope)
                        .is_some_and(|(recorded, current)| recorded.precedes(current)))
                && (old.pid != key.pid
                    || (old.bundle == key.bundle && old.generation == key.generation))
                && (*old != key
                    || (entry.satisfies_device_check(device_check)
                        && entry.matches_worker_scope(worker_scope)))
        });
        Some(match self.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut nonce = [0; 16];
                getrandom::getrandom(&mut nonce).ok()?;
                entry.insert(Entry {
                    id: format!("takeover_{:032x}", u128::from_be_bytes(nonce)),
                    expires: at.now.saturating_add(TAKEOVER_QUESTION_DEADLINE),
                    wall_window: None,
                    own_device_check: Some(device_check),
                    worker_scope: worker_scope.cloned(),
                    program_card: None,
                })
            }
        })
    }
}

impl ComputerGrants {
    fn takeover_reading(&self, now: MonoInstant) -> Reading<'_> {
        Reading {
            now,
            now_ms: self.agent_grants.now_ms(),
            agents: &self.agent_grants,
        }
    }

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
        app: TimedApp,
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
                        &self.takeover_reading(clock.suspend_inclusive_now()),
                        context.approvals.device_check,
                        worker_scope,
                    )
                })
                .flatten();
            if let Some(entry) = entry {
                if entry.wall_window.is_some() && self.agent_grants.revoke_drain.ready() {
                    let timed = Some(Approval::new(&key, &entry.id));
                    let program_card = entry.program_card.clone();
                    drop(state);
                    // Approvals still waits to hear what became of the answer to
                    // a program's card, because no call waited for that answer.
                    if let (Some(card), Some(carrier), Some(terminal)) = (
                        program_card,
                        &context.carrier,
                        crate::TerminalArbiter::current(),
                    ) {
                        terminal.track_consent(carrier.desk(), &card);
                    }
                    return Ok(TakeoverDispatch {
                        admission: GrantAdmission::default(),
                        token: OnceDispatchToken::admitted_by_takeover_grant(action),
                        timed,
                    });
                }
                question = Some(Question {
                    key,
                    id: entry.id.clone(),
                    scope,
                    conversation: context.caller.conversation_key.clone(),
                    app,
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
            self.remember_timed_takeover(
                question,
                context,
                cancel,
                dispatch
                    .admission
                    .once
                    .as_ref()
                    .and_then(once::OnceUse::answered),
                clock.suspend_inclusive_now(),
            )?;
        }
        Ok(dispatch)
    }

    fn remember_timed_takeover(
        &self,
        question: &Question,
        context: &ConsentContext,
        cancel: &CancelHandle,
        answered: Option<Applying>,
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
        let reading = self.takeover_reading(now);
        let Some(window) = Window::of_answer(answered, &reading) else {
            return Err(ConsentRefusal::Unavailable {
                reason: "grant_not_recorded",
                remedy: ANSWER_NOT_SAVED,
            });
        };
        let entries = &mut state.timed_takeover.entries;
        let Some(entry) = entries.get_mut(&question.key) else {
            return Err(ConsentRefusal::GrantedNotExecuted);
        };
        if !entry.is_live(&question.key, &reading) {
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
            entry.start(window, now);
        }
        Ok(())
    }

    /// Start the approval that a program's card asked for. Whichever call of the
    /// session applies the answer does this, because the program's own call has
    /// ended. The answer to a card that only the chat asked with allows the call
    /// that waits for it, so it starts nothing here.
    pub(super) fn keep_program_takeover(&self, open: &AnsweredQuestion) {
        let Subject::TimedTakeover { id, .. } = &open.subject else {
            return;
        };
        let Some(now) = self.agent_grants.elapsed_now() else {
            return;
        };
        let mut state = lock(&self.state);
        let reading = self.takeover_reading(now);
        // Removing the approval, ending its agent or switching the setting off
        // takes the entry away, so an answer that comes later finds none.
        let entry = state
            .timed_takeover
            .entries
            .iter_mut()
            .find(|(key, entry)| {
                entry.id == *id
                    && entry.program_card.as_ref() == Some(&open.card_ref)
                    && entry.wall_window.is_none()
                    && entry.is_live(key, &reading)
            });
        if let (Some((_, entry)), Some(window)) =
            (entry, Window::of_answer(answer_time::current(), &reading))
        {
            entry.start(window, now);
        }
    }

    /// Whether the answer to this card started an approval for a program.
    pub(super) fn keeps_program_takeover(&self, card: &str) -> bool {
        lock(&self.state)
            .timed_takeover
            .entries
            .values()
            .any(|entry| entry.program_card.as_deref() == Some(card) && entry.wall_window.is_some())
    }

    pub(crate) fn timed_takeover_rows(
        &self,
        agent: Option<&str>,
        now: MonoInstant,
        target_ended: impl Fn(&ProcessGrant) -> bool,
    ) -> Vec<TimedTakeoverRow> {
        let rows: Vec<_> = {
            let mut state = lock(&self.state);
            let reading = self.takeover_reading(now);
            state
                .timed_takeover
                .entries
                .retain(|key, entry| entry.is_live(key, &reading));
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
    ) -> crate::permissions::RevokeOutcome {
        use crate::permissions::RevokeOutcome;
        let mut state = lock(&self.state);
        let reading = self.takeover_reading(now);
        state
            .timed_takeover
            .entries
            .retain(|key, entry| entry.is_live(key, &reading));
        // A first card names an entry even before an approval can be listed.
        if !state
            .timed_takeover
            .entries
            .values()
            .any(|entry| entry.id == id)
        {
            return RevokeOutcome::NotFound;
        }
        state
            .timed_takeover
            .entries
            .retain(|_, entry| entry.id != id);
        RevokeOutcome::Revoked
    }

    pub(crate) fn revoke_timed_takeover_for_agent(&self, agent: &str) {
        lock(&self.state)
            .timed_takeover
            .entries
            .retain(|key, _| key.holder.agent_id() != agent);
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
        let reading = self.takeover_reading(clock.suspend_inclusive_now());
        let entries = &mut state.timed_takeover.entries;
        entries.retain(|key, entry| entry.is_live(key, &reading));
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
    if context.unattended || context.agent_run || cancel.is_cancelled() || *context.drain.borrow() {
        return None;
    }
    target.validate().ok()?;
    let holder = context.caller.holder.as_ref()?;
    // A program has a scope of its own. Only one that runs for the Fonso's own
    // chat stands in for that chat here, and it is held to the chat's scope.
    let scope = if crate::codemode::active() {
        context.program_chat.as_ref()?
    } else {
        context.caller.scope.as_ref()?
    };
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
