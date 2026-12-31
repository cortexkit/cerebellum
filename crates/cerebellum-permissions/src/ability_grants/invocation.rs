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
    mail_limit::{self, AdmittedCall, Flight, ReadProof},
    publication::ProcessState,
    turn_on::AbilityVersion,
    AbilityGrants, AllowedReach, GrantRow, Pair, Stamp,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuardRefusal {
    Ended(&'static str),
    Deadline,
    GrantChanged,
    StoreUnavailable,
    MailLimited,
    MailLimitUnknown { retryable: bool },
}

impl GuardRefusal {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Ended(code) => code,
            Self::Deadline => "ability_deadline",
            Self::GrantChanged => "ability_grant_required",
            Self::StoreUnavailable => "ability_grants_unavailable",
            Self::MailLimited => "ability_mail_limited",
            Self::MailLimitUnknown { .. } => "ability_mail_limit_unknown",
        }
    }

    pub fn is_mail_code(code: &str) -> bool {
        code == Self::MailLimited.code()
            || code == (Self::MailLimitUnknown { retryable: false }).code()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommitRefused {
    Guard(GuardRefusal),
    OutOfReach,
}

impl CommitRefused {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Guard(reason) => reason.code(),
            Self::OutOfReach => super::OutOfReach.code(),
        }
    }
}

/// Authority bound to the row and stamp that covered the invocation, not to
/// whichever row happens to cover it at the next dispatch.
pub struct InvocationGuard {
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
    mail: Option<std::sync::Mutex<Option<Arc<AdmittedCall>>>>,
    mail_refresh: tokio::sync::Mutex<()>,
    /// Asked at a launch's last step, which can't wait for the store.
    #[cfg(any(windows, test, permission_fixtures))]
    ended_agents: crate::deleted_fonso::EndedAgents,
}

impl InvocationGuard {
    /// Bind without reading the registry. A Mail reach requires a fixture permit.
    pub fn bind(
        store: &Arc<AbilityGrants>,
        row: &GrantRow,
        stamp: Stamp,
        version: AbilityVersion,
        deadline: Option<Instant>,
        cancel: Option<CancelHandle>,
    ) -> Result<Arc<Self>, GuardRefusal> {
        let mail = if mail_limit::broad(&version.reach) {
            let mut state = store.lock().map_err(|_| GuardRefusal::StoreUnavailable)?;
            let permit = state.mail.entry_permit(&row.agent_id)?;
            Some(Arc::new(
                state.mail.admit(permit, &Arc::new(Notify::new()))?,
            ))
        } else {
            None
        };
        Self::bind_admitted(store, row, stamp, version, deadline, cancel, mail)
    }

    pub async fn bind_call(
        store: &Arc<AbilityGrants>,
        row: &GrantRow,
        stamp: Stamp,
        version: AbilityVersion,
        deadline: Option<Instant>,
        cancel: Option<CancelHandle>,
        mail: Option<Arc<AdmittedCall>>,
    ) -> Result<Arc<Self>, GuardRefusal> {
        if mail.is_none() {
            return Self::bind_admitted(store, row, stamp, version, deadline, cancel, None);
        }
        let store = Arc::clone(store);
        let row = row.clone();
        tokio::task::spawn_blocking(move || {
            Self::bind_admitted(&store, &row, stamp, version, deadline, cancel, mail)
        })
        .await
        .map_err(|_| GuardRefusal::StoreUnavailable)?
    }

