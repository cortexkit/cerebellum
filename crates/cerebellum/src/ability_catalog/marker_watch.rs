//! Reconcile on markers and flushed prefetch replies, with timed reads when unwatched.

#[cfg(test)]
pub(super) mod test_bus;

use std::{
    future::{pending, Future},
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::Duration,
};

#[cfg(not(test))]
use cortexkit_bus_client::{BucketItem, BucketWatch, BusClient};
use cortexkit_bus_client::{ConnectionState, Error as BusError};
use serde_json::{json, Map, Value};
#[cfg(not(test))]
use tokio::task::JoinHandle;
use tokio::{
    sync::{watch, Notify, Semaphore},
    time::{sleep, sleep_until, Instant},
};

use super::{
    reader::CHECK_READ_BUDGET,
    reconcile::{reporting, Failure, LEGACY_REMOVAL_GRACE},
    Consumer,
};
#[cfg(not(test))]
use crate::module_runtime::shared_bus::SharedBus;

const WATCH_REFUSED: &str = "ability_install_watch_refused";
const RETRY_DELAY: Duration = Duration::from_secs(30);
static REFUSALS: AtomicU64 = AtomicU64::new(0);
static LAST_REFUSAL: Mutex<Option<WatchRefusal>> = Mutex::new(None);
type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

struct WatchRefusal {
    method: &'static str,
    code: String,
}

impl WatchRefusal {
    fn new(method: &'static str, error: BusError) -> Self {
        // Keep the SDK error category or refusal code, never the diagnostic text.
        let code = match error {
            BusError::Refused(code) | BusError::RouteRefused { code, .. } => code,
            BusError::BucketNotDeclared { .. } => "BucketNotDeclared".into(),
            BusError::BucketNotReadable { .. } => "BucketNotReadable".into(),
            BusError::HubNotGranted => "HubNotGranted".into(),
            BusError::HubUnavailable(_) => "HubUnavailable".into(),
            BusError::Naming(_) => "Naming".into(),
            BusError::Nats(_) => "Nats".into(),
            BusError::Transport(_) => "Transport".into(),
            BusError::WatchCapacity { .. } => "WatchCapacity".into(),
            _ => "BusError".into(),
        };
        Self { method, code }
    }
}

#[cfg(test)]
tokio::task_local! {
    static TEST_LAST_REFUSAL: std::cell::RefCell<Option<WatchRefusal>>;
}

