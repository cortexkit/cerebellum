//! The last check of an ability reply, made as it leaves.
//!
//! A reply waits after its call finished: for the call record to be written
//! and for a place in the connection's queue. The person can turn the ability
//! off meanwhile, and once settings has confirmed that, nothing read under the
//! old permission may leave.

use std::sync::Arc;

use serde_json::Value;
use tokio::sync::mpsc;

use super::{agent, grant_required, Failure, KeptGrant, SendStored};
use crate::{
    ability_grants::AbilityGrants, egress::StoredReply, AcceptedBindFacts, Frame, ModuleError,
};

pub(crate) mod mail;

#[derive(Clone)]
pub(crate) struct DeliveryGrant {
    store: Arc<AbilityGrants>,
    agent: String,
    kept: KeptGrant,
    /// The caller and call key of the record that keeps the reply.
    record: Option<(String, String)>,
}

impl DeliveryGrant {
    /// Run `deliver` with whether the reply may still leave. No withdrawal can
    /// complete until it returns, so `deliver` must not wait.
    pub(crate) fn with_live_check<T>(&self, deliver: impl FnOnce(bool) -> T) -> T {
        self.store
            .with_current_stamp(&self.agent, &self.kept.ability, self.kept.stamp, deliver)
    }

    pub(crate) fn record(&self) -> Option<(String, String)> {
        self.record.clone()
    }
}

pub(crate) struct Services<'a, 'services> {
    pub(crate) grants: Option<&'a Arc<AbilityGrants>>,
    pub(crate) send: &'a SendStored<'services>,
}

/// Send a reply read under `kept`, or `grant_required` if that permission has
/// ended by the time the reply enters the connection's queue.
pub(crate) async fn send(
    services: Services<'_, '_>,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    address: (u8, u16, u32, u64),
    reply: Value,
    kept: KeptGrant,
    record: Option<(String, String)>,
) -> Result<(), ModuleError> {
    let Failure::Reply(mut refusal) = grant_required() else {
        unreachable!("a missing permission is a reply")
    };
    kept.progress.annotate_failure(&mut refusal);
    send_or(
        services, facts, writer, address, reply, refusal, kept, record,
    )
    .await
}

/// The same with another `refusal`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_or(
    services: Services<'_, '_>,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    reply: Value,
    refusal: Value,
    kept: KeptGrant,
    record: Option<(String, String)>,
) -> Result<(), ModuleError> {
    let refusal = crate::tool_response_frame(ver, channel, epoch, corr, refusal)?;
    let (Some(store), Some(agent)) = (services.grants, agent(facts)) else {
        return crate::send(writer, refusal).await;
    };
    let grant = DeliveryGrant {
        store: Arc::clone(store),
        agent: agent.to_owned(),
        kept,
        record,
    };
    let reply = crate::tool_response_frame(ver, channel, epoch, corr, reply)?;
    (services.send)(StoredReply::ability(reply, grant, refusal)).await
}

/// Send a kept reply again after [`super::check_delivery`] allowed it.
pub(crate) async fn send_replay(
    services: Services<'_, '_>,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    address: (u8, u16, u32, u64),
    reply: Value,
    kept: Option<KeptGrant>,
    key: String,
) -> Result<(), ModuleError> {
    let Some(kept) = kept.filter(|kept| !kept.command) else {
        let (ver, channel, epoch, corr) = address;
        return crate::send_tool_response(writer, ver, channel, epoch, corr, reply).await;
    };
    let principal = crate::journal::call_records::principal_label(facts.principal.as_ref());
    let record = Some((principal, key));
    send(services, facts, writer, address, reply, kept, record).await
}