    fn bind_admitted(
        store: &Arc<AbilityGrants>,
        row: &GrantRow,
        stamp: Stamp,
        version: AbilityVersion,
        deadline: Option<Instant>,
        cancel: Option<CancelHandle>,
        mail: Option<Arc<AdmittedCall>>,
    ) -> Result<Arc<Self>, GuardRefusal> {
        let reach = row
            .allowed_reach(&version.reach, version.acts)
            .ok_or(GuardRefusal::GrantChanged)?;
        let mut state = match &mail {
            Some(mail) => store
                .grants
                .lock_within(mail_limit::left(mail.cutoff))
                .ok_or_else(|| store.mail_refusal(mail.owner()))?,
            None => store.lock().map_err(|_| GuardRefusal::StoreUnavailable)?,
        };
        if mail_limit::broad(&version.reach) != mail.is_some() {
            return Err(state.mail.refusal(&row.agent_id));
        }
        if let Some(mail) = &mail {
            if mail.owner() != row.agent_id || state.ended(&row.agent_id) {
                return Err(GuardRefusal::GrantChanged);
            }
            state.mail.still_same_call(mail.permit())?;
        }
        let changed = mail
            .as_ref()
            .map_or_else(|| Arc::new(Notify::new()), |mail| Arc::clone(&mail.changed));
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
            mail: mail.map(|mail| std::sync::Mutex::new(Some(mail))),
            mail_refresh: tokio::sync::Mutex::new(()),
            #[cfg(any(windows, test, permission_fixtures))]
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

    pub fn reach(&self) -> &AllowedReach {
        &self.reach
    }

    pub fn mail_call(&self) -> Option<Arc<AdmittedCall>> {
        self.active_mail().ok().flatten()
    }

    fn active_mail(&self) -> Result<Option<Arc<AdmittedCall>>, GuardRefusal> {
        self.mail
            .as_ref()
            .map(|slot| {
                slot.lock()
                    .unwrap()
                    .clone()
                    .ok_or(GuardRefusal::Ended("withdrawn"))
            })
            .transpose()
    }

    fn release_admission(&self) {
        if let Some(slot) = &self.mail {
            slot.lock().unwrap().take();
        }
    }

    pub fn command_mail_lifetime(self: &Arc<Self>, keyed: bool) -> Option<CommandMailLifetime> {
        Some(CommandMailLifetime {
            mail: self.mail_call()?.recorded(),
            guard: Arc::downgrade(self),
            keyed,
        })
    }

    pub fn agent_id(&self) -> &str {
        &self.pair.agent_id
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), any_app_commands_reviewed)
    ))]
    pub fn ability(&self) -> &str {
        &self.pair.ability
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// When the person saved the row this call runs under.
    pub fn granted_at_ms(&self) -> u64 {
        self.granted_at_ms
    }

    /// `Ok(())` is live. Check at the point of use, not at admission to a queue.
    pub fn check(&self) -> Result<(), GuardRefusal> {
        self.check_lifetime()?;
        self.check_grant()?;
        // A store read can wait for a writer. Do not spend that time past the
        // deadline or treat a call that ended during the read as live.
        self.check_lifetime()
    }

    pub fn check_lifetime(&self) -> Result<(), GuardRefusal> {
        self.active_mail()?;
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

    pub fn end(&self, code: &'static str) {
        if self.ending.set(code).is_ok() {
            self.changed.notify_waiters();
        }
    }

    #[cfg(all(any(test, permission_fixtures), app_commands_reviewed))]
    pub fn ending_for_test(&self) -> Option<&'static str> {
        self.ending.get().copied()
    }

    /// For a launch: the store's publication count, read before the full
    /// `check` so any grant publication after this read refuses the launch at
    /// `hold_final`. `None` if the count is poisoned.
    #[cfg(any(windows, test, permission_fixtures))]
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
    #[cfg(any(windows, test, permission_fixtures))]
    pub(crate) fn hold_final(&self, publication: u64) -> Option<impl Sized + '_> {
        let held = self.store.grants.exclude_writers(publication)?;
        (self.lifetime_open() && !self.ended_agents.contains(&self.pair.agent_id)).then_some(held)
    }

    /// `check_lifetime` without recording or announcing a cancellation.
    #[cfg(any(windows, test, permission_fixtures))]
    fn lifetime_open(&self) -> bool {
        !self.cancel.as_ref().is_some_and(CancelHandle::is_cancelled)
            && self.ending.get().is_none()
            && self.deadline.is_none_or(|end| Instant::now() < end)
    }

    pub fn check_grant(&self) -> Result<(), GuardRefusal> {
        let mut state = self
            .store
            .lock()
            .map_err(|_| GuardRefusal::StoreUnavailable)?;
        self.check_grant_locked(&mut state)?;
        self.check_mail_locked(&state)
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub fn check_ordinary_grant(&self) -> Result<(), GuardRefusal> {
        let mut state = self
            .store
            .lock()
            .map_err(|_| GuardRefusal::StoreUnavailable)?;
        self.check_grant_locked(&mut state)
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
        if let Some(mail) = self.active_mail()? {
            mail.check(&state.mail)?;
        }
        Ok(())
    }

    /// Reserve one source question after its queue wait, before handing it to
    /// the reader. The returned hold lives with the dispatch, not the lock.
    pub fn reserve_source(&self) -> Result<Option<Flight>, GuardRefusal> {
        let Some(mail) = self.active_mail()? else {
            self.check()?;
            return Ok(None);
        };
        self.check_lifetime()?;
        let Some(mut state) = self.store.grants.lock_within(mail_limit::left(mail.cutoff)) else {
            return Err(self.store.mail_refusal(mail.owner()));
        };
        self.check_grant_locked(&mut state)?;
        self.check_lifetime()?;
        mail.hold(&state.mail).map(Some)
    }

    pub async fn check_read(self: &Arc<Self>) -> Result<(), GuardRefusal> {
        self.read_step(false, None, false, false).await.map(drop)
    }

    pub async fn reserve_read(
        self: &Arc<Self>,
        question_end: Option<Instant>,
    ) -> Result<Option<Flight>, GuardRefusal> {
        self.read_step(true, question_end, false, false).await
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub async fn prepare_mail_command(
        self: &Arc<Self>,
        cutoff: Instant,
        fresh: bool,
        marked: bool,
    ) -> Result<(), GuardRefusal> {
        tokio::time::timeout_at(cutoff, self.read_step(false, Some(cutoff), fresh, marked))
            .await
            .map_err(|_| self.mail_command_timeout())?
            .map(drop)
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub fn mail_command_timeout(&self) -> GuardRefusal {
        if self.store.grants.process_unreadable() {
            return GuardRefusal::StoreUnavailable;
        }
        match self.active_mail() {
            Ok(Some(mail)) => self.store.mail_refusal(mail.owner()),
            Ok(None) => GuardRefusal::Deadline,
            Err(reason) => reason,
        }
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub fn command_native_returned(&self, reservation: mail_limit::CommandReservation) {
        if let Some(mail) = self.mail_call() {
            mail.recorded().command_native_returned(reservation);
        }
    }

    /// A restart can proceed for another owner. End this wait if authority
    /// cannot recover for the call, but check for a changed watch marker at
    /// the last question before Quit.
    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub async fn wait_for_mail_end(self: &Arc<Self>, cutoff: Instant) -> GuardRefusal {
        let mail = match self.active_mail() {
            Ok(Some(mail)) => mail,
            Ok(None) => return future::pending().await,
            Err(reason) => return reason,
        };
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let guard = Arc::clone(self);
            let check = tokio::task::spawn_blocking(move || {
                let mail = guard.active_mail()?.expect("Mail restart");
                let state = guard
                    .store
                    .grants
                    .lock_within(mail_limit::left(cutoff))
                    .ok_or_else(|| guard.store.mail_refusal(mail.owner()))?;
                state.mail.still_same_call(mail.permit())
            });
            match tokio::time::timeout_at(cutoff, check).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(reason))) => return reason,
                Ok(Err(_)) => return GuardRefusal::StoreUnavailable,
                Err(_) => return self.store.mail_refusal(mail.owner()),
            }
            changed.await;
        }
    }

    async fn read_step(
        self: &Arc<Self>,
        reserve: bool,
        question_end: Option<Instant>,
        mut fresh: bool,
        marked: bool,
    ) -> Result<Option<Flight>, GuardRefusal> {
        let Some(mail) = self.active_mail()? else {
            self.check()?;
            return Ok(None);
        };
        let cutoff = question_end.map_or(mail.cutoff, |end| end.min(mail.cutoff));
        // The question and its cancellation observer can both notice that the
        // registry invalidated the answer. Only one of them refreshes it.
        let _refresh = match self.mail_refresh.try_lock() {
            Ok(lock) => lock,
            Err(_) => tokio::time::timeout_at(cutoff, self.mail_refresh.lock())
                .await
                .map_err(|_| self.store.mail_refusal(mail.owner()))?,
        };
        loop {
            let guard = Arc::clone(self);
            let (proof, flight) = tokio::task::spawn_blocking(move || {
                if !marked {
                    guard.check_lifetime()?;
                }
                let mail = guard.active_mail()?.expect("Mail read");
                let Some(mut state) = guard.store.grants.lock_within(mail_limit::left(cutoff))
                else {
                    if guard.store.grants.process_unreadable() {
                        return Err(GuardRefusal::StoreUnavailable);
                    }
                    return Err(guard.store.mail_refusal(mail.owner()));
                };
                guard.check_grant_locked(&mut state)?;
                if !marked {
                    guard.check_lifetime()?;
                }
                let proof = mail.proof(&state.mail)?;
                if reserve && matches!(proof, ReadProof::Current) {
                    match mail.hold(&state.mail) {
                        Ok(flight) => Ok((proof, Some(flight))),
                        Err(reason) => match mail.proof(&state.mail)? {
                            ReadProof::Current => Err(reason),
                            refresh => Ok((refresh, None)),
                        },
                    }
                } else {
                    Ok((proof, None))
                }
            })
            .await
            .map_err(|_| GuardRefusal::StoreUnavailable)??;
            if matches!(proof, ReadProof::Current) && !fresh {
                return Ok(flight);
            }
            let owner = mail.owner();
            if Instant::now() >= cutoff {
                return Err(self.store.mail_refusal(owner));
            }
            if fresh || matches!(proof, ReadProof::RefreshWatch) {
                fresh = false;
                mail.advance(self.store.fresh_mail_answer(owner, cutoff).await?);
                continue;
            }
            match proof {
                ReadProof::Current => unreachable!(),
                ReadProof::RefreshWatch => unreachable!(),
                ReadProof::RefreshFiles => {
                    mail.advance_files(self.store.refresh_read_proof(owner, cutoff).await?);
                }
            }
        }
    }

    #[cfg(any(
        mail_command_worker,
        test,
        all(permission_fixtures, any_app_commands_reviewed)
    ))]
    pub fn with_checked_grant<T>(
        &self,
        wait: std::time::Duration,
        issue: impl FnOnce(&str) -> T,
    ) -> Result<T, GuardRefusal> {
        self.with_checked_state(wait, |_| issue(&self.pair.agent_id))
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub fn with_checked_issue<T>(
        &self,
        wait: std::time::Duration,
        issue: impl FnOnce(&str, GrantIssue<'_>) -> T,
    ) -> Result<T, GuardRefusal> {
        self.with_checked_state(wait, |state| {
            Ok(issue(
                &self.pair.agent_id,
                GrantIssue {
                    mail: self.active_mail()?,
                    state,
                },
            ))
        })?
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
    #[cfg(any(
        mail_command_worker,
        test,
        all(permission_fixtures, any_app_commands_reviewed)
    ))]
    fn with_checked_state<T>(
        &self,
        wait: std::time::Duration,
        issue: impl FnOnce(&ProcessState) -> T,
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
        Ok(issue(&state))
    }

    pub fn check_origin(&self, origin: Option<&str>) -> Result<(), CommitRefused> {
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

#[cfg(any(
    mail_command_worker,
    all(any(test, permission_fixtures), mail_reviewed)
))]
pub struct GrantIssue<'a> {
    mail: Option<Arc<AdmittedCall>>,
    state: &'a ProcessState,
}

