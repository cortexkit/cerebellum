//! The per-call permission to start an external mutation.
//!
//! A call's terminal decision (its own result, its work-budget expiry, a
//! cancel, a closed route or a drain) can be taken while a blocking worker is
//! still running platform work. From that moment the worker must not start any
//! further mutation: no accessibility action or value write, no synthetic post,
//! no launch, no menu press and no fronting bracket. Only the bounded release
//! of input this call may have left held is exempt.
//!
//! The gate is asked immediately before each such mutation. It answers true
//! only while the call has not been stopped, and a true answer records that a
//! mutation may have begun, so the terminal decision can tell "nothing was
//! sent" from "something may have been sent".

use cerebellum_core::dispatch_witness::DispatchWitness;

/// The gate a blocking worker asks before each external mutation.
///
/// Implementations must make `begin_mutation` a single atomic step that both
/// checks for a stop and records the dispatch, so a stop and a mutation can
/// never both believe they came first.
pub trait MutationGate: Send + Sync {
    /// Ask to start one external mutation. Returns false once the call has
    /// been stopped; the caller must then not perform the mutation.
    fn begin_mutation(&self) -> bool;

    /// Whether the call has been stopped. Used between the posts of one
    /// sequence, where the sequence's own release recovery must still run.
    fn stopped(&self) -> bool;
}

/// A gate that is never stopped: for callers with no terminal decision of
/// their own, such as direct unit tests of the dispatcher.
#[derive(Debug, Default, Clone, Copy)]
pub struct OpenGate;

impl MutationGate for OpenGate {
    fn begin_mutation(&self) -> bool {
        true
    }

    fn stopped(&self) -> bool {
        false
    }
}

/// Leave to cause one external effect. Only [`may_act`] makes it, and whatever causes
/// the effect takes it by value. So nothing can happen unasked, and no answer counts
/// for a second effect.
#[derive(Debug)]
#[must_use]
pub struct MayAct(());

/// Why an effect may not happen. Nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MayNotAct {
    /// The call was stopped or answered.
    Stopped,
    /// The permission was taken back since it was looked up.
    NotPermitted,
}

/// Ask everything that has to be asked directly before an external effect, in this order:
///
/// 1. The gate: a call that was already answered sends nothing.
/// 2. The permission, once more: it can have been taken back while the call prepared
///    its work. The gate has then already noted that something may have been sent. That
///    only makes the call's ending more careful than it has to be.
/// 3. The witness: from here on, a repeated call isn't run again.
pub fn may_act(
    gate: &dyn MutationGate,
    permitted: impl FnOnce() -> bool,
    witness: &DispatchWitness,
) -> Result<MayAct, MayNotAct> {
    if !gate.begin_mutation() {
        return Err(MayNotAct::Stopped);
    }
    if !permitted() {
        return Err(MayNotAct::NotPermitted);
    }
    witness.mark_committed();
    Ok(MayAct(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Gate(bool);

    impl MutationGate for Gate {
        fn begin_mutation(&self) -> bool {
            self.0
        }

        fn stopped(&self) -> bool {
            !self.0
        }
    }

    #[test]
    fn a_stopped_call_and_a_permission_taken_back_leave_no_mark() {
        for (open, permitted, expected) in [
            (true, true, Ok(())),
            (true, false, Err(MayNotAct::NotPermitted)),
            (false, true, Err(MayNotAct::Stopped)),
        ] {
            let witness = DispatchWitness::armed();
            let asked = Cell::new(false);
            let answer = may_act(
                &Gate(open),
                || {
                    assert!(!witness.committed(), "the mark comes last");
                    asked.set(true);
                    permitted
                },
                &witness,
            );
            assert_eq!(answer.map(drop), expected);
            assert_eq!(asked.get(), open, "the gate is asked first");
            assert_eq!(witness.committed(), expected.is_ok());
        }
    }
}
