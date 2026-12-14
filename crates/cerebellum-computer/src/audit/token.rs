//! Audit requests used by synchronous platform workers.
//!
//! The commit step is also where an actuation asks the call's
//! [`MutationGate`]: an intent is committed only while the call has not been
//! stopped, so a worker that resumes after its call's terminal decision
//! records that nothing was sent instead of sending it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use cerebellum_core::journal::redaction::Redactor;
use cerebellum_core::journal::severity::SeverityTaxonomy;
use cerebellum_core::journal::storage::JournalStorage;
use cerebellum_core::journal::{
    ActionObligationId, DispatchCommitmentToken, JournalIdentity, ReservationHandle,
};

use super::writer::{AuditReply, Claim};
use super::{
    actuation_outcome_material, ActuationIntent, ActuationOutcome, ComputerAudit,
    ComputerAuditError, ComputerCapability, ComputerPlaneDescriptor, SharedAudit,
};
use crate::dispatch::{DispatchError, MutationGate, OpenGate};
use crate::platform::input_route::InputRouteEvidence;
use crate::platform::ProcessGrant;

static RESERVATION_CLEANUP_FAILURES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Process-lifetime count of failed attempts to close reserved journal rows.
/// No journal content is retained here.
pub fn audit_reservation_cleanup_failures() -> u64 {
    RESERVATION_CLEANUP_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn note_reservation_cleanup_failure() {
    RESERVATION_CLEANUP_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The audit steps the dispatcher needs for one actuation.
///
/// Implemented by [`AuditToken`], which production workers use, and by
/// [`ComputerAudit`] itself for single-threaded callers that own the audit
/// outright and have no terminal decision to respect.
pub trait ActuationAudit {
    fn reserve_actuation(
        &mut self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
    ) -> Result<ReservationHandle, ComputerAuditError>;

    /// Ask the call's dispatch gate (see `MutationGate`) to start the
    /// mutation the next commit announces. False once the call has been
    /// stopped by its terminal decision; the dispatcher then commits nothing.
    fn begin_mutation(&self) -> bool;

    /// Whether the call has been stopped; checked between the posts of one
    /// sequence so no later ordinary post starts after a stop.
    fn mutation_stopped(&self) -> bool;

    fn commit_intent(
        &mut self,
        handle: ReservationHandle,
        descriptor: &ComputerPlaneDescriptor,
        intent: &ActuationIntent,
    ) -> Result<DispatchCommitmentToken, ComputerAuditError>;

    fn finalize_outcome(
        &mut self,
        token: DispatchCommitmentToken,
        outcome: &ActuationOutcome,
        routes: &InputRouteEvidence,
    ) -> Result<(), ComputerAuditError>;

    fn finalize_no_action(
        &mut self,
        handle: ReservationHandle,
        refusal: &DispatchError,
    ) -> Result<(), ComputerAuditError>;
}

impl<R, T, S> ActuationAudit for ComputerAudit<R, T, S>
where
    R: Redactor,
    T: SeverityTaxonomy,
    S: JournalStorage,
{
    fn reserve_actuation(
        &mut self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
    ) -> Result<ReservationHandle, ComputerAuditError> {
        self.reserve(identity, descriptor)
    }

    fn begin_mutation(&self) -> bool {
        OpenGate.begin_mutation()
    }

    fn mutation_stopped(&self) -> bool {
        OpenGate.stopped()
    }

    fn commit_intent(
        &mut self,
        handle: ReservationHandle,
        descriptor: &ComputerPlaneDescriptor,
        intent: &ActuationIntent,
    ) -> Result<DispatchCommitmentToken, ComputerAuditError> {
        self.commit_actuation_intent(handle, descriptor, intent)
    }

    fn finalize_outcome(
        &mut self,
        token: DispatchCommitmentToken,
        outcome: &ActuationOutcome,
        routes: &InputRouteEvidence,
    ) -> Result<(), ComputerAuditError> {
        self.finalize_actuation_outcome_with_routes(token, outcome, routes)
            .map(|_| ())
    }

    fn finalize_no_action(
        &mut self,
        handle: ReservationHandle,
        refusal: &DispatchError,
    ) -> Result<(), ComputerAuditError> {
        self.finalize_actuation_no_action(handle, refusal)
            .map(|_| ())
    }
}

/// One call's handle on the shared audit, with the commit gated by the call's
/// [`MutationGate`].
///
/// A repeated finalization never queues a second write. An enqueued write
/// is not yet a durable result, so the caller still gets audit unavailable.
pub struct AuditToken<R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    audit: SharedAudit<R, T, S>,
    gate: Arc<dyn MutationGate>,
    deadline: Option<Instant>,
    reserved_ahead: Option<(ReservationHandle, ComputerPlaneDescriptor)>,
    finalized: BTreeMap<ActionObligationId, Result<(), ComputerAuditError>>,
}

impl<
        R: Redactor + Send + 'static,
        T: SeverityTaxonomy + Send + 'static,
        S: JournalStorage + Send + 'static,
    > Drop for AuditToken<R, T, S>
{
    fn drop(&mut self) {
        // A dropped pre-dispatch future did not consume its reservation.
        // Close it as stopped; a committed intent stays the dispatcher's
        // responsibility. Explicit refusal paths can also report the error.
        if let Some((handle, _)) = self.reserved_ahead.take() {
            self.audit
                .finalize(handle.action_obligation_id(), None, move |audit, _| {
                    audit
                        .finalize_actuation_no_action(handle, &DispatchError::DispatchStopped)
                        .map(drop)
                });
        }
    }
}

impl<R, T, S> AuditToken<R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    /// For callers on standalone threads that can wait for cleanup without
    /// holding up an async runtime's shutdown.
    pub fn new(audit: SharedAudit<R, T, S>, gate: Arc<dyn MutationGate>) -> Self {
        Self {
            audit,
            gate,
            deadline: None,
            reserved_ahead: None,
            finalized: BTreeMap::new(),
        }
    }

    pub fn with_deadline(
        audit: SharedAudit<R, T, S>,
        gate: Arc<dyn MutationGate>,
        deadline: Instant,
    ) -> Self {
        let mut token = Self::new(audit, gate);
        token.deadline = Some(deadline);
        token
    }

    pub fn gate(&self) -> &Arc<dyn MutationGate> {
        &self.gate
    }

    fn request_reservation(
        &self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
    ) -> AuditReply<Claim<ReservationHandle>> {
        self.audit
            .reserve(self.deadline, identity, descriptor, |audit, handle| {
                audit
                    .finalize_actuation_no_action(handle, &DispatchError::DispatchStopped)
                    .map(drop)
            })
    }

    pub fn reserve(
        &self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
    ) -> Result<ReservationHandle, ComputerAuditError> {
        self.request_reservation(identity, descriptor)
            .wait(self.deadline)
            .map(Claim::take)
    }

    fn finish(
        &mut self,
        id: ActionObligationId,
        step: impl FnOnce(&mut ComputerAudit<R, T, S>) -> Result<(), ComputerAuditError>
            + Send
            + 'static,
    ) -> Result<(), ComputerAuditError> {
        *self.finalized.entry(id).or_insert_with(|| {
            self.audit
                .finalize(id, self.deadline, move |audit, _| step(audit))
                .wait(self.deadline)
        })
    }

    /// Reserve the actuation's journal entry before the blocking worker
    /// starts, so the entry exists whatever the worker later does. The
    /// dispatcher's own reservation then uses it rather than reserving again.
    pub fn reserve_ahead(
        &mut self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
    ) -> Result<(), ComputerAuditError> {
        let handle = self.reserve(identity, descriptor.clone())?;
        self.reserved_ahead = Some((handle, descriptor));
        Ok(())
    }

    pub fn request_reserve_ahead(
        &self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
    ) -> AuditReply<Claim<ReservationHandle>> {
        self.request_reservation(identity, descriptor)
    }

    pub fn accept_reserved_ahead(
        &mut self,
        claim: Claim<ReservationHandle>,
        descriptor: ComputerPlaneDescriptor,
    ) {
        debug_assert!(self.reserved_ahead.is_none());
        self.reserved_ahead = Some((claim.take(), descriptor));
    }

    /// The reservation made ahead that no dispatch consumed, if any. A worker
    /// that ends before dispatching closes it with
    /// [`AuditToken::release_unused`].
    pub fn has_unused_reservation(&self) -> bool {
        self.reserved_ahead.is_some()
    }

    /// Close an unused reservation made ahead as an action that never ran.
    pub fn release_unused(&mut self, refusal: &DispatchError) -> Result<(), ComputerAuditError> {
        match self.reserved_ahead.take() {
            Some((handle, _)) => self.finalize_no_action(handle, refusal),
            None => Ok(()),
        }
    }

    /// Record a read that may change application state (an accessibility
    /// opt-in) on its own entry. The read runs on the platform worker, not
    /// on the journal writer.
    pub fn record_accessibility_read<U>(
        &mut self,
        identity: JournalIdentity,
        capability: ComputerCapability,
        grant: &ProcessGrant,
        read: impl FnOnce() -> U,
    ) -> Result<U, ComputerAuditError> {
        let descriptor = ComputerPlaneDescriptor::new(
            capability,
            crate::grounding::ContainmentRung::SemanticElement,
            super::ObservationState::HumanUnobserved,
        );
        let handle = self.reserve(identity, descriptor.clone())?;
        let token = self.commit_intent(
            handle,
            &descriptor,
            &ActuationIntent {
                element: None,
                action: capability.capability_id().to_string(),
                grant_identity: grant.clone(),
            },
        )?;
        let result = read();
        self.finalize_dispatched(
            token,
            br#"{"outcome":"read_attempted"}"#.to_vec(),
            Vec::new(),
        )?;
        Ok(result)
    }

    /// Record a refusal decided before anything was sent, on its own entry.
    pub fn reject(
        &mut self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
        rejection_material: Vec<u8>,
    ) -> Result<(), ComputerAuditError> {
        let handle = self.reserve(identity, descriptor)?;
        self.finalize_rejected(handle, rejection_material)
    }

    pub fn commit_with_stopped_material(
        &self,
        handle: ReservationHandle,
        descriptor: ComputerPlaneDescriptor,
        intent: ActuationIntent,
        stopped: Vec<u8>,
    ) -> Result<DispatchCommitmentToken, ComputerAuditError> {
        self.audit
            .commit_intent(
                self.deadline,
                handle,
                move |audit| audit.commit_actuation_intent(handle, &descriptor, &intent),
                stopped.clone(),
                stopped,
            )
            .wait(self.deadline)
            .map(Claim::take)
    }

    pub fn finalize_dispatched(
        &mut self,
        token: DispatchCommitmentToken,
        completed_result: Vec<u8>,
        final_context: Vec<u8>,
    ) -> Result<(), ComputerAuditError> {
        self.finish(token.action_obligation_id(), move |audit| {
            audit
                .finalize_dispatched(token, completed_result, final_context)
                .map(drop)
        })
    }

    pub fn finalize_rejected(
        &mut self,
        handle: ReservationHandle,
        rejection_material: Vec<u8>,
    ) -> Result<(), ComputerAuditError> {
        self.finish(handle.action_obligation_id(), move |audit| {
            audit
                .finalize_rejected(handle, rejection_material)
                .map(drop)
        })
    }
}

