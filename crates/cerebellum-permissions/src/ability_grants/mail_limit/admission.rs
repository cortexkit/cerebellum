use std::{sync::Arc, time::Duration};

use tokio::{sync::Notify, time::Instant};

use super::{AbilityGrants, AdmittedCall, GuardRefusal, Limits, Permit, RecordedMail, WatchStamp};

pub const REPLY_RESERVE: Duration = Duration::from_millis(500);

pub fn hold_cutoff(started: Instant, deadline: Option<Instant>) -> Instant {
    deadline.map_or(started + super::CHECK_READ_BUDGET, |end| {
        end.checked_sub(REPLY_RESERVE).unwrap_or(end)
    })
}

/// A settings write names a Fonso but does not execute its Mail ability.
/// Keep the facts from before confirmation, without holding that Fonso's drain.
pub struct SettingsMailProof {
    original: Permit,
    current: Permit,
    cutoff: Instant,
}

impl SettingsMailProof {
    pub(in crate::ability_grants) fn check(
        &self,
        limits: &Limits,
        owner: &str,
    ) -> Result<(), GuardRefusal> {
        let current = limits.watch.as_ref().map(|watch| watch.borrow());
        self.check_at(limits, owner, current.as_deref().copied())
    }

    pub(in crate::ability_grants) fn check_at(
        &self,
        limits: &Limits,
        owner: &str,
        current: Option<WatchStamp>,
    ) -> Result<(), GuardRefusal> {
        if Instant::now() >= self.cutoff {
            return Err(limits.refusal(owner));
        }
        limits.still_same_call_at(&self.original, current)?;
        limits.check_at(owner, &self.current, current)
    }
}

impl AbilityGrants {
    pub async fn settings_mail_proof(
        self: &Arc<Self>,
        owner: &str,
        cutoff: Instant,
    ) -> Result<SettingsMailProof, GuardRefusal> {
        let current = self.initial_mail_answer(owner, cutoff).await?;
        let mut proof = SettingsMailProof {
            original: current.clone(),
            current,
            cutoff,
        };
        self.check_settings_mail_proof(&mut proof).await?;
        Ok(proof)
    }

    pub async fn refresh_settings_mail_proof(
        self: &Arc<Self>,
        proof: &mut SettingsMailProof,
    ) -> Result<(), GuardRefusal> {
        proof.current = self
            .fresh_mail_answer(&proof.original.owner, proof.cutoff)
            .await?;
        self.check_settings_mail_proof(proof).await
    }

    async fn check_settings_mail_proof(
        self: &Arc<Self>,
        proof: &mut SettingsMailProof,
    ) -> Result<(), GuardRefusal> {
        let cutoff = proof.cutoff;
        let owner = &proof.original.owner;
        loop {
            let store = Arc::clone(self);
            let (original, current) = (proof.original.clone(), proof.current.clone());
            let task = tokio::task::spawn_blocking(move || {
                let owner = &original.owner;
                let state = store
                    .grants
                    .lock_within(left(cutoff))
                    .ok_or_else(|| store.mail_refusal(owner))?;
                if state.ended(owner) {
                    return Err(GuardRefusal::GrantChanged);
                }
                if Instant::now() >= cutoff {
                    return Err(state.mail.refusal(owner));
                }
                state.mail.still_same_call(&original)?;
                state.mail.read_proof(&current)
            });
            match tokio::time::timeout_at(cutoff, task)
                .await
                .map_err(|_| self.mail_refusal(owner))?
                .map_err(|_| GuardRefusal::StoreUnavailable)??
            {
                ReadProof::Current => return Ok(()),
                ReadProof::RefreshWatch => {
                    proof.current = self.fresh_mail_answer(owner, cutoff).await?
                }
                ReadProof::RefreshFiles => {
                    proof.current.disk = Some(self.refresh_read_proof(owner, cutoff).await?)
                }
            }
        }
    }

