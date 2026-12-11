#[cfg(not(test))]
use std::{path::PathBuf, sync::Arc};

use async_nats::jetstream::{self, consumer::pull};
#[cfg(not(test))]
use cortexkit_bus_client::{BusClient, BusClientOptions, EventDelivery, EventItem, EventReader};
use cortexkit_bus_naming::{AccountNames, EventSubject};
use sha2::{Digest, Sha256};
#[cfg(not(test))]
use subc_client_rs::{consumer::ConsumerOptions, SubcConsumer};

use super::*;

#[cfg(test)]
mod tests;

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
pub(crate) fn start(connection_file: PathBuf, planes: Planes) -> Running {
    planes.management.agent_grants().revoke_drain.begin();
    Running(tokio::spawn(run(Bus(connection_file), planes, &GAUGES)))
}

#[cfg(not(test))]
struct Bus(PathBuf);

#[cfg(not(test))]
impl Transport for Bus {
    fn open(&self) -> BusFuture<'_, Box<dyn Reader>> {
        Box::pin(async {
            let subc = SubcConsumer::connect(&self.0, ConsumerOptions::default())
                .await
                .map_err(|_| ())?;
            let options = BusClientOptions::new("cerebellum").map_err(|_| ())?;
            let client = BusClient::connect(Arc::new(subc), options)
                .await
                .map_err(|_| ())?;
            let events = client.event_reader(DURABLE).await.map_err(|_| ())?;
            let names = AccountNames::derive(client.acct()).map_err(|_| ())?;
            Ok(Box::new(Subscription {
                client,
                events,
                names,
            }) as Box<dyn Reader>)
        })
    }
}

#[cfg(not(test))]
struct Subscription {
    client: BusClient,
    events: EventReader,
    names: AccountNames,
}

#[cfg(not(test))]
impl Reader for Subscription {
    fn empty(&mut self) -> BusFuture<'_, bool> {
        Box::pin(async {
            // Replace this probe with EventReader::pending() once the pinned
            // bus client exposes the fresh counts and filter.
            probe_empty(
                &jetstream::new(self.client.connection().client()),
                &self.names,
            )
            .await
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

async fn probe_empty(bus: &jetstream::Context, names: &AccountNames) -> BusResult<bool> {
    let subject = names
        .event_subject_with_reader("cingulate", IN_EVENT, 1, "cerebellum")
        .map_err(|_| ())?;
    let consumer = bus
        .get_consumer_from_stream::<pull::Config, _, _>(DURABLE, &names.streams().event)
        .await
        .map_err(|_| ())?;
    let info = consumer.cached_info();
    let config = &info.config;
    let filters = config
        .filter_subjects
        .iter()
        .map(String::as_str)
        .chain((!config.filter_subject.is_empty()).then_some(config.filter_subject.as_str()));
    if !filters.eq([subject.as_str()]) {
        return Err(());
    }
    Ok(info.num_pending == 0 && info.num_ack_pending == 0)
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
