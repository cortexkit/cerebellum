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
}

fn read_only_call() -> Arc<ReadOnly> {
    let frame = subc_protocol::Frame::build(
        subc_protocol::FrameType::Request,
        crate::control_flags(),
        1,
        1,
        1,
        b"{}".to_vec(),
    )
    .unwrap();
    Arc::new(ReadOnly(TerminalArbiter::new(frame)))
}

#[test]
fn a_call_without_a_mutation_check_refuses_before_recording_a_dispatch() {
    let call = read_only_call();
    assert!(matches!(
        call.clone().check_mutation(Instant::now()),
        Err(MutationDenied::Stopped)
    ));
    assert!(matches!(
        call.stop_cause(),
        Some(TerminalCause::RouteClosed)
    ));
    #[cfg(any(mail_command_worker, any_app_commands_reviewed))]
    {
        assert!(call.request_identity().is_none());
        assert!(!call.ordinary_grants_live());
    }
    #[cfg(any(mail_command_worker, mail_reviewed))]
    {
        assert!(call.rule_save().is_none());
        let mut reserved = false;
        assert!(matches!(
            call.reserve_mail_event(
                Instant::now(),
                crate::ability::call::MailReservation::Final,
                &mut || {
                    reserved = true;
                    Ok(())
                }
            ),
            Err(TerminalCause::RouteClosed)
        ));
        assert!(!reserved);
        call.mail_make_did_not_reach();
    }
    #[cfg(mail_reviewed)]
    assert_eq!(call.mail_evidence_for_test(), (false, false));
    assert!(!call.witness().committed());
}

#[test]
fn missing_ability_worker_hooks_do_not_make_a_route_or_permission_live() {
    let call = read_only_call();
    assert!(matches!(
        call.stop_cause(),
        Some(TerminalCause::RouteClosed)
    ));

    #[cfg(any(mail_command_worker, any_app_commands_reviewed))]
    {
        assert!(call.request_identity().is_none());
        assert!(!call.ordinary_grants_live());
    }

    #[cfg(any(mail_command_worker, mail_reviewed))]
    {
        let mut reserved = false;
        let result = call.reserve_mail_event(
            Instant::now() + std::time::Duration::from_secs(60),
            crate::ability::call::MailReservation::Final,
            &mut || {
                reserved = true;
                Ok(())
            },
        );
        assert!(matches!(result, Err(TerminalCause::RouteClosed)));
        assert!(!reserved);
        assert!(!call.witness().committed());
        assert!(call.rule_save().is_none());

        call.0.state.lock().unwrap().mail_draft_possible = true;
        call.mail_make_did_not_reach();
        assert!(call.0.state.lock().unwrap().mail_draft_possible);
    }

    #[cfg(mail_reviewed)]
    {
        use crate::cingulate_client::{desk::ConsentDesk, ScriptedCingulate};
        assert_eq!(call.mail_evidence_for_test(), (false, false));
        let desk = Arc::new(ConsentDesk::new(Arc::new(ScriptedCingulate::new())));
        call.track_consent_for_test(Arc::clone(&desk), "not-a-real-ask");
        assert_eq!(Arc::strong_count(&desk), 1);
    }
}
