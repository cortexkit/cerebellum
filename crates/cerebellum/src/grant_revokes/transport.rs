#[cfg(not(test))]
use std::sync::Arc;

#[cfg(not(test))]
use crate::module_runtime::shared_bus::SharedBus;
#[cfg(not(test))]
use cortexkit_bus_client::{BusClient, ConnectionState, EventDelivery, EventItem, EventReader};
use cortexkit_bus_naming::EventSubject;
use sha2::{Digest, Sha256};

use super::*;

#[cfg(test)]
mod tests;

#[cfg(not(test))]
const DURABLE: &str = "m_cerebellum_revokes";
const IN_EVENT: &str = "grant_revoke";
const OUT_EVENT: &str = "grant_revoke_applied";

#[cfg(not(test))]
pub(crate) struct Running(tokio::task::JoinHandle<()>);

#[cfg(not(test))]
impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(not(test))]
pub(crate) fn start(bus: Arc<SharedBus>, planes: Planes) -> Running {
    planes.management.agent_grants().revoke_drain.begin();
    Running(tokio::spawn(run(Bus(bus), planes, &GAUGES)))
}

#[cfg(not(test))]
struct Bus(Arc<SharedBus>);

#[cfg(not(test))]
impl Transport for Bus {
    fn open(&self, deadline: Instant) -> OpenReader<'_> {
        Box::pin(async move {
            let client = tokio::time::timeout_at(deadline, self.0.acquire())
                .await
                .map_err(|_| Failure::Connection)?
                .map_err(|()| Failure::Connection)?;
            let events = tokio::time::timeout_at(deadline, client.event_reader(DURABLE))
                .await
                .map_err(|_| failure(&client))?
                .map_err(|_| failure(&client))?;
            Ok(Box::new(Subscription { client, events }) as Box<dyn Reader>)
        })
    }
}

#[cfg(not(test))]
fn failure(client: &BusClient) -> Failure {
    if *client.connection_state().borrow() == ConnectionState::Connected
        && client.connection_changes().has_changed().is_ok()
    {
        Failure::Reader
    } else {
        Failure::Connection
    }
}

#[cfg(not(test))]
struct Subscription {
    client: Arc<BusClient>,
    events: EventReader,
}

#[cfg(not(test))]
impl Reader for Subscription {
    fn failure(&self) -> Failure {
        failure(&self.client)
    }

    fn empty(&mut self) -> BusFuture<'_, bool> {
        Box::pin(async {
            // ckbus provisions this durable with the literal revoke subject.
            // The counts rely on that filter; each delivery is checked again.
            self.events
                .pending()
                .await
                .map(|pending| pending.is_drained())
                .map_err(|_| ())
        })
    }

    fn next(&mut self) -> BusFuture<'_, Box<dyn Delivery>> {
        Box::pin(async {
            let item = self.events.next().await.map_err(|_| ())?;
            Ok(Box::new(BusDelivery(item)) as Box<dyn Delivery>)
        })
    }

    fn confirm<'a>(&'a mut self, confirmation: &'a Confirmation) -> BusFuture<'a, ()> {
        Box::pin(async move {
            publish_confirmation(confirmation, async |event| {
                self.client
                    .publish_event(
                        event.name,
                        event.version,
                        Some(event.reader),
                        &event.id,
                        event.bytes,
                    )
                    .await
                    .map(|_| ())
                    .map_err(|_| ())
            })
            .await
        })
    }
}

struct ConfirmationEvent {
    name: &'static str,
    version: u32,
    reader: &'static str,
    id: String,
    bytes: Vec<u8>,
}

async fn publish_confirmation(
    confirmation: &Confirmation,
    publish: impl AsyncFnOnce(ConfirmationEvent) -> BusResult<()>,
) -> BusResult<()> {
    publish(ConfirmationEvent {
        name: OUT_EVENT,
        version: 1,
        reader: "cingulate",
        id: format!(
            "{OUT_EVENT}:{:x}",
            Sha256::digest(confirmation.revoke_id.as_bytes())
        ),
        bytes: serde_json::to_vec(confirmation).map_err(|_| ())?,
    })
    .await
}

fn exact_revoke_subject(subject: &EventSubject) -> bool {
    subject.module == "cingulate"
        && subject.event == IN_EVENT
        && subject.version == 1
        && subject.reader.as_deref() == Some("cerebellum")
}

fn decode_revoke(subject: &EventSubject, body: &[u8]) -> Option<Revoke> {
    exact_revoke_subject(subject)
        .then(|| Revoke::decode(body))
        .flatten()
}

#[cfg(not(test))]
struct BusDelivery(EventItem);

#[cfg(not(test))]
impl BusDelivery {
    fn exact(&self) -> Option<&EventDelivery> {
        let EventItem::Delivery(delivery) = &self.0 else {
            return None;
        };
        exact_revoke_subject(&delivery.subject).then_some(delivery)
    }
}

#[cfg(not(test))]
impl Delivery for BusDelivery {
    fn revoke(&self) -> Option<Revoke> {
        let EventItem::Delivery(delivery) = &self.0 else {
            return None;
        };
        decode_revoke(&delivery.subject, &delivery.body)
    }

    fn unread_id(&self) -> Option<String> {
        mark::unread_id(&self.exact()?.body)
    }

    fn ack(&self) -> BusFuture<'_, ()> {
        Box::pin(async { self.exact().ok_or(())?.ack().await.map_err(|_| ()) })
    }

    fn term(&self) -> BusFuture<'_, ()> {
        Box::pin(async {
            match &self.0 {
                EventItem::Delivery(delivery) => delivery.term().await.map_err(|_| ()),
                EventItem::Malformed(delivery) => delivery.term().await.map_err(|_| ()),
                _ => Err(()),
            }
        })
    }
}