/// Held by the handler until a command context takes it over. The context
/// lives with its last native worker, even if the caller got an early reply.
pub struct CommandMailLifetime {
    mail: mail_limit::RecordedMail,
    guard: std::sync::Weak<InvocationGuard>,
    keyed: bool,
}

impl Drop for CommandMailLifetime {
    fn drop(&mut self) {
        let guard = self.guard.clone();
        self.mail.command_worker_returned(
            self.keyed,
            Box::new(move || {
                if let Some(guard) = guard.upgrade() {
                    guard.release_admission();
                }
            }),
        );
    }
}

#[cfg(any(
    mail_command_worker,
    all(any(test, permission_fixtures), mail_reviewed)
))]
impl GrantIssue<'_> {
    pub fn reserve(
        self,
        final_event: bool,
    ) -> Result<Option<mail_limit::CommandReservation>, GuardRefusal> {
        self.mail
            .map(|mail| mail.reserve_command(&self.state.mail, final_event))
            .transpose()
    }
}

impl AbilityGrants {
    /// Run a nonblocking `step` with whether the pair's permission is still the
    /// one `stamp` was read with. Every mutation advances the stamp under the
    /// process lock, so none can complete while `step` runs. An unreadable
    /// store counts as a permission that ended.
    pub fn with_current_stamp<T>(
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

#[cfg(any(test, permission_fixtures))]
impl AbilityGrants {
    /// Lets a test read-lock the store, as an ordinary reader does, while a
    /// launch makes its final check.
    pub fn hold_process_for_test(&self) -> impl Sized + '_ {
        self.lock().unwrap()
    }

    /// Told when a Save or Send next has to wait for the store.
    #[cfg(mail_reviewed)]
    pub fn tell_next_wait_for_test(&self) -> std::sync::mpsc::Receiver<()> {
        let (waits, told) = std::sync::mpsc::channel();
        self.grants.tell_next_wait(waits);
        told
    }

    /// The next publication signals `started` once it holds the publication
    /// count, then waits until `release` is dropped.
    pub fn pause_next_publication_for_test(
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
    pub fn grant_loss(&self) -> Option<GuardRefusal> {
        match self.ending.get().copied() {
            Some("ability_grant_required") => Some(GuardRefusal::GrantChanged),
            Some("ability_grants_unavailable") => Some(GuardRefusal::StoreUnavailable),
            _ => self.check_grant().err(),
        }
    }

    pub fn grant_loss_code(&self) -> Option<&'static str> {
        self.grant_loss().map(GuardRefusal::code)
    }

    /// Keep ownership of the action task with the caller so an aborted slot
    /// does not drop the action or its cleanup. On `None` the slot was aborted;
    /// the task is still available for the caller's in-flight wait.
    pub async fn await_or_abort<S, T>(
        self: &Arc<Self>,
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

    pub async fn wait_for_refusal(self: &Arc<Self>) -> GuardRefusal {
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
            if let Err(reason) = self.check_read().await {
                return reason;
            }
            tokio::select! {
                _ = &mut cancel => {},
                _ = &mut deadline => {},
                _ = changed => {},
            }
        }
    }

    pub fn for_app<T: Eq>(self: &Arc<Self>, expected: T) -> AppCall<T> {
        AppCall {
            invocation: Arc::clone(self),
            expected,
        }
    }
}

/// A desktop call keeps its resolved identity while waiting for consent or
/// for another desktop action to finish. A name match is not enough.
#[derive(Clone)]
pub struct AppCall<T> {
    invocation: Arc<InvocationGuard>,
    expected: T,
}

impl<T: Eq> AppCall<T> {
    pub fn expected(&self) -> &T {
        &self.expected
    }

    pub fn check(&self, observed: Option<&T>) -> Result<(), CommitRefused> {
        self.invocation.check().map_err(CommitRefused::Guard)?;
        if observed != Some(&self.expected) {
            return Err(CommitRefused::OutOfReach);
        }
        Ok(())
    }
}
pub mod commit;
