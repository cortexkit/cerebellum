use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use cerebellum_core::{
    call::{CallStep, ReleaseJob, TerminalCause},
    dispatch_witness::DispatchWitness,
};
use serde_json::Value;

use super::{mail_limit, AbilityCall, Call, MutationDenied};

/// A helper can observe cancellation without opening a module call.
/// The fixture refuses to begin a mutation and cannot publish a reply.
pub(crate) struct WaitingCall {
    stopped: AtomicBool,
    witness: DispatchWitness,
}

impl WaitingCall {
    pub(crate) fn new() -> Self {
        Self {
            stopped: AtomicBool::new(false),
            witness: DispatchWitness::armed(),
        }
    }
}

impl Call for WaitingCall {
    fn begin_mutation(&self) -> Result<(), MutationDenied> {
        Err(MutationDenied::Stopped)
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn stop(&self, cause: TerminalCause) -> bool {
        assert!(matches!(cause, TerminalCause::Cancelled));
        !self.stopped.swap(true, Ordering::AcqRel)
    }

    fn set_step(&self, _: CallStep) {}

    fn set_release(&self, _: ReleaseJob) {}

    fn publish_or_close(&self, close: Box<dyn FnOnce() + Send>) -> bool {
        close();
        false
    }

    fn witness(&self) -> &DispatchWitness {
        &self.witness
    }
}

impl AbilityCall for WaitingCall {
    fn answered_by_cancel(&self) -> bool {
        self.stopped()
    }

    fn begin_own_browser_startup(&self) -> bool {
        false
    }

    fn finish_own_browser_startup(&self, _: Option<&Value>) {}

    fn has_chosen(&self) -> bool {
        false
    }

    fn note_host_command(&self) {}

    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool> {
        let (_, reply) = tokio::sync::oneshot::channel();
        reply
    }

    fn track_mail_command(&self, _: Arc<mail_limit::AdmittedCall>, _: bool) {}

    #[cfg(ability_package_host_reviewed)]
    fn track_mail_package(&self, _: mail_limit::RecordedMail) {}

    #[cfg(ability_package_host_reviewed)]
    fn register_packaged_invocation(&self) {}

    #[cfg(ability_package_host_reviewed)]
    fn begin_ability_block(&self, _: DispatchWitness) -> bool {
        false
    }

    #[cfg(ability_package_host_reviewed)]
    fn finish_ability_block(&self, _: Option<&Value>, _: bool, _: bool) -> (bool, bool) {
        (false, false)
    }

    #[cfg(ability_package_host_reviewed)]
    fn ability_launch_dispatch(&self) -> Option<bool> {
        None
    }

    #[cfg(ability_package_host_reviewed)]
    fn scope_block(self: Arc<Self>, block: super::BlockFuture) -> super::BlockFuture {
        block
    }

    fn stop_cause(&self) -> Option<TerminalCause> {
        self.stopped().then_some(TerminalCause::Cancelled)
    }
}
