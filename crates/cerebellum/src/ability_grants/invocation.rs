use std::{
    future,
    sync::{Arc, OnceLock},
};

use tokio::{
    sync::Notify,
    task::{JoinError, JoinHandle},
    time::Instant,
};

use crate::CancelHandle;

use super::{
    mail_limit::{self, AdmittedCall, Flight},
    publication::ProcessState,
    turn_on::AbilityVersion,
    AbilityGrants, AllowedReach, GrantRow, Pair, Stamp,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GuardRefusal {
    Ended(&'static str),
    Deadline,
    GrantChanged,
    StoreUnavailable,
    MailLimited,
    MailLimitUnknown { retryable: bool },
}

impl GuardRefusal {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Ended(code) => code,
            Self::Deadline => "ability_deadline",
            Self::GrantChanged => "ability_grant_required",
            Self::StoreUnavailable => "ability_grants_unavailable",
            Self::MailLimited => "ability_mail_limited",
            Self::MailLimitUnknown { .. } => "ability_mail_limit_unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommitRefused {
    Guard(GuardRefusal),
    OutOfReach,
}

impl CommitRefused {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Guard(reason) => reason.code(),
            Self::OutOfReach => super::OutOfReach.code(),
        }
    }
}

/// Authority bound to the row and stamp that covered the invocation, not to
/// whichever row happens to cover it at the next dispatch.
pub(crate) struct InvocationGuard {
    store: Arc<AbilityGrants>,
    pair: Pair,
    stamp: Stamp,
    granted_at_ms: u64,
    version: AbilityVersion,
    reach: AllowedReach,
    deadline: Option<Instant>,
    cancel: Option<CancelHandle>,
    ending: OnceLock<&'static str>,
    changed: Arc<Notify>,
    mail: Option<AdmittedCall>,
    /// Asked at a launch's last step, which can't wait for the store.
    #[cfg(any(windows, test))]
    ended_agents: crate::deleted_fonso::EndedAgents,
}

impl InvocationGuard {
    pub(crate) fn bind(
        store: &Arc<AbilityGrants>,
        row: &GrantRow,
        stamp: Stamp,
        version: AbilityVersion,
        deadline: Option<Instant>,
        cancel: Option<CancelHandle>,
    ) -> Result<Arc<Self>, GuardRefusal> {
        let reach = row
            .allowed_reach(&version.reach, version.acts)
            .ok_or(GuardRefusal::GrantChanged)?;
        let mut state = store.lock().map_err(|_| GuardRefusal::StoreUnavailable)?;
        let changed = Arc::new(Notify::new());
        let mail = if mail_limit::broad(&version.reach) {
            if state.ended(&row.agent_id) {
                return Err(GuardRefusal::GrantChanged);
            }
            let permit = state.mail.entry_permit(&row.agent_id)?;
            Some(state.mail.admit(permit, &changed)?)
        } else {
            None
        };
        let guard = Arc::new(Self {
            store: Arc::clone(store),
            pair: Pair::from(row),
            stamp,
            granted_at_ms: row.granted_at_ms,
            version,
            reach,
            deadline,
            cancel,
            ending: OnceLock::new(),
            changed,
            mail,
            #[cfg(any(windows, test))]
            ended_agents: state.ended_agents(),
        });
        state.invocations.retain(|_, signals| {
            signals.retain(|signal| signal.strong_count() != 0);
            !signals.is_empty()
        });
        state
            .invocations
            .entry(guard.pair.clone())
            .or_default()
            .push(Arc::downgrade(&guard.changed));
        Ok(guard)
    }

    pub(crate) fn reach(&self) -> &AllowedReach {
        &self.reach
    }

