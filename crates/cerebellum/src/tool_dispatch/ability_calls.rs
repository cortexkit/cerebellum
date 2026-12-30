//! Connects ability handlers to the services owned by the module.

use crate::ability_use::{self, release, Ingress, KeptGrant, LookupServices, Services};
use crate::{AcceptedBindFacts, Frame, ModuleError, Planes, Value};
use tokio::sync::mpsc;

impl Planes {
    pub(crate) fn ability_lookup(&self) -> LookupServices<'_> {
        LookupServices {
            catalog: self.catalog.as_deref(),
            abilities: &self.management.abilities,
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
            #[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
            agent_data: &self.agent_data,
            calls: &self.calls,
            cancellations: &self.cancellations,
            consent: &self.consent,
            consent_drain: &self.consent_drain,
            mail_address: &self.mail_address,
            #[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
            agent_grants: self.management.agent_grants(),
            permission_setup: &self.permission_setup,
            routes: &self.routes,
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
            send_stored: Box::new(move |reply| Box::pin(reply.send(writer, self))),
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
        writer,
        facts,
        &planes.ability_services(frame, facts, writer),
        arguments,
        ingress,
    ))
    .await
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
    let send = |reply: crate::egress::StoredReply| -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), ModuleError>> + Send + '_>,
    > { Box::pin(reply.send(writer, planes)) };
    release::send_replay(
        release::Services {
            grants: planes.management.abilities.ability_grants.as_ref(),
            send: &send,
        },
        facts,
        writer,
        address,
        reply,
        kept,
        key,
    )
    .await
}