fn with_last_refusal<T>(use_detail: impl FnOnce(&mut Option<WatchRefusal>) -> T) -> T {
    #[cfg(test)]
    if TEST_LAST_REFUSAL.try_with(|_| ()).is_ok() {
        return TEST_LAST_REFUSAL.with(|detail| use_detail(&mut detail.borrow_mut()));
    }
    use_detail(
        &mut LAST_REFUSAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

pub(crate) fn add_health_metrics(metrics: &mut Map<String, Value>, consumer: Option<&Consumer>) {
    metrics.insert(WATCH_REFUSED.into(), json!(REFUSALS.load(Relaxed)));
    metrics.insert(
        "ability_install_fallback_active".into(),
        json!(consumer.is_some_and(|consumer| *consumer.triggers.fallback_active.borrow())),
    );
    let detail = with_last_refusal(|last| {
        last.as_ref()
            .map(|last| json!({"method": last.method, "code": last.code}))
    });
    if let Some(detail) = detail {
        metrics.insert("ability_install_watch_last_refusal".into(), detail);
    }
    reporting::add_health_metrics(metrics);
}

pub(crate) struct Triggers {
    retry_connection: Notify,
    flushed_prefetches: Semaphore,
    fallback_active: watch::Sender<bool>,
}

impl Default for Triggers {
    fn default() -> Self {
        Self {
            retry_connection: Notify::new(),
            flushed_prefetches: Semaphore::new(0),
            fallback_active: watch::Sender::new(false),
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

    fn set_fallback_active(&self, active: bool) {
        self.fallback_active
            .send_if_modified(|previous| std::mem::replace(previous, active) != active);
    }
}

#[cfg(not(test))]
pub(crate) struct Task(JoinHandle<()>);

#[cfg(not(test))]
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(not(test))]
pub(crate) fn start(consumer: Arc<Consumer>, bus: Arc<SharedBus>) -> Task {
    Task(tokio::spawn(async move {
        run(&consumer, || bus.acquire()).await;
    }))
}

trait Bus {
    fn state(&self) -> watch::Receiver<ConnectionState>;
    fn replacements(&self) -> watch::Receiver<u64>;
    fn markers(&self) -> BoxFuture<'_, Result<Box<dyn Markers>, WatchRefusal>>;
}

#[cfg(not(test))]
impl Bus for Arc<BusClient> {
    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.connection_state()
    }

    fn replacements(&self) -> watch::Receiver<u64> {
        self.connection_changes()
    }

    fn markers(&self) -> BoxFuture<'_, Result<Box<dyn Markers>, WatchRefusal>> {
        Box::pin(async {
            let bucket = self
                .bucket("entorhinal", "changes")
                .map_err(|error| WatchRefusal::new("bucket", error))?;
            let watch = bucket
                .watch()
                .await
                .map_err(|error| WatchRefusal::new("bucket.watch", error))?;
            Ok(Box::new(watch) as Box<dyn Markers>)
        })
    }
}

trait Markers: Send {
    fn next_marker(&mut self) -> BoxFuture<'_, Result<Option<Marker>, WatchRefusal>>;
}

#[cfg(not(test))]
impl Markers for BucketWatch {
    fn next_marker(&mut self) -> BoxFuture<'_, Result<Option<Marker>, WatchRefusal>> {
        Box::pin(async {
            match self.next().await {
                Ok(BucketItem::Put { key, value, .. }) => Ok(Marker::new(&key, &value)),
                Ok(_) | Err(BusError::BucketReset { .. }) => Ok(None),
                Err(error) => Err(WatchRefusal::new("bucket_watch.next", error)),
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
    let _fallback = FallbackStatus(&consumer.triggers);
    consumer.triggers.set_fallback_active(true);
    // Both timed fallback and local triggers are independent of bus availability.
    tokio::join!(
        watch_bus(consumer, connect),
        after_local_triggers(consumer),
        fallback_reads(consumer),
    );
}

struct FallbackStatus<'a>(&'a Triggers);

impl Drop for FallbackStatus<'_> {
    fn drop(&mut self) {
        self.0.set_fallback_active(false);
    }
}

async fn fallback_reads(consumer: &Consumer) {
    let mut active = consumer.triggers.fallback_active.subscribe();
    // Re-read what is active after the legacy removal grace, even with a healthy watch.
    // After that, only downtime starts a fallback timer.
    sleep(LEGACY_REMOVAL_GRACE).await;
    let _ = refresh(consumer).await;
    loop {
        if active.wait_for(|active| *active).await.is_err() {
            return;
        }
        let elapsed = tokio::select! {
            biased;
            _ = active.wait_for(|active| !active) => false,
            () = sleep(RETRY_DELAY) => true,
        };
        if elapsed {
            let _ = refresh(consumer).await;
        }
    }
}

async fn refresh(consumer: &Consumer) -> Result<(), Failure> {
    consumer
        .reconcile_installations(None, Instant::now() + CHECK_READ_BUDGET)
        .await
}

async fn after_local_triggers(consumer: &Consumer) {
    loop {
        let deferred = tokio::select! {
            permit = consumer.triggers.flushed_prefetches.acquire() => {
                permit.expect("prefetch queue is never closed").forget();
                false
            }
            () = copy_retry_ready(consumer) => true,
        };
        if refresh(consumer).await.is_err() && deferred {
            consumer
                .installations()
                .expect("a deferred retry requires a reconciler")
                .back_off_copy_retry(Instant::now() + RETRY_DELAY);
        }
    }
}

async fn copy_retry_ready(consumer: &Consumer) {
    match consumer.installations() {
        Some(installations) => installations.wait_for_copy_retry().await,
        None => pending().await,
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
            consumer.triggers.set_fallback_active(true);
            // A trigger from before the established connection ended does not
            // authorize another dial after terminal credential failure.
            retry = consumer.triggers.retry_connection.notified();
        }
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
        consumer.triggers.set_fallback_active(true);
        let connected = *state.borrow_and_update() == ConnectionState::Connected;
        replacements.borrow_and_update();
        let mut reports = connected
            .then(|| consumer.installations().map(reporting::Connection::new))
            .flatten();
        let mut watch = if connected {
            let _ = refresh(consumer).await;
            // Reopen the watch to replay the latest marker even if the SDK
            // already delivered its revision before a failed reconcile.
            open_watch(consumer, bus, &state, &replacements).await
        } else {
            None
        };
        let mut retry_at = (connected && watch.is_none()).then(|| Instant::now() + RETRY_DELAY);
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
                () = wait_until(retry_at) => {
                    watch = open_watch(consumer, bus, &state, &replacements).await;
                    retry_at = watch.is_none().then(|| Instant::now() + RETRY_DELAY);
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
                Err(refusal) => {
                    record_watch_refusal(&state, &replacements, refusal);
                    watch = None;
                    consumer.triggers.set_fallback_active(true);
                    retry_at = Some(Instant::now() + RETRY_DELAY);
                }
            }
        }
    }
}

async fn open_watch(
    consumer: &Consumer,
    bus: &impl Bus,
    state: &watch::Receiver<ConnectionState>,
    replacements: &watch::Receiver<u64>,
) -> Option<Box<dyn Markers>> {
    match bus.markers().await {
        Ok(watch) => {
            with_last_refusal(|last| *last = None);
            consumer.triggers.set_fallback_active(false);
            Some(watch)
        }
        Err(refusal) => {
            record_watch_refusal(state, replacements, refusal);
            None
        }
    }
}

async fn wait_until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

fn record_watch_refusal(
    state: &watch::Receiver<ConnectionState>,
    replacements: &watch::Receiver<u64>,
    refusal: WatchRefusal,
) {
    // Connection loss belongs to the shared dial's health, not the bucket's.
    if *state.borrow() == ConnectionState::Connected
        && matches!(replacements.has_changed(), Ok(false))
    {
        with_last_refusal(|last| *last = Some(refusal));
        REFUSALS.fetch_add(1, Relaxed);
    }
}

async fn next_marker(watch: &mut Option<Box<dyn Markers>>) -> Result<Option<Marker>, WatchRefusal> {
    match watch {
        Some(watch) => watch.next_marker().await,
        None => pending().await,
    }
}