    #[allow(
        dead_code,
        reason = "the reply handoff will use the recorded Mail admission"
    )]
    pub(crate) fn mail_call(&self) -> Option<&AdmittedCall> {
        self.mail.as_ref()
    }

    pub(crate) fn agent_id(&self) -> &str {
        &self.pair.agent_id
    }

    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    pub(crate) fn ability(&self) -> &str {
        &self.pair.ability
    }

    pub(crate) fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// When the person saved the row this call runs under.
    pub(crate) fn granted_at_ms(&self) -> u64 {
        self.granted_at_ms
    }

    /// `Ok(())` is live. Check at the point of use, not at admission to a queue.
    pub(crate) fn check(&self) -> Result<(), GuardRefusal> {
        self.check_lifetime()?;
        self.check_grant()?;
        // A store read can wait for a writer. Do not spend that time past the
        // deadline or treat a call that ended during the read as live.
        self.check_lifetime()
    }

    fn check_lifetime(&self) -> Result<(), GuardRefusal> {
        if self.cancel.as_ref().is_some_and(CancelHandle::is_cancelled) {
            self.end("cancelled");
        }
        if let Some(&code) = self.ending.get() {
            return Err(GuardRefusal::Ended(code));
        }
        if self.deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(GuardRefusal::Deadline);
        }
        Ok(())
    }

    pub(crate) fn end(&self, code: &'static str) {
        if self.ending.set(code).is_ok() {
            self.changed.notify_waiters();
        }
    }

    #[cfg(all(test, app_commands_reviewed))]
    pub(crate) fn ending_for_test(&self) -> Option<&'static str> {
        self.ending.get().copied()
    }

    /// For a launch: the store's publication count, read before the full
    /// `check` so any grant publication after this read refuses the launch at
    /// `hold_final`. `None` if the count is poisoned.
    #[cfg(any(windows, test))]
    pub(crate) fn launch_publication(&self) -> Option<u64> {
        self.store.grants.publication()
    }

    /// The last admission step for a launch after `check` succeeded. The
    /// caller may hold a lock other threads wait on, so this never reads the
    /// grant store, never waits and never notifies. It refuses when a grant
    /// publication is in progress, has completed since `publication` was read
    /// or left the count poisoned, and when the invocation has ended, been
    /// cancelled or passed its deadline, and when its agent no longer exists.
    /// On success no publication can start until the returned value is dropped.
    #[cfg(any(windows, test))]
    pub(crate) fn hold_final(&self, publication: u64) -> Option<impl Sized + '_> {
        let held = self.store.grants.exclude_writers(publication)?;
        (self.lifetime_open() && !self.ended_agents.contains(&self.pair.agent_id)).then_some(held)
    }

    /// `check_lifetime` without recording or announcing a cancellation.
    #[cfg(any(windows, test))]
    fn lifetime_open(&self) -> bool {
        !self.cancel.as_ref().is_some_and(CancelHandle::is_cancelled)
            && self.ending.get().is_none()
            && self.deadline.is_none_or(|end| Instant::now() < end)
    }

    pub(crate) fn check_grant(&self) -> Result<(), GuardRefusal> {
        let mut state = self
            .store
            .lock()
            .map_err(|_| GuardRefusal::StoreUnavailable)?;
        self.check_grant_locked(&mut state)?;
        self.check_mail_locked(&state)
    }

    fn check_grant_locked(&self, state: &mut ProcessState) -> Result<(), GuardRefusal> {
        let rows = self
            .store
            .load_locked(state)
            .map_err(|_| GuardRefusal::StoreUnavailable)?;
        let current = self.store.tracked_snapshot_locked(state, &rows, &self.pair);
        if current.stamp != self.stamp
            || !current.row.is_some_and(|row| {
                row.allowed_reach(&self.version.reach, self.version.acts)
                    .as_ref()
                    == Some(&self.reach)
            })
        {
            return Err(GuardRefusal::GrantChanged);
        }
        Ok(())
    }

    fn check_mail_locked(&self, state: &ProcessState) -> Result<(), GuardRefusal> {
        if let Some(mail) = &self.mail {
            state.mail.check(&self.pair.agent_id, mail.permit())?;
        }
        Ok(())
    }

    /// Reserve one source question after its queue wait, before handing it to
    /// the reader. The returned hold lives with the dispatch, not the lock.
    pub(crate) fn reserve_source(&self) -> Result<Option<Flight>, GuardRefusal> {
        let Some(mail) = &self.mail else {
            self.check()?;
            return Ok(None);
        };
        self.check_lifetime()?;
        let mut state = self
            .store
            .lock()
            .map_err(|_| GuardRefusal::StoreUnavailable)?;
        self.check_grant_locked(&mut state)?;
        self.check_lifetime()?;
        state
            .mail
            .hold(&self.pair.agent_id, mail.permit())
            .map(Some)
    }

    /// Run a nonblocking issue step against a grant already checked by
    /// `check_grant`. Mutations under the process lock advance the stamp, so
    /// an unchanged stamp still identifies the row and reach we checked. The
    /// agent can have been deleted since, before its row is removed.
    ///
    /// Another call may hold the store at this moment, only to read it, so this
    /// blocks the thread for up to `wait`. The caller must hold nothing that a
    /// holder of the store can wait for, such as the first drain or the list of
    /// Mail handoffs.
    #[cfg_attr(
        not(mail_command_worker),
        allow(dead_code, reason = "this build has no native Mail command adapter")
    )]
    pub(crate) fn with_checked_grant<T>(
        &self,
        wait: std::time::Duration,
        issue: impl FnOnce(&str) -> T,
    ) -> Result<T, GuardRefusal> {
        let state = self
            .store
            .grants
            .lock_within(wait)
            .ok_or(GuardRefusal::StoreUnavailable)?;
        if state.stamp(&self.pair) != self.stamp || !state.row_counts(&self.pair) {
            return Err(GuardRefusal::GrantChanged);
        }
        self.check_mail_locked(&state)?;
        Ok(issue(&self.pair.agent_id))
    }

    pub(crate) fn check_origin(&self, origin: Option<&str>) -> Result<(), CommitRefused> {
        self.check().map_err(CommitRefused::Guard)?;
        self.reach
            .sites()
            .ok()
            .zip(origin)
            .filter(|(sites, origin)| sites.iter().any(|site| site == origin))
            .map(|_| ())
            .ok_or(CommitRefused::OutOfReach)
    }
}

