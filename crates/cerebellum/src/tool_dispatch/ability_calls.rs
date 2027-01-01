//! Connects ability handlers to the services owned by the module.

use crate::ability_use::{self, release, Ingress, KeptGrant, LookupServices, Services};
use crate::{AcceptedBindFacts, Frame, ModuleError, Planes, Value};
use std::sync::Arc;
use tokio::sync::mpsc;

use crate::ability::call::{CallNotes, NoteKey};
use crate::ability_grants::{mail_limit::RecordedMail, CommittedChange};
use crate::journal::call_records::CallRecords;

impl CallNotes for CallRecords {
    fn bind_ability_grant(&self, principal: String, key: String, grant: KeptGrant) {
        CallRecords::bind_ability_grant(self, principal, key, grant);
    }

    fn bind_mail_admission(&self, principal: String, key: String, mail: RecordedMail) {
        CallRecords::bind_mail_admission(self, principal, key, mail);
    }

    fn bind_mail_reply_policy(
        &self,
        key: &NoteKey,
        mail: &RecordedMail,
        policy: release::mail::Policy,
    ) {
        CallRecords::bind_mail_reply_policy(self, key, mail, policy);
    }

    fn keep_safe_mail_reply(&self, key: &NoteKey, mail: &RecordedMail, template: Frame) {
        CallRecords::keep_safe_mail_reply(self, key, mail, template);
    }

    fn ability_access_changed(&self, change: CommittedChange) {
        self.events.ability_access_changed(change);
    }
}

#[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
struct ModuleMoveHold {
    _hold: crate::agent_data::released::Hold,
}

#[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
impl crate::ability::call::MoveHold for ModuleMoveHold {}

impl Planes {
    pub(crate) fn ability_lookup(&self) -> LookupServices<'_> {
        LookupServices {
            catalog: self.catalog.as_deref(),
            abilities: &self.management.abilities,
        }
    }

    /// The same answer that Computer Use gives when the person has allowed it to
    /// control apps and only a restart is missing. It plans that restart.
    async fn pending_restart(&self, cancel: crate::CancelHandle) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            let plane = self.computer.as_deref().ok()?;
            let mut reply = serde_json::json!({
                "outcome": "accessibility_permission_unavailable",
                "remedy": "",
            });
            let planned = Box::pin(crate::permission_setup::restart::explain_pending_restart(
                plane,
                &self.permission_setup.restart,
                cerebellum_computer::capability::ComputerCapability::ReadState,
                &mut reply,
                &cancel,
                |permission, seen| async move {
                    self.permission_setup
                        .restart
                        .saw(self, &[(permission, seen)])
                        .await
                },
            ))
            .await;
            planned.then(|| reply["remedy"].as_str().unwrap_or_default().to_owned())
        }
        #[cfg(not(target_os = "macos"))]
        {
            drop(cancel);
            None
        }
    }

    pub(crate) fn ability_services<'a>(
        &'a self,
        frame: &'a Frame,
        facts: &'a AcceptedBindFacts,
        writer: &'a mpsc::Sender<Frame>,
    ) -> Services<'a> {
        Services {
            lookup: self.ability_lookup(),
            activity: &self.activity,
            #[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
            hold_move: Some(Box::new(|facts| {
                Box::new(ModuleMoveHold {
                    _hold: self.agent_data.extend_call(facts),
                })
            })),
            #[cfg(not(any(
                mail_command_worker,
                test,
                module_fixtures,
                organizer_changes_reviewed
            )))]
            hold_move: None,
            calls: self.calls.clone(),
            cancel_for: Box::new(|address| self.cancellations.get(address)),
            consent: &self.consent,
            consent_drain: &self.consent_drain,
            spawn_filing: super::filing_scope::spawn,
            agent_grants: self.management.agent_grants(),
            observe: Box::new(|feature, reply| {
                self.permission_setup.observe(facts, feature, || {
                    crate::permission_setup::reader_observation(feature, reply)
                });
            }),
            pending_restart: Box::new(move |cancel| Box::pin(self.pending_restart(cancel))),
            routes: self.routes.clone(),
            unowned_call: Box::new(|| {
                crate::terminal_arbiter::ability_call::unowned_ability_call(frame.clone())
            }),
            flow_consent_refusal: crate::tool_dispatch::flow_consent_refusal,
            consent_context: Box::new(move || {
                let h = &frame.header;
                crate::consent_context(self, facts, writer, h.channel, h.epoch)
            }),
            list_unknown: Box::new(move |store, catalog, agent| {
                use crate::management_dispatch::ability_access::{listed_abilities, ListView};
                listed_abilities(store, self, catalog, agent, ListView::Unknown, || {
                    crate::TerminalArbiter::current()
                        .is_none_or(|terminal| !terminal.gate.stopped())
                })
            }),
            send_stored: Box::new(move |reply| {
                Box::pin(async move {
                    crate::egress::StoredReply::try_from(reply)?
                        .send(writer, self)
                        .await
                })
            }),
            send_frame: Box::new(move |frame| Box::pin(crate::send(writer, frame))),
            build_reply,
            #[cfg(ability_package_host_reviewed)]
            invocation: Box::new(move || self.ability_invocation()),
        }
    }
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    arguments: Option<&Value>,
    ingress: Ingress<'_>,
) -> Result<(), ModuleError> {
    Box::pin(ability_use::handle(
        frame,
        facts,
        &planes.ability_services(frame, facts, writer),
        arguments,
        ingress,
    ))
    .await
}

