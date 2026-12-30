use super::{
    consent_execution::settle_cards, DispatchGate, TerminalArbiter, TerminalState,
    BLOCK_MUTATION_BEGUN,
};
use crate::ability_grants::mail_limit::{RecordedMail, SafeReply};
use cerebellum_core::dispatch_witness::DispatchWitness;
use serde_json::Value;
use std::sync::atomic::Ordering;

#[derive(Default)]
pub(super) struct Blocks {
    completed_may_have_acted: bool,
    host_calls: u32,
    broad_mail: Option<RecordedMail>,
    // The guest waits for each host call's reply before it can issue another.
    // Only the active call can own the terminal's launch and card slots.
    active: Option<DispatchWitness>,
}

impl Blocks {
    pub(super) fn mail_deadline(&self, acted: bool) -> Option<Value> {
        use crate::ability_runtime::{Failure, Progress};
        let call = self.broad_mail.as_ref()?;
        let Failure::Reply(mut reply) = crate::ability_grants::GuardRefusal::Deadline.into() else {
            unreachable!("deadline has a typed refusal")
        };
        Progress {
            host_calls: self.host_calls,
            acted,
        }
        .annotate_mail_failure(&mut reply);
        Some(call.choose_reply(SafeReply::Withheld(reply)).body().clone())
    }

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
    pub(crate) fn track_mail_package(&self, call: RecordedMail) {
        let mut state = self.state.lock().unwrap();
        state
            .ability_blocks
            .get_or_insert_with(Blocks::default)
            .broad_mail = Some(call);
    }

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
        blocks.host_calls = blocks.host_calls.saturating_add(1);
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
            state.stop_open_app_launch();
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
                state.daemon_creation = false;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ability_grants::GuardRefusal, TerminalCause};
    use serde_json::json;

    #[tokio::test]
    async fn mail_command_c11_a_mixed_package_outer_deadline_keeps_progress_not_generic_retry_advice(
    ) {
        for broad in [false, true] {
            let request = subc_protocol::Frame::build(
                subc_protocol::FrameType::Request,
                crate::control_flags(),
                1,
                1,
                1,
                br#"{"name":"ability_use"}"#.to_vec(),
            )
            .unwrap();
            let terminal = TerminalArbiter::new(request);
            if broad {
                let store = std::sync::Arc::new(crate::ability_grants::AbilityGrants::in_memory());
                store.enable_unrestricted_mail_fixture("synthetic-owner");
                let end = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;
                let call = store.admit_mail("synthetic-owner", end).await.unwrap();
                terminal.track_mail_package(call.recorded());
            }
            assert!(terminal.begin_ability_block(DispatchWitness::armed()));
            terminal.finish_ability_block(None, true, true);
            assert!(terminal.stop(TerminalCause::Deadline));
            let body = terminal.chosen_body_for_test().unwrap();
            if broad {
                assert_eq!(body["outcome"], GuardRefusal::Deadline.code());
                assert_eq!(
                    body["ability_progress"],
                    json!({"host_calls":1,"acted":true})
                );
                assert_eq!(body["remedy"], "Earlier steps may already have run.");
                assert!(body.get("retryable").is_none());
            } else {
                assert_eq!(body["outcome"], "dispatch_outcome_unknown");
            }
        }
    }
}
