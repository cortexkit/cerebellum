use super::{
    consent_execution::settle_cards, DispatchGate, TerminalArbiter, TerminalState,
    BLOCK_MUTATION_BEGUN,
};
use cerebellum_core::dispatch_witness::DispatchWitness;
use serde_json::Value;
use std::sync::atomic::Ordering;

#[derive(Default)]
pub(super) struct Blocks {
    completed_may_have_acted: bool,
    // The guest waits for each host call's reply before it can issue another.
    // Only the active call can own the terminal's launch and card slots.
    active: Option<DispatchWitness>,
}

impl Blocks {
    pub(super) fn may_have_acted(&self, state: &TerminalState, gate: &DispatchGate) -> bool {
        self.completed_may_have_acted || self.active_may_have_acted(state, gate)
    }

    pub(super) fn active_may_have_acted(&self, state: &TerminalState, gate: &DispatchGate) -> bool {
        self.active.as_ref().is_some_and(|witness| {
            if let Some(latch) = &state.open_app_launch {
                return latch.may_have_acted();
            }
            state.block_launch_dispatch().unwrap_or_else(|| {
                witness.committed() || gate.0.load(Ordering::SeqCst) & BLOCK_MUTATION_BEGUN != 0
            })
        })
    }
}

impl TerminalArbiter {
    pub(crate) fn begin_ability_block(&self, witness: DispatchWitness) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some() || self.gate.stopped() {
            return false;
        }
        let blocks = state.ability_blocks.get_or_insert_with(Blocks::default);
        assert!(blocks.active.is_none(), "host calls run one at a time");
        self.gate
            .0
            .fetch_and(!BLOCK_MUTATION_BEGUN, Ordering::SeqCst);
        blocks.active = Some(witness);
        true
    }

    pub(crate) fn ability_launch_dispatch(&self) -> Option<bool> {
        self.state.lock().unwrap().block_launch_dispatch()
    }

    pub(crate) fn finish_ability_block(
        &self,
        body: Option<&Value>,
        progress_dispatched: bool,
        plane_dispatched: bool,
    ) -> (bool, bool) {
        let (cards, launch, dispatched, guarded_launch) = {
            let mut state = self.state.lock().unwrap();
            if let Some(latch) = &state.open_app_launch {
                latch.stop();
            }
            let launch_dispatch = state.block_launch_dispatch();
            let dispatched = launch_dispatch.unwrap_or(progress_dispatched);
            let guarded_launch = launch_dispatch.is_some();
            if state.chosen.is_some() {
                // The stop owns this block's card and cleanup evidence now.
                return (dispatched, guarded_launch);
            }
            let blocks = state.ability_blocks.as_ref().expect("host block started");
            // A guarded launch can prove its child did not run. Otherwise,
            // keep any positive dispatch evidence before resetting the block.
            let may_have_acted = launch_dispatch.unwrap_or_else(|| {
                progress_dispatched
                    || plane_dispatched
                    || blocks.active_may_have_acted(&state, &self.gate)
            });
            let launch = state.launch_execution();
            state.open_app_launch = None;
            #[cfg(any(windows, test))]
            {
                use super::windows_launch::{CreationCleanup, WindowsLaunch};
                state.windows_launch = WindowsLaunch::OtherCall;
                state.creation_cleanup = CreationCleanup::NotStarted;
                state.launch_generation += 1;
            }
            let blocks = state.ability_blocks.as_mut().expect("host block started");
            blocks.active = None;
            blocks.completed_may_have_acted |= may_have_acted;
            let cards = std::mem::take(&mut *self.gate.2.lock().unwrap());
            (cards, launch, dispatched, guarded_launch)
        };
        settle_cards(
            cards,
            body.unwrap_or(&Value::Null),
            body.is_some(),
            dispatched,
            launch,
        );
        (dispatched, guarded_launch)
    }
}

impl TerminalState {
    fn block_launch_dispatch(&self) -> Option<bool> {
        #[cfg(any(windows, test))]
        return self.windows_launch.may_have_resumed().map(|resumed| {
            resumed
                || (self.windows_launch == super::windows_launch::WindowsLaunch::Preparing
                    && self
                        .open_app_launch
                        .as_ref()
                        .is_some_and(|launch| launch.started()))
        });
        #[cfg(not(any(windows, test)))]
        None
    }
}