pub(super) fn build_reply(
    (ver, channel, epoch, corr): release::ReplyAddress,
    reply: Value,
) -> Result<Frame, ModuleError> {
    crate::tool_response_frame(ver, channel, epoch, corr, reply)
}

pub(crate) async fn send_replay(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    address: (u8, u16, u32, u64),
    reply: Value,
    kept: Option<KeptGrant>,
    key: String,
) -> Result<(), ModuleError> {
    let send = |reply: release::StoredDelivery| -> release::ReplyFuture<'_> {
        Box::pin(async move {
            crate::egress::StoredReply::try_from(reply)?
                .send(writer, planes)
                .await
        })
    };
    let send_frame = |frame| -> release::ReplyFuture<'_> { Box::pin(crate::send(writer, frame)) };
    release::send_replay(
        release::Services {
            grants: planes.management.abilities.ability_grants.as_ref(),
            send: &send,
            send_frame: &send_frame,
            build_reply,
        },
        facts,
        address,
        reply,
        kept,
        key,
    )
    .await
}

pub(super) async fn send_mail_replay(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    replay: crate::journal::call_records::MailReplay,
    key: String,
) -> Result<(), ModuleError> {
    use crate::{
        ability_grants::GuardRefusal,
        journal::call_records::{principal_label, MailPayload},
    };
    use release::mail;

    let address = (ver, channel, epoch, corr);
    let key = (principal_label(facts.principal.as_ref()), key);
    let Some(store) = planes.management.abilities.ability_grants.as_ref() else {
        let safe = replay
            .policy
            .safe(GuardRefusal::MailLimitUnknown { retryable: false });
        return crate::send_tool_response(writer, ver, channel, epoch, corr, safe.body().clone())
            .await;
    };
    let deadline = crate::call_context::CALL_DEADLINE.try_with(|end| *end).ok();
    let command = replay.policy.is_command();
    let cutoff = mail::cutoff(replay.found_at, deadline, command);
    let held = tokio::select! {
        biased;
        _ = replay.mail.command_reply_invalidated(command) => Err(store.mail_refusal(replay.mail.owner())),
        held = store.hold_mail_replay(&replay.mail, cutoff) => held,
    };
    let (frame, flight) = match held {
        Err(reason) => {
            let safe = replay.mail.choose_reply(replay.policy.safe(reason));
            (
                crate::tool_response_frame(ver, channel, epoch, corr, safe.body().clone())?,
                None,
            )
        }
        Ok(flight) => {
            let calls = Arc::clone(&planes.calls);
            let recorded = replay.mail.clone();
            let lookup = key.clone();
            let fetch = tokio::task::spawn_blocking(move || {
                (
                    calls.mail_payload(&lookup, &recorded, flight.as_ref()),
                    flight,
                )
            });
            let fetched = tokio::select! {
                biased;
                _ = replay.mail.command_reply_invalidated(command) => None,
                fetched = tokio::time::timeout_at(cutoff, fetch) => fetched.ok(),
            };
            match fetched {
                Some(Ok((MailPayload::Full(reply), flight))) => {
                    let frame = if let Some(body) = reply.result() {
                        let mut result = body.get("structuredContent").cloned().unwrap_or(body);
                        crate::permission_cards::finalize_fenced_reply(
                            &mut result,
                            planes.management.agent_grants(),
                            crate::permission_cards::GrantReply::OtherConsent,
                        );
                        crate::tool_response_frame(ver, channel, epoch, corr, result)?
                    } else {
                        reply.readdressed(ver, channel, epoch, corr)
                    };
                    (frame, flight)
                }
                Some(Ok((MailPayload::Safe(safe), _))) => (
                    crate::tool_response_frame(ver, channel, epoch, corr, safe.body().clone())?,
                    None,
                ),
                Some(Ok((MailPayload::Missing, _))) => {
                    return super::send_not_retained(writer, address, replay.outcome.as_deref())
                        .await;
                }
                _ => {
                    let safe = replay
                        .mail
                        .choose_reply(replay.policy.safe(store.mail_refusal(replay.mail.owner())));
                    (
                        crate::tool_response_frame(ver, channel, epoch, corr, safe.body().clone())?,
                        None,
                    )
                }
            }
        }
    };
    let grant_precheck = if flight.is_some()
        && frame.header.ty == subc_protocol::FrameType::Response
        && !replay.policy.is_command()
    {
        if let Some(kept) = replay.kept.as_ref().cloned() {
            let owner = replay.mail.owner().to_owned();
            let planes = planes.clone();
            let check = tokio::time::timeout_at(cutoff, async move {
                kept.reconcile_for_replay(planes.ability_lookup()).await;
                tokio::task::spawn_blocking(move || {
                    kept.still_covers(planes.ability_lookup(), &owner)
                })
                .await
            })
            .await;
            match check {
                Ok(Ok(Ok(true))) => None,
                Ok(Ok(Ok(false))) => Some(GuardRefusal::GrantChanged),
                Ok(_) => Some(GuardRefusal::StoreUnavailable),
                Err(_) => Some(store.mail_refusal(replay.mail.owner())),
            }
        } else {
            None
        }
    } else {
        None
    };
    crate::egress::StoredReply {
        frame,
        check: crate::egress::Disclosure::Mail(Box::new(mail::Delivery::for_replay(
            Arc::clone(store),
            replay.mail,
            replay.policy,
            cutoff,
            replay.kept.as_ref(),
            grant_precheck,
            (planes.calls.clone(), key),
            flight,
        ))),
    }
    .send(writer, planes)
    .await
}
