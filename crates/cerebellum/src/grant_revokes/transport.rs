use std::{path::PathBuf, sync::Arc};

use async_nats::jetstream::{self, consumer::pull};
use cortexkit_bus_client::{BusClient, BusClientOptions, EventDelivery, EventItem, EventReader};
use cortexkit_bus_naming::AccountNames;
use sha2::{Digest, Sha256};
use subc_client_rs::{consumer::ConsumerOptions, SubcConsumer};

use super::*;

const DURABLE: &str = "m_cerebellum_revokes";
const IN_EVENT: &str = "grant_revoke";
const OUT_EVENT: &str = "grant_revoke_applied";

pub(crate) struct Running(tokio::task::JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) fn start(connection_file: PathBuf, planes: Planes) -> Running {
    planes.management.agent_grants().revoke_drain.begin();
    Running(tokio::spawn(run(Bus(connection_file), planes, &GAUGES)))
}

struct Bus(PathBuf);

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

struct Subscription {
    client: BusClient,
    events: EventReader,
    names: AccountNames,
}

impl Reader for Subscription {
    fn empty(&mut self) -> BusFuture<'_, bool> {
        Box::pin(async {
            let subject = self
                .names
                .event_subject_with_reader("cingulate", IN_EVENT, 1, "cerebellum")
                .map_err(|_| ())?;
            // EventReader owns pulling and rebinding. It does not expose the
            // durable's counts, so read its info without creating a consumer.
            let consumer = jetstream::new(self.client.connection().client())
                .get_consumer_from_stream::<pull::Config, _, _>(
                    DURABLE,
                    &self.names.streams().event,
                )
                .await
                .map_err(|_| ())?;
            let info = consumer.cached_info();
            let config = &info.config;
            let filters = config.filter_subjects.iter().map(String::as_str).chain(
                (!config.filter_subject.is_empty()).then_some(config.filter_subject.as_str()),
            );
            if !filters.eq([subject.as_str()]) {
                return Err(());
            }
            Ok(info.num_pending == 0 && info.num_ack_pending == 0)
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
            let bytes = serde_json::to_vec(confirmation).map_err(|_| ())?;
            let id = format!(
                "{OUT_EVENT}:{:x}",
                Sha256::digest(confirmation.revoke_id.as_bytes())
            );
            self.client
                .publish_event(OUT_EVENT, 1, Some("cingulate"), &id, bytes)
                .await
                .map(|_| ())
                .map_err(|_| ())
        })
    }
}

struct BusDelivery(EventItem);

impl BusDelivery {
    fn exact(&self) -> Option<&EventDelivery> {
        let EventItem::Delivery(delivery) = &self.0 else {
            return None;
        };
        let subject = &delivery.subject;
        (subject.module == "cingulate"
            && subject.event == IN_EVENT
            && subject.version == 1
            && subject.reader.as_deref() == Some("cerebellum"))
        .then_some(delivery)
    }
}

impl Delivery for BusDelivery {
    fn body(&self) -> Option<&[u8]> {
        self.exact().map(|delivery| delivery.body.as_ref())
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
