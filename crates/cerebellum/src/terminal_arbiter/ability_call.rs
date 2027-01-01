//! Connects ability call operations to the route's terminal decision.

use super::TerminalArbiter;
use crate::ability::call::AbilityCall;
use serde_json::Value;

#[cfg(test)]
mod defaults_tests;

pub(crate) fn unowned_ability_call(
    request: subc_protocol::Frame,
) -> std::sync::Arc<dyn AbilityCall> {
    std::sync::Arc::new(TerminalArbiter::new(request))
}

impl AbilityCall for TerminalArbiter {
    fn answered_by_cancel(&self) -> bool {
        TerminalArbiter::answered_by_cancel(self)
    }

    fn begin_own_browser_startup(&self) -> bool {
        TerminalArbiter::begin_own_browser_startup(self)
    }

    fn finish_own_browser_startup(&self, reply: Option<&Value>) {
        TerminalArbiter::finish_own_browser_startup(self, reply);
    }

    fn has_chosen(&self) -> bool {
        TerminalArbiter::has_chosen(self)
    }

    fn note_host_command(&self) {
        TerminalArbiter::note_host_command(self);
    }

    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool> {
        TerminalArbiter::watch_reply(self)
    }

    fn track_mail_command(
        &self,
        call: std::sync::Arc<cerebellum_permissions::ability_grants::mail_limit::AdmittedCall>,
        sends: bool,
    ) {
        if let Some(terminal) = TerminalArbiter::current() {
            terminal.track_mail_command(call, sends);
        }
    }

    #[cfg(ability_package_host_reviewed)]
    fn track_mail_package(
        &self,
        call: cerebellum_permissions::ability_grants::mail_limit::RecordedMail,
    ) {
        if let Some(terminal) = TerminalArbiter::current() {
            terminal.track_mail_package(call);
        }
    }

    #[cfg(ability_package_host_reviewed)]
    fn register_packaged_invocation(&self) {
        TerminalArbiter::register_packaged_invocation(self);
    }

    #[cfg(ability_package_host_reviewed)]
    fn begin_ability_block(
        &self,
        witness: cerebellum_core::dispatch_witness::DispatchWitness,
    ) -> bool {
        TerminalArbiter::begin_ability_block(self, witness)
    }

    #[cfg(ability_package_host_reviewed)]
    fn finish_ability_block(
        &self,
        body: Option<&Value>,
        progress_dispatched: bool,
        plane_dispatched: bool,
    ) -> (bool, bool) {
        TerminalArbiter::finish_ability_block(self, body, progress_dispatched, plane_dispatched)
    }

    #[cfg(ability_package_host_reviewed)]
    fn ability_launch_dispatch(&self) -> Option<bool> {
        TerminalArbiter::ability_launch_dispatch(self)
    }

    #[cfg(ability_package_host_reviewed)]
    fn scope_block(
        self: std::sync::Arc<Self>,
        block: crate::ability::call::BlockFuture,
    ) -> crate::ability::call::BlockFuture {
        Box::pin(crate::grant_enforcement::inherit(super::scope_call(
            self, block,
        )))
    }

    #[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
    fn stop_cause(&self) -> Option<cerebellum_core::call::TerminalCause> {
        TerminalArbiter::stop_cause(self)
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, module_fixtures), any_app_commands_reviewed)
    ))]
    fn request_identity(&self) -> Option<(u16, u32, u64)> {
        Some(TerminalArbiter::request_identity(self))
    }

    #[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
    fn check_mutation(
        self: std::sync::Arc<Self>,
        cutoff: tokio::time::Instant,
    ) -> Result<Box<dyn crate::ability::call::CheckedMutation>, cerebellum_core::call::MutationDenied>
    {
        Ok(Box::new(TerminalArbiter::check_mutation(self, cutoff)))
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, module_fixtures), any_app_commands_reviewed)
    ))]
    fn ordinary_grants_live(&self) -> bool {
        self.gate.ordinary_grants_live()
    }

    #[cfg(any(mail_command_worker, all(any(test, module_fixtures), mail_reviewed)))]
    fn reserve_mail_event(
        &self,
        cutoff: tokio::time::Instant,
        kind: crate::ability::call::MailReservation,
        reserve: &mut dyn FnMut() -> Result<(), crate::ability_grants::GuardRefusal>,
    ) -> Result<Result<(), crate::ability_grants::GuardRefusal>, cerebellum_core::call::TerminalCause>
    {
        use crate::ability::call::MailReservation;
        use cerebellum_core::call::TerminalCause;
        let mut state = self.state.lock().unwrap();
        if state.decided() {
            return Err(state.cause.unwrap_or(TerminalCause::RouteClosed));
        }
        if tokio::time::Instant::now() >= cutoff {
            return Err(TerminalCause::Deadline);
        }
        let reserved = reserve();
        if reserved.is_ok() {
            match kind {
                MailReservation::Final => self.witness.mark_committed(),
                MailReservation::Make => state.mail_draft_possible = true,
                MailReservation::Rule => {}
            }
        }
        Ok(reserved)
    }

    #[cfg(any(mail_command_worker, all(any(test, module_fixtures), mail_reviewed)))]
    fn mail_make_did_not_reach(&self) {
        self.state.lock().unwrap().mail_draft_possible = false;
    }

    #[cfg(any(mail_command_worker, all(any(test, module_fixtures), mail_reviewed)))]
    fn rule_save(&self) -> Option<&crate::mail_rule_save::RuleSave> {
        Some(&self.rule_save)
    }

    #[cfg(all(any(test, module_fixtures), mail_reviewed))]
    fn mail_evidence_for_test(&self) -> (bool, bool) {
        use std::sync::atomic::Ordering;

        (
            self.gate_dispatched.load(Ordering::SeqCst),
            self.witness_committed.load(Ordering::SeqCst),
        )
    }

    #[cfg(all(any(test, module_fixtures), mail_reviewed))]
    fn track_consent_for_test(
        &self,
        desk: std::sync::Arc<crate::cingulate_client::desk::ConsentDesk>,
        ask_id: &str,
    ) {
        TerminalArbiter::track_consent(self, desk, ask_id);
    }
}
