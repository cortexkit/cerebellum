use std::sync::Arc;

use cerebellum_core::{
    call::{Call, CallStep, MutationDenied, ReleaseJob, TerminalCause},
    dispatch_witness::DispatchWitness,
};
use cerebellum_permissions::ability_grants::mail_limit::AdmittedCall;
use tokio::time::Instant;

use super::{AbilityCall, TerminalArbiter, Value};

struct ReadOnly(TerminalArbiter);

impl Call for ReadOnly {
    fn begin_mutation(&self) -> Result<(), MutationDenied> {
        Err(MutationDenied::Stopped)
    }
    fn stopped(&self) -> bool {
        Call::stopped(&self.0)
    }
    fn stop(&self, cause: TerminalCause) -> bool {
        Call::stop(&self.0, cause)
    }
    fn set_step(&self, step: CallStep) {
        Call::set_step(&self.0, step);
    }
    fn set_release(&self, release: ReleaseJob) {
        Call::set_release(&self.0, release);
    }
    fn publish_or_close(&self, close: Box<dyn FnOnce() + Send>) -> bool {
        Call::publish_or_close(&self.0, close)
    }
    fn witness(&self) -> &DispatchWitness {
        Call::witness(&self.0)
    }
}

impl AbilityCall for ReadOnly {
    fn answered_by_cancel(&self) -> bool {
        self.0.answered_by_cancel()
    }
    fn begin_own_browser_startup(&self) -> bool {
        false
    }
    fn finish_own_browser_startup(&self, _: Option<&Value>) {}
    fn has_chosen(&self) -> bool {
        self.0.has_chosen()
    }
    fn note_host_command(&self) {}
    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool> {
        self.0.watch_reply()
    }
    fn track_mail_command(&self, _: Arc<AdmittedCall>, _: bool) {}

    #[cfg(ability_package_host_reviewed)]
    fn track_mail_package(
        &self,
        _: cerebellum_permissions::ability_grants::mail_limit::RecordedMail,
    ) {
    }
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
    fn scope_block(
        self: Arc<Self>,
        block: crate::ability::call::BlockFuture,
    ) -> crate::ability::call::BlockFuture {
        block
    }

    fn stop_cause(&self) -> Option<TerminalCause> {
        self.0.stop_cause()
    }

    #[cfg(any(mail_command_worker, any_app_commands_reviewed))]
    fn request_identity(&self) -> (u16, u32, u64) {
        self.0.request_identity()
    }
    #[cfg(any(mail_command_worker, any_app_commands_reviewed))]
    fn ordinary_grants_live(&self) -> bool {
        false
    }
    #[cfg(any(mail_command_worker, mail_reviewed))]
    fn reserve_mail_event(
        &self,
        _: Instant,
        _: crate::ability::call::MailReservation,
        _: &mut dyn FnMut() -> Result<(), crate::ability_grants::GuardRefusal>,
    ) -> Result<Result<(), crate::ability_grants::GuardRefusal>, TerminalCause> {
        Err(TerminalCause::RouteClosed)
    }
    #[cfg(any(mail_command_worker, mail_reviewed))]
    fn mail_make_did_not_reach(&self) {}
    #[cfg(any(mail_command_worker, mail_reviewed))]
    fn rule_save(&self) -> &crate::mail_rule_save::RuleSave {
        AbilityCall::rule_save(&self.0)
    }
    #[cfg(mail_reviewed)]
    fn mail_evidence_for_test(&self) -> (bool, bool) {
        (false, false)
    }
    #[cfg(mail_reviewed)]
    fn track_consent_for_test(&self, _: Arc<crate::cingulate_client::desk::ConsentDesk>, _: &str) {}
}

#[test]
fn a_call_without_a_mutation_check_refuses_before_recording_a_dispatch() {
    let frame = subc_protocol::Frame::build(
        subc_protocol::FrameType::Request,
        crate::control_flags(),
        1,
        1,
        1,
        b"{}".to_vec(),
    )
    .unwrap();
    let call = Arc::new(ReadOnly(TerminalArbiter::new(frame)));
    assert!(matches!(
        call.clone().check_mutation(Instant::now()),
        Err(MutationDenied::Stopped)
    ));
    assert!(!call.witness().committed());
}
