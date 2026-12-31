#![cfg(test)]

use cerebellum_core::call::{
    Call, CallStep, MutationDenied, ReleaseJob, TerminalCause, CURRENT_CALL,
};
use cerebellum_core::dispatch_witness::DispatchWitness;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    stopped: bool,
    mutation: bool,
    possibly_dispatched: bool,
    close: Vec<Box<dyn FnOnce() + Send>>,
}

// The driver tests supply the same stop and dispatch observations as a live call,
// without bringing protocol framing or reply selection into the driver.
pub(crate) struct TestCall {
    state: Mutex<State>,
    pub(crate) witness: DispatchWitness,
}

impl TestCall {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            witness: DispatchWitness::armed(),
        })
    }

    pub(crate) fn possibly_dispatched(&self) -> bool {
        self.state.lock().unwrap().possibly_dispatched
    }

    pub(crate) fn stop(&self, cause: TerminalCause) -> bool {
        Call::stop(self, cause)
    }
}

impl Call for TestCall {
    fn begin_mutation(&self) -> Result<(), MutationDenied> {
        let mut state = self.state.lock().unwrap();
        if state.stopped {
            return Err(MutationDenied::Stopped);
        }
        state.mutation = true;
        Ok(())
    }

    fn stopped(&self) -> bool {
        self.state.lock().unwrap().stopped
    }

    fn stop(&self, _: TerminalCause) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.stopped {
            return false;
        }
        state.stopped = true;
        state.possibly_dispatched = state.mutation || self.witness.committed();
        for close in std::mem::take(&mut state.close) {
            close();
        }
        true
    }

    fn set_step(&self, _: CallStep) {}

    fn set_release(&self, _: ReleaseJob) {}

    fn publish_or_close(&self, close: Box<dyn FnOnce() + Send>) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.stopped {
            return false;
        }
        state.close.push(close);
        true
    }

    fn witness(&self) -> &DispatchWitness {
        &self.witness
    }
}

pub(crate) fn scope_call_sync<T>(terminal: Arc<TestCall>, work: impl FnOnce() -> T) -> T {
    CURRENT_CALL.sync_scope(terminal, work)
}