    /// Refresh authority for an operation that has not acquired its commit lock.
    /// A shared marker can be renewed, but never a changed owner or generation.
    pub async fn prepare_mail_review(
        self: &Arc<Self>,
        call: &Arc<AdmittedCall>,
        mut fresh: bool,
    ) -> Result<(), GuardRefusal> {
        let owner = call.owner();
        let cutoff = call.cutoff;
        let _refresh = tokio::time::timeout_at(cutoff, call.review_refresh.lock())
            .await
            .map_err(|_| self.mail_refusal(owner))?;
        loop {
            let store = Arc::clone(self);
            let review = Arc::clone(call);
            let task = tokio::task::spawn_blocking(move || {
                let owner = review.owner();
                let state = store
                    .grants
                    .lock_within(left(cutoff))
                    .ok_or_else(|| store.mail_refusal(owner))?;
                if Instant::now() >= cutoff {
                    return Err(state.mail.refusal(owner));
                }
                review.proof(&state.mail)
            });
            let proof = tokio::time::timeout_at(cutoff, task)
                .await
                .map_err(|_| self.mail_refusal(owner))?
                .map_err(|_| GuardRefusal::StoreUnavailable)??;
            match proof {
                ReadProof::Current if !fresh => return Ok(()),
                ReadProof::RefreshFiles if !fresh => {
                    call.advance_files(self.refresh_read_proof(owner, cutoff).await?);
                }
                _ => {
                    fresh = false;
                    call.advance(self.fresh_mail_answer(owner, cutoff).await?);
                }
            }
        }
    }

    pub async fn wait_for_mail_review_end(
        self: &Arc<Self>,
        call: &Arc<AdmittedCall>,
    ) -> GuardRefusal {
        let recorded = call.recorded();
        loop {
            let changed = call.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Err(reason) = self.prepare_mail_review(call, false).await {
                return reason;
            }
            tokio::select! {
                () = &mut changed => {},
                () = recorded.command_reply_invalidated(true) => {},
            }
        }
    }

    pub async fn admit_mail(
        self: &Arc<Self>,
        owner: &str,
        cutoff: Instant,
    ) -> Result<Arc<AdmittedCall>, GuardRefusal> {
        let mut permit = self.initial_mail_answer(owner, cutoff).await?;
        loop {
            let store = Arc::clone(self);
            let result = tokio::task::spawn_blocking(move || {
                let owner = &permit.owner;
                let Some(mut state) = store.grants.lock_within(left(cutoff)) else {
                    return Err(store.mail_refusal(owner));
                };
                if state.ended(owner) {
                    return Err(GuardRefusal::GrantChanged);
                }
                if Instant::now() >= cutoff {
                    return Err(state.mail.refusal(owner));
                }
                let mut proof = state.mail.read_proof(&permit)?;
                let mut refusal = state.mail.refusal(owner);
                if matches!(proof, ReadProof::Current) {
                    match state
                        .mail
                        .admit_before(permit.clone(), &Arc::new(Notify::new()), cutoff)
                    {
                        Ok(call) => return Ok(Admission::Ready(Arc::new(call))),
                        Err(reason) => {
                            // The registry can publish a change marker without
                            // taking the grant lock. Retry if the watch stayed open.
                            refusal = reason;
                            proof = state.mail.read_proof(&permit)?;
                        }
                    }
                }
                match proof {
                    ReadProof::Current => Err(refusal),
                    ReadProof::RefreshWatch => Ok(Admission::RefreshWatch),
                    ReadProof::RefreshFiles => Ok(Admission::RefreshFiles(permit)),
                }
            })
            .await
            .map_err(|_| GuardRefusal::StoreUnavailable)??;
            permit = match result {
                Admission::Ready(admitted) => return Ok(admitted),
                Admission::RefreshWatch => self.fresh_mail_answer(owner, cutoff).await?,
                Admission::RefreshFiles(mut prior) => {
                    prior.disk = Some(self.refresh_read_proof(owner, cutoff).await?);
                    prior
                }
            };
        }
    }

    async fn initial_mail_answer(
        self: &Arc<Self>,
        owner: &str,
        cutoff: Instant,
    ) -> Result<Permit, GuardRefusal> {
        if self.mail_answers.get().is_none() {
            // Until the reader is available, a saved restriction still applies.
            // No file on its own can authorize a broad Mail call.
            let store = Arc::clone(self);
            let _ = tokio::time::timeout_at(
                cutoff,
                tokio::task::spawn_blocking(move || store.check_mail_files()),
            )
            .await;
            return Err(self.mail_refusal(owner));
        }
        self.fresh_mail_answer(owner, cutoff).await
    }

