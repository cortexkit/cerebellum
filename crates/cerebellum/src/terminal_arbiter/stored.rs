use super::{request_id, TerminalArbiter};
use crate::egress::StoredReply;
use crate::ModuleError;
use subc_protocol::Frame;
use tokio::sync::mpsc;

pub(super) use crate::egress::StoredRelay as Relay;

pub(super) struct AdmittedCommand {
    admission: std::sync::Arc<crate::ability_grants::mail_limit::AdmittedCall>,
    sends: bool,
}

impl AdmittedCommand {
    pub(super) fn freeze_reply_watch(&self) {
        self.admission.recorded().freeze_command_reply_watch();
    }

    pub(super) fn note_possible_draft(
        &self,
        _state: &super::TerminalState,
        _reply: &mut serde_json::Value,
    ) {
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        if _state.mail_draft_possible {
            _reply["residual_message"] = serde_json::json!(true);
            _reply["message"] = serde_json::json!(
                crate::ability_use::host_command::mail::residual_warning(self.sends)
            );
        }
    }
}

impl TerminalArbiter {
    pub(crate) fn track_mail_command(
        &self,
        call: std::sync::Arc<crate::ability_grants::mail_limit::AdmittedCall>,
        sends: bool,
    ) {
        *self.admitted_mail_command.lock().unwrap() = Some(AdmittedCommand {
            admission: call,
            sends,
        });
    }

    pub(super) fn stopped_mail_reply(
        &self,
        planes: &crate::Planes,
        frame: &mut Frame,
        command: AdmittedCommand,
        deadline: tokio::time::Instant,
        pending: Option<&crate::tool_dispatch::PendingSettlement>,
    ) -> Option<crate::egress::Disclosure> {
        use crate::ability_grants::mail_limit::SafeReply;
        use crate::ability_use::release::mail;
        let store = planes.management.abilities.ability_grants.as_ref()?;
        let call = command.admission.recorded();
        let full = serde_json::from_slice::<serde_json::Value>(&frame.body).ok()?;
        let text = if self.witness.committed() {
            mail::CommandText::uncertain(command.sends)
        } else {
            mail::CommandText {
                #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
                residual_warning: (full["residual_message"] == true).then(|| {
                    crate::ability_use::host_command::mail::residual_warning(command.sends)
                }),
                ..Default::default()
            }
        };
        // The worker did not choose this reply. Take one snapshot of the rule
        // so the safe copy and its flags describe the same state.
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        let rule = self.rule_save.disclosure();
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        let full = {
            let mut full = full;
            rule.disclose(&mut full);
            full
        };
        let summary = mail::CommandSummary::from_typed_reply(&full, text, |_safe| {
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
            rule.disclose(_safe);
        });
        let policy = mail::Policy::ability(Default::default(), Some(summary));
        let safe =
            policy.safe(crate::ability_grants::GuardRefusal::MailLimitUnknown { retryable: false });
        debug_assert!(matches!(safe, SafeReply::Redacted(_)));
        let safe = call.choose_reply(safe);
        crate::egress::replace_body(
            frame,
            serde_json::to_vec(safe.body()).expect("typed Mail stop reply"),
        );
        let record: Option<(Arc<dyn crate::ability::call::CallNotes>, _)> = pending
            .and_then(|pending| pending.ticket.as_ref())
            .map(|ticket| {
                let key = ticket.identity().clone();
                let notes: Arc<dyn crate::ability::call::CallNotes> = planes.calls.clone();
                (notes, key)
            });
        if let Some((calls, key)) = &record {
            calls.bind_mail_reply_policy(key, &call, policy.clone());
        }
        Some(crate::egress::Disclosure::Mail(Box::new(mail::Delivery {
            store: store.clone(),
            call,
            cutoff: mail::cutoff(tokio::time::Instant::now(), Some(deadline), true),
            policy,
            grant: None,
            grant_precheck: None,
            record,
            activity: None,
            admission: Some(command.admission),
            replay: None,
            content_v1: false,
        })))
    }

    pub(crate) fn bind_stored_proxy(&self, writer: &mpsc::Sender<Frame>) {
        assert!(self.stored_proxy.set(writer.downgrade()).is_ok());
    }

    pub(crate) fn is_stored_proxy(&self, writer: &mpsc::Sender<Frame>) -> bool {
        self.stored_proxy
            .get()
            .and_then(mpsc::WeakSender::upgrade)
            .is_some_and(|proxy| proxy.same_channel(writer))
    }

    pub(crate) async fn relay_stored(
        &self,
        writer: &mpsc::Sender<Frame>,
        reply: StoredReply,
    ) -> Result<(), ModuleError> {
        let permit = writer
            .reserve()
            .await
            .map_err(|_| ModuleError::Message("egress channel closed".into()))?;
        assert_eq!(request_id(&self.request), request_id(&reply.frame));
        let (relay, marker) = Relay::new(reply);
        let mut state = self.state.lock().unwrap();
        if !state.decided() {
            assert!(state.stored.is_none());
            state.stored = Some(relay);
            permit.send(marker);
        }
        Ok(())
    }

    pub(super) fn accept_route_reply(&self, frame: Frame) {
        let protected = self
            .state
            .lock()
            .unwrap()
            .stored
            .as_ref()
            .is_some_and(|relay| relay.matches(&frame));
        if protected {
            // A stop that wins between this check and complete has already
            // discarded the associated body. The marker is not a stop refusal.
            self.complete(frame);
        } else if !self.complete(frame.clone()) {
            self.preserve_stop_refusal(frame);
        }
    }
}
use std::sync::Arc;
