use cerebellum_computer::dispatch::LateWatchEnd;
use cerebellum_desktop::computer_capability::restore::{RestoreCell, RestoreDecided};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::oneshot;

pub trait TerminalFixture {
    fn chosen_body_for_test(&self) -> Option<Value>;
    fn registered_restore_decision(&self) -> Option<Option<RestoreDecided>>;
    fn observe_late_watch_for_test(&self) -> oneshot::Receiver<LateWatchEnd>;
    fn start_late_fronting(&self, cell: Option<&Arc<RestoreCell>>);
    #[cfg(target_os = "macos")]
    fn set_late_fronting_namespace_for_test(&self, namespace: usize);
    fn stopped_typing_remedy(&self, held: crate::HeldState) -> Option<String>;
    fn dispatch_was_committed(&self) -> bool;
    fn dispatch_gate_is_stopped(&self) -> bool;
    fn answered_by_cancel(&self) -> bool;
    fn attach_fronting_domain(&self, domain: usize);
}

impl TerminalFixture for crate::TerminalArbiter {
    fn chosen_body_for_test(&self) -> Option<Value> {
        self.chosen_body_for_test()
    }

    fn registered_restore_decision(&self) -> Option<Option<RestoreDecided>> {
        self.registered_restore_for_test()
            .map(|cell| cell.decided())
    }

    fn observe_late_watch_for_test(&self) -> oneshot::Receiver<LateWatchEnd> {
        self.observe_late_watch_for_test()
    }

    fn start_late_fronting(&self, cell: Option<&Arc<RestoreCell>>) {
        self.start_late_fronting(cell);
    }

    #[cfg(target_os = "macos")]
    fn set_late_fronting_namespace_for_test(&self, namespace: usize) {
        self.set_late_fronting_namespace_for_test(namespace);
    }

    fn stopped_typing_remedy(&self, held: crate::HeldState) -> Option<String> {
        self.stopped_typing_remedy(held)
    }

    fn dispatch_was_committed(&self) -> bool {
        self.witness.committed()
    }

    fn dispatch_gate_is_stopped(&self) -> bool {
        self.gate.stopped()
    }

    fn answered_by_cancel(&self) -> bool {
        self.answered_by_cancel()
    }

    fn attach_fronting_domain(&self, domain: usize) {
        self.fronting_domain
            .store(domain, std::sync::atomic::Ordering::Release);
    }
}