    pub(in crate::ability_grants) async fn refresh_read_proof(
        self: &Arc<Self>,
        owner: &str,
        cutoff: Instant,
    ) -> Result<super::disk::Proof, GuardRefusal> {
        let store = Arc::clone(self);
        let name = owner.to_owned();
        let files = tokio::task::spawn_blocking(move || store.mail_file_proof(&name));
        tokio::time::timeout_at(cutoff, files)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
            .and_then(|(proof, _)| proof)
            .ok_or_else(|| self.mail_refusal(owner))
    }
}

enum Admission {
    Ready(Arc<AdmittedCall>),
    RefreshWatch,
    RefreshFiles(Permit),
}

pub(in crate::ability_grants) fn left(cutoff: Instant) -> Duration {
    cutoff.saturating_duration_since(Instant::now())
}

pub(in crate::ability_grants) enum ReadProof {
    Current,
    RefreshWatch,
    RefreshFiles,
}

impl Limits {
    pub(in crate::ability_grants) fn still_same_call(
        &self,
        original: &Permit,
    ) -> Result<(), GuardRefusal> {
        let current = self.watch.as_ref().map(|watch| *watch.borrow());
        self.still_same_call_at(original, current)
    }

    fn still_same_call_at(
        &self,
        original: &Permit,
        current: Option<WatchStamp>,
    ) -> Result<(), GuardRefusal> {
        self.check_observation(&original.owner, original)?;
        if original.watch.map(|stamp| stamp.hard_end) != current.map(|stamp| stamp.hard_end)
            || current.is_some_and(|stamp| !stamp.open && !original.allows_closed_at(stamp))
        {
            return Err(self.refusal(&original.owner));
        }
        Ok(())
    }

    fn read_proof(&self, permit: &Permit) -> Result<ReadProof, GuardRefusal> {
        self.still_same_call(permit)?;
        let owner = &permit.owner;
        let watch: Option<WatchStamp> = self.watch.as_ref().map(|watch| *watch.borrow());
        if permit.watch != watch {
            Ok(ReadProof::RefreshWatch)
        } else if self.disk.proof(owner) != permit.disk
            || (permit.disk.is_none() && !self.fixture(owner))
        {
            Ok(ReadProof::RefreshFiles)
        } else {
            Ok(ReadProof::Current)
        }
    }
}

impl AdmittedCall {
    pub(in crate::ability_grants) fn owner(&self) -> &str {
        &self.permit().owner
    }

    pub(in crate::ability_grants) fn proof(
        &self,
        limits: &Limits,
    ) -> Result<ReadProof, GuardRefusal> {
        limits.still_same_call(self.permit())?;
        let current = self.current.lock().unwrap();
        let proof = limits.read_proof(&current)?;
        if matches!(proof, ReadProof::Current) {
            self.recorded.accept_reply_watch(current.watch, false);
        }
        Ok(proof)
    }

    pub(in crate::ability_grants) fn advance(&self, permit: Permit) {
        *self.current.lock().unwrap() = permit;
    }

    pub(in crate::ability_grants) fn advance_files(&self, proof: super::disk::Proof) {
        self.current.lock().unwrap().disk = Some(proof);
    }

    pub(in crate::ability_grants) fn check(&self, limits: &Limits) -> Result<(), GuardRefusal> {
        limits.still_same_call(self.permit())?;
        let current = self.current.lock().unwrap();
        limits.check(self.owner(), &current)?;
        self.recorded.accept_reply_watch(current.watch, false);
        Ok(())
    }

    pub(in crate::ability_grants) fn hold(
        &self,
        limits: &Limits,
    ) -> Result<super::Flight, GuardRefusal> {
        limits.still_same_call(self.permit())?;
        limits.hold(self.owner(), &self.current.lock().unwrap())
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub(in crate::ability_grants) fn reserve_command(
        &self,
        limits: &Limits,
        final_event: bool,
    ) -> Result<super::CommandReservation, GuardRefusal> {
        limits.still_same_call(self.permit())?;
        let current = self.current.lock().unwrap();
        let reservation = limits.reserve_command(self.owner(), &current)?;
        self.recorded.accept_reply_watch(current.watch, final_event);
        Ok(reservation)
    }
}

impl RecordedMail {
    pub fn same_call(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
