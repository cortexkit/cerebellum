//! The last check of an ability reply, made as it leaves.
//!
//! A reply waits after its call finished: for the call record to be written
//! and for a place in the connection's queue. The person can turn the ability
//! off meanwhile, and once settings has confirmed that, nothing read under the
//! old permission may leave.

use std::sync::Arc;

use cerebellum_core::{identity::AcceptedBindFacts, runtime::error::ModuleError};
use cerebellum_permissions::ability_grants::AbilityGrants;
use serde_json::Value;
use subc_protocol::Frame;

use super::{agent, grant_required, Failure, KeptGrant};

pub mod mail;

pub type ReplyAddress = (u8, u16, u32, u64);
pub type BuildReply = fn(ReplyAddress, Value) -> Result<Frame, ModuleError>;
pub type ReplyFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ModuleError>> + Send + 'a>>;
pub type SendStored<'a> = dyn Fn(StoredDelivery) -> ReplyFuture<'a> + Send + Sync + 'a;
pub type SendFrame<'a> = dyn Fn(Frame) -> ReplyFuture<'a> + Send + Sync + 'a;

/// A prepared reply and the check the module must make at enqueue.
pub struct StoredDelivery {
    pub(crate) frame: Frame,
    pub(crate) check: DeliveryCheck,
}

impl StoredDelivery {
    pub fn into_parts(self) -> (Frame, DeliveryCheck) {
        (self.frame, self.check)
    }

    /// Assigned content must not be sent without its dedicated check.
    #[cfg(not(mail_source_reviewed))]
    pub fn into_unassigned_parts(self) -> Result<(Frame, UnassignedCheck), AssignedEgressClosed> {
        let check = match self.check {
            DeliveryCheck::Ability { grant, fallback } => {
                UnassignedCheck::Ability { grant, fallback }
            }
            DeliveryCheck::Mail(mail) => UnassignedCheck::Mail(mail),
            #[cfg(any(test, ability_fixtures))]
            DeliveryCheck::AssignedMail(_) => return Err(AssignedEgressClosed),
        };
        Ok((self.frame, check))
    }
}

#[cfg(not(mail_source_reviewed))]
#[derive(Debug)]
pub struct AssignedEgressClosed;

#[cfg(not(mail_source_reviewed))]
pub enum UnassignedCheck {
    Ability {
        grant: DeliveryGrant,
        fallback: Frame,
    },
    Mail(Box<mail::Delivery>),
}

pub enum DeliveryCheck {
    Ability {
        grant: DeliveryGrant,
        fallback: Frame,
    },
    Mail(Box<mail::Delivery>),
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    AssignedMail(Box<crate::mail_address::source::tool::Delivery>),
}

#[derive(Clone)]
pub struct DeliveryGrant {
    store: Arc<AbilityGrants>,
    agent: String,
    kept: KeptGrant,
    /// The caller and call key of the record that keeps the reply.
    record: Option<(String, String)>,
}

impl DeliveryGrant {
    /// Run `deliver` with whether the reply may still leave. No withdrawal can
    /// complete until it returns, so `deliver` must not wait.
    pub fn with_live_check<T>(&self, deliver: impl FnOnce(bool) -> T) -> T {
        self.store
            .with_current_stamp(&self.agent, &self.kept.ability, self.kept.stamp, deliver)
    }

    pub fn record(&self) -> Option<(String, String)> {
        self.record.clone()
    }
}

pub struct Services<'a, 'services> {
    pub grants: Option<&'a Arc<AbilityGrants>>,
    pub send: &'a SendStored<'services>,
    pub send_frame: &'a SendFrame<'services>,
    pub build_reply: BuildReply,
}

/// Send a reply read under `kept`, or `grant_required` if that permission has
/// ended by the time the reply enters the connection's queue.
pub(crate) async fn send(
    services: Services<'_, '_>,
    facts: &AcceptedBindFacts,
    address: ReplyAddress,
    reply: Value,
    kept: KeptGrant,
    record: Option<(String, String)>,
) -> Result<(), ModuleError> {
    let Failure::Reply(mut refusal) = grant_required() else {
        unreachable!("a missing permission is a reply")
    };
    kept.progress.annotate_failure(&mut refusal);
    send_or(services, facts, address, reply, refusal, kept, record).await
}

/// The same with another `refusal`.
pub(crate) async fn send_or(
    services: Services<'_, '_>,
    facts: &AcceptedBindFacts,
    address: ReplyAddress,
    reply: Value,
    refusal: Value,
    kept: KeptGrant,
    record: Option<(String, String)>,
) -> Result<(), ModuleError> {
    let refusal = (services.build_reply)(address, refusal)?;
    let (Some(store), Some(agent)) = (services.grants, agent(facts)) else {
        return (services.send_frame)(refusal).await;
    };
    let grant = DeliveryGrant {
        store: Arc::clone(store),
        agent: agent.to_owned(),
        kept,
        record,
    };
    let frame = (services.build_reply)(address, reply)?;
    (services.send)(StoredDelivery {
        frame,
        check: DeliveryCheck::Ability {
            grant,
            fallback: refusal,
        },
    })
    .await
}

/// Send a kept reply again after [`super::check_delivery`] allowed it.
pub async fn send_replay(
    services: Services<'_, '_>,
    facts: &AcceptedBindFacts,
    address: ReplyAddress,
    reply: Value,
    kept: Option<KeptGrant>,
    key: String,
) -> Result<(), ModuleError> {
    let Some(kept) = kept.filter(|kept| !kept.command) else {
        let frame = (services.build_reply)(address, reply)?;
        return (services.send_frame)(frame).await;
    };
    let principal = cerebellum_core::call::principal_label(facts.principal.as_ref());
    let record = Some((principal, key));
    send(services, facts, address, reply, kept, record).await
}
