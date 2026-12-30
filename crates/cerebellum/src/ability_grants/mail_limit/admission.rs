use std::{sync::Arc, time::Duration};

use tokio::{sync::Notify, time::Instant};

use super::{AbilityGrants, AdmittedCall, GuardRefusal, Limits, Permit, RecordedMail, WatchStamp};

pub(crate) fn hold_cutoff(started: Instant, deadline: Option<Instant>) -> Instant {
    deadline.map_or(
        started + crate::ability_catalog::reader::CHECK_READ_BUDGET,
        |end| {
            end.checked_sub(crate::mail_address::reads::REPLY_RESERVE)
                .unwrap_or(end)
        },
    )
}

impl AbilityGrants {
    pub(crate) async fn admit_mail(
        self: &Arc<Self>,
        owner: &str,
        cutoff: Instant,
    ) -> Result<Arc<AdmittedCall>, GuardRefusal> {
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
        let mut permit = self.fresh_mail_answer(owner, cutoff).await?;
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
        self.check_observation(&original.owner, original)?;
        let current = self.watch.as_ref().map(|watch| *watch.borrow());
        if original.watch.map(|stamp| stamp.hard_end) != current.map(|stamp| stamp.hard_end)
            || current.is_some_and(|stamp| !stamp.open)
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

    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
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

    pub(crate) fn refuse_unwired(&self, store: &AbilityGrants) -> Result<(), GuardRefusal> {
        #[cfg(any(test, feature = "test-support"))]
        if fixture_may_use_unwired_mail_paths(self.permit()) {
            return Ok(());
        }
        Err(store.mail_refusal(self.owner()))
    }
}

// Only the named unrestricted fixture (Owner::fixture) mints a permit without
// a watch. Each reply, command and card path stops using this exception when
// it gains its own final check; remove it once all those paths are wired.
#[cfg(any(test, feature = "test-support"))]
fn fixture_may_use_unwired_mail_paths(permit: &Permit) -> bool {
    permit.watch.is_none()
}

impl RecordedMail {
    pub(crate) fn same_call(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
