use cerebellum_core::activity::Begun;
use cerebellum_core::dispatch_witness::DispatchWitness;

use super::{may_act, DispatchError, MayAct, MutationGate, OpenGate};

/// Checks permission and stop before sending, marks the call so it is not replayed,
/// and records the delivery in the activity log.
pub struct DispatchEffects<'a> {
    gate: &'a dyn MutationGate,
    witness: &'a DispatchWitness,
    permitted: &'a dyn Fn() -> bool,
    begin: &'a dyn Fn() -> Option<Begun>,
    returned: &'a dyn Fn(Begun),
}

impl<'a> DispatchEffects<'a> {
    pub fn new(
        gate: &'a dyn MutationGate,
        witness: &'a DispatchWitness,
        permitted: &'a dyn Fn() -> bool,
        begin: &'a dyn Fn() -> Option<Begun>,
        returned: &'a dyn Fn(Begun),
    ) -> Self {
        Self {
            gate,
            witness,
            permitted,
            begin,
            returned,
        }
    }

    /// Direct dispatch with no enclosing route or log, for tests and desktop examples.
    #[doc(hidden)]
    pub fn direct(witness: &'a DispatchWitness) -> Self {
        Self::new(&OpenGate, witness, &|| true, &|| None, &drop::<Begun>)
    }

    pub(super) fn stopped(&self) -> bool {
        self.gate.stopped()
    }

    pub(super) fn perform<R>(
        &self,
        cancelled: &dyn Fn() -> bool,
        dispatch: impl FnOnce(MayAct) -> R,
    ) -> Result<R, DispatchError> {
        if cancelled() {
            return Err(DispatchError::DispatchStopped);
        }
        let leave = may_act(self.gate, self.permitted, self.witness)
            .map_err(|_| DispatchError::DispatchStopped)?;
        if cancelled() || self.stopped() {
            return Err(DispatchError::DispatchStopped);
        }
        let begun = (self.begin)();
        let result = dispatch(leave);
        if let Some(begun) = begun {
            (self.returned)(begun);
        }
        Ok(result)
    }
}
