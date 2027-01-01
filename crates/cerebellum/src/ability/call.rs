//! Call operations used by ability invocations and their host commands.

use std::sync::Arc;

use cerebellum_core::call::{Call, MutationDenied, TerminalCause};
use cerebellum_permissions::ability_grants::mail_limit;

#[cfg(test)]
pub(crate) mod for_tests;

tokio::task_local! {
    pub(crate) static ABILITY_CALL: Arc<dyn AbilityCall>;
}

#[cfg(ability_package_host_reviewed)]
pub(crate) type BlockFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = crate::ability_runtime::BlockReply> + Send>>;

#[cfg(any(mail_command_worker, mail_reviewed))]
#[cfg_attr(
    not(any(mail_command_worker, test)),
    allow(dead_code, reason = "no Mail worker can reserve in this build")
)]
pub(crate) enum MailReservation {
    Make,
    Final,
    Rule,
}

/// A pending mark from a particular call, which may instead be discarded.
#[cfg_attr(
    not(any(mail_command_worker, test, organizer_changes_reviewed)),
    allow(dead_code, reason = "unreviewed builds do not run change workers")
)]
pub(crate) trait CheckedMutation: Send {
    fn begin(
        self: Box<Self>,
        cutoff: tokio::time::Instant,
    ) -> Result<(), cerebellum_core::call::MutationDenied>;
}

/// Keeps an admitted call counted on this computer until its worker finishes.
#[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
pub(crate) trait MoveHold: Send + Sync {}

pub(crate) type NoteKey = (String, String);

/// Writes about an already admitted call. The module owns the record and its
/// lock; an ability supplies only the facts it learned while serving it.
pub(crate) trait CallNotes:
    cerebellum_permissions::cingulate_client::desk::CardRecords
{
    fn bind_ability_grant(
        &self,
        principal: String,
        key: String,
        grant: crate::ability_use::KeptGrant,
    );
    fn bind_mail_admission(
        &self,
        principal: String,
        key: String,
        mail: cerebellum_permissions::ability_grants::mail_limit::RecordedMail,
    );
    fn bind_mail_reply_policy(
        &self,
        key: &NoteKey,
        mail: &cerebellum_permissions::ability_grants::mail_limit::RecordedMail,
        policy: crate::ability_use::release::mail::Policy,
    );
    fn keep_safe_mail_reply(
        &self,
        key: &NoteKey,
        mail: &cerebellum_permissions::ability_grants::mail_limit::RecordedMail,
        template: subc_protocol::Frame,
    );
    fn ability_access_changed(
        &self,
        change: cerebellum_permissions::ability_grants::CommittedChange,
    );
}

pub(crate) trait AbilityCall: Call {
    fn answered_by_cancel(&self) -> bool;
    fn begin_own_browser_startup(&self) -> bool;
    fn finish_own_browser_startup(&self, reply: Option<&serde_json::Value>);
    fn has_chosen(&self) -> bool;
    fn note_host_command(&self);
    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool>;
    fn track_mail_command(&self, call: Arc<mail_limit::AdmittedCall>, sends: bool);

    #[cfg(ability_package_host_reviewed)]
    fn track_mail_package(&self, call: mail_limit::RecordedMail);

    #[cfg(ability_package_host_reviewed)]
    fn register_packaged_invocation(&self);
    #[cfg(ability_package_host_reviewed)]
    fn begin_ability_block(
        &self,
        witness: cerebellum_core::dispatch_witness::DispatchWitness,
    ) -> bool;
    #[cfg(ability_package_host_reviewed)]
    fn finish_ability_block(
        &self,
        body: Option<&serde_json::Value>,
        progress_dispatched: bool,
        plane_dispatched: bool,
    ) -> (bool, bool);
    #[cfg(ability_package_host_reviewed)]
    fn ability_launch_dispatch(&self) -> Option<bool>;
    #[cfg(ability_package_host_reviewed)]
    fn scope_block(self: Arc<Self>, block: BlockFuture) -> BlockFuture;

    // Missing worker hooks report a closed route or no evidence; they never
    // reserve work or treat the call as live.
    #[cfg_attr(
        not(any(mail_command_worker, test, organizer_changes_reviewed)),
        allow(dead_code, reason = "no change worker reads stop causes")
    )]
    fn stop_cause(&self) -> Option<TerminalCause> {
        Some(TerminalCause::RouteClosed)
    }
    #[cfg(any(mail_command_worker, any_app_commands_reviewed))]
    #[cfg_attr(
        not(any(mail_command_worker, test)),
        allow(dead_code, reason = "no worker needs the call identity")
    )]
    fn request_identity(&self) -> Option<(u16, u32, u64)> {
        None
    }
    /// A caller with no mutation check cannot reserve or start work.
    #[cfg_attr(
        not(any(mail_command_worker, test, organizer_changes_reviewed)),
        allow(dead_code, reason = "unreviewed builds do not run change workers")
    )]
    fn check_mutation(
        self: Arc<Self>,
        _cutoff: tokio::time::Instant,
    ) -> Result<Box<dyn CheckedMutation>, MutationDenied> {
        Err(MutationDenied::Stopped)
    }
    #[cfg(any(mail_command_worker, any_app_commands_reviewed))]
    #[cfg_attr(
        not(any(mail_command_worker, test)),
        allow(dead_code, reason = "no worker needs command grant liveness")
    )]
    fn ordinary_grants_live(&self) -> bool {
        false
    }
    #[cfg(any(mail_command_worker, mail_reviewed))]
    #[cfg_attr(
        not(any(mail_command_worker, test)),
        allow(dead_code, reason = "no Mail worker can reserve in this build")
    )]
    fn reserve_mail_event(
        &self,
        _cutoff: tokio::time::Instant,
        _kind: MailReservation,
        _reserve: &mut dyn FnMut() -> Result<(), crate::ability_grants::GuardRefusal>,
    ) -> Result<Result<(), crate::ability_grants::GuardRefusal>, TerminalCause> {
        Err(TerminalCause::RouteClosed)
    }
    #[cfg(any(mail_command_worker, mail_reviewed))]
    #[cfg_attr(
        not(any(mail_command_worker, test)),
        allow(dead_code, reason = "no Mail worker can create a draft in this build")
    )]
    fn mail_make_did_not_reach(&self) {}
    #[cfg(any(mail_command_worker, mail_reviewed))]
    #[cfg_attr(
        not(any(mail_command_worker, test)),
        allow(dead_code, reason = "no Mail worker can save a rule in this build")
    )]
    fn rule_save(&self) -> Option<&cerebellum_ability_service::mail_rule_save::RuleSave> {
        None
    }
    #[cfg(mail_reviewed)]
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the module only inspects Mail evidence in tests")
    )]
    fn mail_evidence_for_test(&self) -> (bool, bool) {
        (false, false)
    }
    #[cfg(mail_reviewed)]
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the module only calls this consent hook in tests")
    )]
    fn track_consent_for_test(
        &self,
        _desk: Arc<crate::cingulate_client::desk::ConsentDesk>,
        _ask_id: &str,
    ) {
    }
}
