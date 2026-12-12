//! Reconcile on bus changes and flushed prefetch replies without polling.

#[cfg(test)]
pub(super) mod test_bus;

use std::{
    future::{pending, Future},
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
};

use cortexkit_bus_client::{BucketItem, BucketWatch, BusClient, BusClientOptions, ConnectionState};
use serde_json::{json, Map, Value};
use subc_client_rs::{consumer::ConsumerOptions, SubcConsumer};
use tokio::{
    sync::{watch, Notify, Semaphore},
    task::JoinHandle,
    time::Instant,
};

use super::{reader::CHECK_READ_BUDGET, reconcile::reporting, Consumer};

const WATCH_REFUSED: &str = "ability_install_watch_refused";
static REFUSALS: AtomicU64 = AtomicU64::new(0);
type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) fn add_health_metrics(metrics: &mut Map<String, Value>) {
    metrics.insert(WATCH_REFUSED.into(), json!(REFUSALS.load(Relaxed)));
    reporting::add_health_metrics(metrics);
}

pub(crate) struct Triggers {
    retry_connection: Notify,
    flushed_prefetches: Semaphore,
}

impl Default for Triggers {
    fn default() -> Self {
        Self {
            retry_connection: Notify::new(),
            flushed_prefetches: Semaphore::new(0),
        }
    }
}

impl Triggers {
    pub(crate) fn wake_connection(&self) {
        self.retry_connection.notify_waiters();
    }

    pub(crate) fn prefetch_sent(&self) {
        self.flushed_prefetches.add_permits(1);
        self.wake_connection();
    }
}

pub(crate) struct Task(JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) fn start(consumer: Arc<Consumer>, config: &crate::ModuleConfig) -> Task {
    let path = config.connection_file_path.clone();
    let module = config.module_id.clone();
    Task(tokio::spawn(async move {
        run(&consumer, || connect_bus(path.clone(), module.clone())).await;
    }))
}

async fn connect_bus(path: PathBuf, module: String) -> Result<BusClient, ()> {
    let subc = SubcConsumer::connect(&path, ConsumerOptions::default())
        .await
        .map_err(|_| ())?;
    let options = BusClientOptions::new(module).map_err(|_| ())?;
    BusClient::connect(Arc::new(subc), options)
        .await
        .map_err(|_| ())
}

trait Bus {
    fn state(&self) -> watch::Receiver<ConnectionState>;
    fn replacements(&self) -> watch::Receiver<u64>;
    fn markers(&self) -> BoxFuture<'_, Result<Box<dyn Markers>, ()>>;
}

impl Bus for BusClient {
    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.connection_state()
    }

    fn replacements(&self) -> watch::Receiver<u64> {
        self.connection_changes()
    }

    fn markers(&self) -> BoxFuture<'_, Result<Box<dyn Markers>, ()>> {
        Box::pin(async {
            let bucket = self.bucket("entorhinal", "changes").map_err(|_| ())?;
            let watch = bucket.watch().await.map_err(|_| ())?;
            Ok(Box::new(watch) as Box<dyn Markers>)
        })
    }
}

trait Markers: Send {
    fn next_marker(&mut self) -> BoxFuture<'_, Result<Option<Marker>, ()>>;
}

impl Markers for BucketWatch {
    fn next_marker(&mut self) -> BoxFuture<'_, Result<Option<Marker>, ()>> {
        Box::pin(async {
            match self.next().await {
                Ok(BucketItem::Put { key, value, .. }) => Ok(Marker::new(&key, &value)),
                Ok(_) | Err(cortexkit_bus_client::Error::BucketReset { .. }) => Ok(None),
                Err(_) => Err(()),
            }
        })
    }
}

struct Marker {
    slot: usize,
    value: String,
}

impl Marker {
    fn new(key: &str, value: &[u8]) -> Option<Self> {
        let slot = match key {
            "catalog.install" => 0,
            "catalog.status" => 1,
            _ => return None,
        };
        let value = std::str::from_utf8(value).ok()?;
        // Include the key so equal values in different registers cannot
        // suppress a retry of an activation blocked under the other marker.
        Some(Self {
            slot,
            value: format!("{key}:{value}"),
        })
    }
}

async fn run<B: Bus, F: Future<Output = Result<B, ()>>>(
    consumer: &Consumer,
    connect: impl Fn() -> F,
) {
    // Keep consuming flush notifications even while the bus is unavailable.
    tokio::join!(watch_bus(consumer, connect), after_prefetches(consumer));
}

async fn after_prefetches(consumer: &Consumer) {
    loop {
        consumer
            .triggers
            .flushed_prefetches
            .acquire()
            .await
            .expect("prefetch queue is never closed")
            .forget();
        let _ = consumer
            .reconcile_installations(None, Instant::now() + CHECK_READ_BUDGET)
            .await;
    }
}

async fn watch_bus<B: Bus, F: Future<Output = Result<B, ()>>>(
    consumer: &Consumer,
    connect: impl Fn() -> F,
) {
    let mut processed = [None, None];
    loop {
        let mut retry = consumer.triggers.retry_connection.notified();
        if let Ok(bus) = connect().await {
            watch_connection(consumer, &bus, &mut processed).await;
            // A trigger from before the established connection ended does not
            // authorize another dial after terminal credential failure.
            retry = consumer.triggers.retry_connection.notified();
        }
        REFUSALS.fetch_add(1, Relaxed);
        retry.await;
    }
}

async fn watch_connection(
    consumer: &Consumer,
    bus: &impl Bus,
    processed: &mut [Option<String>; 2],
) {
    let mut state = bus.state();
    let mut replacements = bus.replacements();
    loop {
        let connected = *state.borrow_and_update() == ConnectionState::Connected;
        replacements.borrow_and_update();
        let mut reports = connected
            .then(|| consumer.installations().map(reporting::Connection::new))
            .flatten();
        let mut watch = if connected {
            let _ = consumer
                .reconcile_installations(None, Instant::now() + CHECK_READ_BUDGET)
                .await;
            // Reopen the watch to replay the latest marker even if the SDK
            // already delivered its revision before a failed reconcile.
            bus.markers()
                .await
                .inspect_err(|()| {
                    REFUSALS.fetch_add(1, Relaxed);
                })
                .ok()
        } else {
            None
        };
        loop {
            let delivery = tokio::select! {
                biased;
                change = replacements.changed() => {
                    if change.is_err() { return; }
                    break;
                }
                change = state.changed() => {
                    if change.is_err() { return; }
                    break;
                }
                () = reporting::Connection::ready(reports.as_ref()) => {
                    if let Some(reports) = &mut reports {
                        reports.drain(consumer).await;
                    }
                    continue;
                }
                delivery = next_marker(&mut watch) => delivery,
            };
            match delivery {
                Ok(Some(Marker { slot, value })) if processed[slot].as_ref() != Some(&value) => {
                    if consumer
                        .reconcile_installations(Some(&value), Instant::now() + CHECK_READ_BUDGET)
                        .await
                        .is_ok()
                    {
                        processed[slot] = Some(value);
                    }
                }
                Ok(_) => {}
                Err(()) => {
                    REFUSALS.fetch_add(1, Relaxed);
                    watch = None;
                }
            }
        }
    }
}

async fn next_marker(watch: &mut Option<Box<dyn Markers>>) -> Result<Option<Marker>, ()> {
    match watch {
        Some(watch) => watch.next_marker().await,
        None => pending().await,
    }
}