impl<R, T, S> ActuationAudit for AuditToken<R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    fn reserve_actuation(
        &mut self,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
    ) -> Result<ReservationHandle, ComputerAuditError> {
        match self.reserved_ahead.take() {
            Some((handle, reserved)) if reserved == descriptor => Ok(handle),
            ahead => {
                // A reservation made ahead for another descriptor would leave
                // an entry nothing finalizes; close it before reserving anew.
                if let Some((handle, _)) = ahead {
                    self.finalize_no_action(handle, &DispatchError::InvalidRequest)?;
                }
                self.reserve(identity, descriptor)
            }
        }
    }

    fn begin_mutation(&self) -> bool {
        self.gate.begin_mutation()
    }

    fn mutation_stopped(&self) -> bool {
        self.gate.stopped()
    }

    fn commit_intent(
        &mut self,
        handle: ReservationHandle,
        descriptor: &ComputerPlaneDescriptor,
        intent: &ActuationIntent,
    ) -> Result<DispatchCommitmentToken, ComputerAuditError> {
        let stopped = actuation_outcome_material(
            &ActuationOutcome::NoAction {
                refusal: DispatchError::DispatchStopped,
            },
            &InputRouteEvidence::default(),
        )?;
        self.commit_with_stopped_material(handle, descriptor.clone(), intent.clone(), stopped)
    }

    fn finalize_outcome(
        &mut self,
        token: DispatchCommitmentToken,
        outcome: &ActuationOutcome,
        routes: &InputRouteEvidence,
    ) -> Result<(), ComputerAuditError> {
        // Fronting evidence comes from the platform worker's thread-local
        // scope. Capture it before this write can move to the audit thread.
        let material = actuation_outcome_material(outcome, routes)?;
        self.finish(token.action_obligation_id(), move |audit| {
            audit
                .finalize_dispatched(token, material, Vec::new())
                .map(drop)
        })
    }

    fn finalize_no_action(
        &mut self,
        handle: ReservationHandle,
        refusal: &DispatchError,
    ) -> Result<(), ComputerAuditError> {
        let refusal = refusal.clone();
        self.finish(handle.action_obligation_id(), move |audit| {
            audit
                .finalize_actuation_no_action(handle, &refusal)
                .map(drop)
        })
    }
}
