//! Windows can return E_FAIL when two UI Automation clients request their
//! first control-view walker concurrently. Only the getter needs ordering:
//! each worker keeps its own COM objects and may use them concurrently.

use super::{
    failure_for_hresult, AccessibilityReadFailure as Failure, ComPtr, Deadline, TargetState,
    UiaSource, UIA_CONTROL_VIEW_WALKER,
};
use std::sync::{Condvar, Mutex};

pub(super) fn control_view(automation: &ComPtr, deadline: &Deadline) -> Result<ComPtr, Failure> {
    static GATE: WalkerGate = WalkerGate::new();
    let result = {
        let _turn = GATE.enter(deadline)?;
        UiaSource::interface_out(automation, UIA_CONTROL_VIEW_WALKER)
    };
    let walker = result.map_err(|code| {
        #[cfg(test)]
        super::diagnostic::hresult("get_ControlViewWalker", code);
        failure_for_hresult(code, TargetState::Same)
    })?;
    #[cfg(test)]
    if walker.is_none() {
        super::diagnostic::stage("get_ControlViewWalker returned a null COM pointer");
    }
    walker.ok_or(Failure::PlatformReadFailed)
}

struct WalkerGate {
    busy: Mutex<bool>,
    available: Condvar,
}

struct Turn<'a>(&'a WalkerGate);

impl WalkerGate {
    const fn new() -> Self {
        Self {
            busy: Mutex::new(false),
            available: Condvar::new(),
        }
    }

    fn enter(&self, deadline: &Deadline) -> Result<Turn<'_>, Failure> {
        // Never hold the mutex during COM work: a stalled getter must not
        // keep other workers from observing their own deadlines.
        let busy = self.busy.lock().map_err(|_| Failure::PlatformReadFailed)?;
        let (mut busy, wait) = self
            .available
            .wait_timeout_while(busy, deadline.remaining()?, |held| *held)
            .map_err(|_| Failure::PlatformReadFailed)?;
        if wait.timed_out() {
            return Err(Failure::RetryableDeadlineExceeded);
        }
        deadline.remaining()?;
        *busy = true;
        Ok(Turn(self))
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.0.available.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_stalled_getter_cannot_admit_another_worker_or_extend_its_deadline() {
        let gate = WalkerGate::new();
        let turn = gate.enter(&Deadline::new(Duration::from_secs(2))).unwrap();
        let waiting = Deadline::new(Duration::from_millis(10));
        assert!(matches!(
            gate.enter(&waiting),
            Err(Failure::RetryableDeadlineExceeded)
        ));
        assert_eq!(waiting.remaining(), Err(Failure::RetryableDeadlineExceeded));
        drop(turn);
        assert!(matches!(
            gate.enter(&waiting),
            Err(Failure::RetryableDeadlineExceeded)
        ));
        let _next = gate.enter(&Deadline::new(Duration::from_secs(2))).unwrap();
    }
}