impl AbilityGrants {
    /// Run a nonblocking `step` with whether the pair's permission is still the
    /// one `stamp` was read with. Every mutation advances the stamp under the
    /// process lock, so none can complete while `step` runs. An unreadable
    /// store counts as a permission that ended.
    pub(crate) fn with_current_stamp<T>(
        &self,
        agent_id: &str,
        ability: &str,
        stamp: Stamp,
        step: impl FnOnce(bool) -> T,
    ) -> T {
        let state = self.lock();
        let pair = Pair::new(agent_id, ability);
        let live = state
            .as_ref()
            .is_ok_and(|state| state.stamp(&pair) == stamp && state.row_counts(&pair));
        step(live)
    }
}

#[cfg(test)]
impl AbilityGrants {
    /// Lets a test read-lock the store, as an ordinary reader does, while a
    /// launch makes its final check.
    pub(crate) fn hold_process_for_test(&self) -> impl Sized + '_ {
        self.lock().unwrap()
    }

    /// Told when a Save or Send next has to wait for the store.
    #[cfg(mail_reviewed)]
    pub(crate) fn tell_next_wait_for_test(&self) -> std::sync::mpsc::Receiver<()> {
        let (waits, told) = std::sync::mpsc::channel();
        self.grants.tell_next_wait(waits);
        told
    }

    /// The next publication signals `started` once it holds the publication
    /// count, then waits until `release` is dropped.
    pub(crate) fn pause_next_publication_for_test(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (started, in_publication) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        self.grants.pause_next_publication(started, released);
        (in_publication, release)
    }
}

#[allow(
    dead_code,
    reason = "the packaged bridge owns seam task and reply slot delivery"
)]
impl InvocationGuard {
    /// Consult before returning a sandbox result. The sandbox can finish
    /// before the async handler processes a revoke.
    pub(crate) fn grant_loss_code(&self) -> Option<&'static str> {
        match self.ending.get().copied() {
            code @ Some("ability_grant_required" | "ability_grants_unavailable") => code,
            _ => self.check_grant().err().map(GuardRefusal::code),
        }
    }

    /// Keep ownership of the action task with the caller so an aborted slot
    /// does not drop the action or its cleanup. On `None` the slot was aborted;
    /// the task is still available for the caller's in-flight wait.
    pub(crate) async fn await_or_abort<S, T>(
        &self,
        slot: S,
        plane: &mut JoinHandle<T>,
        abort: impl FnOnce(S, &'static str),
    ) -> Option<(S, Result<T, JoinError>)> {
        tokio::select! {
            biased;
            reason = self.wait_for_refusal() => {
                self.end(reason.code());
                let code = self.ending.get().copied().unwrap_or_else(|| reason.code());
                abort(slot, code);
                None
            }
            result = plane => Some((slot, result)),
        }
    }

    pub(crate) async fn wait_for_refusal(&self) -> GuardRefusal {
        let cancel = async {
            match &self.cancel {
                Some(cancel) => cancel.cancelled().await,
                None => future::pending().await,
            }
        };
        let deadline = async {
            match self.deadline {
                Some(end) => tokio::time::sleep_until(end).await,
                None => future::pending().await,
            }
        };
        tokio::pin!(cancel, deadline);
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Err(reason) = self.check() {
                return reason;
            }
            tokio::select! {
                _ = &mut cancel => {},
                _ = &mut deadline => {},
                _ = changed => {},
            }
        }
    }

    pub(crate) fn for_app<T: Eq>(self: &Arc<Self>, expected: T) -> AppCall<T> {
        AppCall {
            invocation: Arc::clone(self),
            expected,
        }
    }
}

/// A desktop call keeps its resolved identity while waiting for consent or
/// for another desktop action to finish. A name match is not enough.
#[derive(Clone)]
pub(crate) struct AppCall<T> {
    invocation: Arc<InvocationGuard>,
    expected: T,
}

impl<T: Eq> AppCall<T> {
    pub(crate) fn expected(&self) -> &T {
        &self.expected
    }

    pub(crate) fn check(&self, observed: Option<&T>) -> Result<(), CommitRefused> {
        self.invocation.check().map_err(CommitRefused::Guard)?;
        if observed != Some(&self.expected) {
            return Err(CommitRefused::OutOfReach);
        }
        Ok(())
    }
}
