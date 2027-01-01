//! Reconcile on markers and flushed prefetch replies, with timed reads when unwatched.

#[cfg(any(test, ability_fixtures))]
pub(super) mod test_bus;

use std::{
    collections::VecDeque,
    future::{pending, Future},
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::Duration,
};

use cortexkit_bus_client::{BucketItem, ConnectionState, Error as BusError};
#[cfg(not(test))]
use cortexkit_bus_client::{BucketWatch, BusClient};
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
use cerebellum_permissions::shared_bus::{DialId, SharedBus, WatchDial};

const WATCH_REFUSED: &str = "ability_install_watch_refused";
pub(crate) const RETRY_DELAY: Duration = Duration::from_secs(30);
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

#[cfg(any(test, ability_fixtures))]
tokio::task_local! {
    static TEST_LAST_REFUSAL: std::cell::RefCell<Option<WatchRefusal>>;
}

fn with_last_refusal<T>(use_detail: impl FnOnce(&mut Option<WatchRefusal>) -> T) -> T {
    #[cfg(any(test, ability_fixtures))]
    if TEST_LAST_REFUSAL.try_with(|_| ()).is_ok() {
        return TEST_LAST_REFUSAL.with(|detail| use_detail(&mut detail.borrow_mut()));
    }
    use_detail(
        &mut LAST_REFUSAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

pub fn add_health_metrics(metrics: &mut Map<String, Value>, consumer: Option<&Consumer>) {
    metrics.insert(WATCH_REFUSED.into(), json!(REFUSALS.load(Relaxed)));
    metrics.insert(
        "ability_install_fallback_active".into(),
        json!(
            consumer.is_some_and(|consumer| *consumer.triggers.fallback.borrow() != Fallback::Off)
        ),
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

pub struct Triggers {
    retry_connection: Notify,
    flushed_prefetches: Semaphore,
    fallback: watch::Sender<Fallback>,
    /// The Fonso registry may have changed. Only counts as a signal: the work
    /// it starts runs elsewhere, so it can't hold up the installs.
    registry: watch::Sender<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fallback {
    Off,
    Unwatched,
    // The next successful open must read the authoritative view.
    Reopening,
    // The watch is open, but the authoritative read has not succeeded yet.
    CatchingUp,
}

impl Default for Triggers {
    fn default() -> Self {
        Self {
            retry_connection: Notify::new(),
            flushed_prefetches: Semaphore::new(0),
            fallback: watch::Sender::new(Fallback::Off),
            registry: watch::Sender::new(()),
        }
    }
}

impl Triggers {
    pub(crate) fn wake_connection(&self) {
        self.retry_connection.notify_waiters();
    }

    pub fn prefetch_sent(&self) {
        self.flushed_prefetches.add_permits(1);
        self.wake_connection();
    }

    pub fn registry_changes(&self) -> watch::Receiver<()> {
        self.registry.subscribe()
    }

    fn registry_changed(&self) {
        self.registry.send_replace(());
    }

    fn set_fallback(&self, next: Fallback) {
        self.fallback
            .send_if_modified(|current| std::mem::replace(current, next) != next);
    }

    fn unwatched(&self) {
        let next = match *self.fallback.borrow() {
            Fallback::Off | Fallback::Unwatched => Fallback::Unwatched,
            Fallback::Reopening | Fallback::CatchingUp => Fallback::Reopening,
        };
        self.set_fallback(next);
    }
}

#[cfg(not(test))]
pub struct Task(JoinHandle<()>);

#[cfg(not(test))]
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(not(test))]
pub fn start(consumer: Arc<Consumer>, bus: Arc<SharedBus>) -> Task {
    Task(tokio::spawn(async move {
        run(&consumer, &bus).await;
    }))
}

trait Bus {
    fn state(&self) -> watch::Receiver<ConnectionState>;
    fn replacements(&self) -> watch::Receiver<u64>;
    fn markers(&self) -> BoxFuture<'_, Result<Box<dyn Markers>, WatchRefusal>>;
}

#[cfg(not(test))]
impl Bus for BusClient {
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
                .map_err(|error| WatchRefusal::new("bucket.watch", error))?
                .report_missing();
            Ok(Box::new(watch) as Box<dyn Markers>)
        })
    }
}

trait Markers: Send {
    fn next_event(&mut self) -> BoxFuture<'_, Result<WatchEvent, WatchRefusal>>;
}

#[cfg(not(test))]
impl Markers for BucketWatch {
    fn next_event(&mut self) -> BoxFuture<'_, Result<WatchEvent, WatchRefusal>> {
        Box::pin(async { watch_event(self.next().await) })
    }
}

enum WatchEvent {
    Marker(Marker),
    /// The `registry` key: a Fonso was created, changed or deleted.
    Registry,
    Missing,
    Reset,
    Ignored,
}

fn watch_event(item: Result<BucketItem, BusError>) -> Result<WatchEvent, WatchRefusal> {
    match item {
        Ok(BucketItem::Put { key, .. }) if key == "registry" => Ok(WatchEvent::Registry),
        Ok(BucketItem::Put { key, value, .. }) => {
            Ok(Marker::new(&key, &value).map_or(WatchEvent::Ignored, WatchEvent::Marker))
        }
        Ok(BucketItem::Missing) => Ok(WatchEvent::Missing),
        Err(BusError::BucketReset { .. }) => Ok(WatchEvent::Reset),
        Ok(_) => Ok(WatchEvent::Ignored),
        Err(error) => Err(WatchRefusal::new("bucket_watch.next", error)),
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

async fn run<B: Bus + Send + Sync + 'static>(consumer: &Consumer, bus: &SharedBus<B>) {
    let _fallback = FallbackStatus(&consumer.triggers);
    consumer.triggers.unwatched();
    // Both timed fallback and local triggers are independent of bus availability.
    tokio::join!(
        watch_bus(consumer, bus),
        after_local_triggers(consumer),
        fallback_reads(consumer),
    );
}

struct FallbackStatus<'a>(&'a Triggers);

impl Drop for FallbackStatus<'_> {
    fn drop(&mut self) {
        self.0.set_fallback(Fallback::Off);
    }
}

async fn fallback_reads(consumer: &Consumer) {
    let mut fallback = consumer.triggers.fallback.subscribe();
    // Re-read what is active after the legacy removal grace, even with a healthy watch.
    // After that, only downtime or watch recovery starts a fallback timer.
    sleep(LEGACY_REMOVAL_GRACE).await;
    let _ = refresh(consumer).await;
    loop {
        let mode = match fallback.wait_for(|mode| *mode != Fallback::Off).await {
            Ok(mode) => *mode,
            Err(_) => return,
        };
        tokio::select! {
            biased;
            _ = fallback.changed() => continue,
            () = sleep(RETRY_DELAY) => {}
        }
        if refresh(consumer).await.is_ok()
            && mode == Fallback::CatchingUp
            && matches!(fallback.has_changed(), Ok(false))
        {
            // The read must have started after the current watch recovered or reset.
            consumer.triggers.set_fallback(Fallback::Off);
        }
    }
}

async fn refresh_after_watch_change(consumer: &Consumer) {
    // Publish even when already catching up so an older fallback read cannot
    // clear the requirement to read after this watch change.
    consumer
        .triggers
        .fallback
        .send_replace(Fallback::CatchingUp);
    if refresh(consumer).await.is_ok() {
        consumer.triggers.set_fallback(Fallback::Off);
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
            () = empty_retry_ready(consumer) => false,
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

async fn empty_retry_ready(consumer: &Consumer) {
    match consumer.installations() {
        Some(installations) => installations.wait_for_empty_retry().await,
        None => pending().await,
    }
}

async fn watch_bus<B: Bus + Send + Sync + 'static>(consumer: &Consumer, bus: &SharedBus<B>) {
    let mut processed = [None, None];
    let mut connections = WatchDials::new(bus, Some(&consumer.triggers), None);
    loop {
        let bus = connections.next().await;
        watch_connection(consumer, &*bus, &mut processed).await;
        consumer.triggers.unwatched();
    }
}

/// A successful dial lets either watcher join without spending a wake. Only
/// Mail retries its initial failed dials by timer; neither watcher does after
/// an established connection ends.
pub(crate) struct WatchDials<'a, C> {
    bus: &'a SharedBus<C>,
    triggers: Option<&'a Triggers>,
    initial_retry: Option<Duration>,
    last_live: Option<DialId>,
}

impl<'a, C: Send + Sync + 'static> WatchDials<'a, C> {
    pub(crate) fn new(
        bus: &'a SharedBus<C>,
        triggers: Option<&'a Triggers>,
        initial_retry: Option<Duration>,
    ) -> Self {
        Self {
            bus,
            triggers,
            initial_retry,
            last_live: None,
        }
    }

    /// Ask again only after the previous connection has ended. Register a new
    /// wake first so no trigger from that connection can authorize a dial.
    pub(crate) async fn next(&mut self) -> Arc<C> {
        let mut wake = std::pin::pin!(connection_wake(self.triggers));
        let mut successes = self.bus.successful_dials();
        let mut seen = if let Some(id) = self.last_live {
            id
        } else {
            match self.bus.acquire_for_watch(None).await {
                WatchDial::Live(id, client) => return self.connected(id, client),
                WatchDial::Failed(id) => id,
                WatchDial::Ended(id) => {
                    wake.set(connection_wake(self.triggers));
                    successes = self.bus.successful_dials();
                    self.initial_retry = None;
                    id
                }
            }
        };
        loop {
            let retry_at = self.initial_retry.map(|delay| Instant::now() + delay);
            let dial = loop {
                // Only a replacement can resume a watcher that already saw
                // an end, even if the SDK has not closed both status channels.
                if let Some((id, client)) = self.bus.join_live().filter(|(id, _)| *id != seen) {
                    return self.connected(id, client);
                }
                tokio::select! {
                    biased;
                    () = wake.as_mut() => {
                        wake.set(connection_wake(self.triggers));
                        break self.bus.acquire_for_watch(Some(seen)).await;
                    }
                    () = wait_until(retry_at) => break self.bus.acquire_for_watch(Some(seen)).await,
                    _ = successes.changed() => {}
                }
            };
            seen = match dial {
                WatchDial::Live(id, client) => return self.connected(id, client),
                // Keep the registration: a wake during a failed dial counts.
                WatchDial::Failed(id) => id,
                WatchDial::Ended(id) => {
                    wake.set(connection_wake(self.triggers));
                    successes = self.bus.successful_dials();
                    self.initial_retry = None;
                    id
                }
            };
        }
    }

    fn connected(&mut self, id: DialId, client: Arc<C>) -> Arc<C> {
        self.last_live = Some(id);
        self.initial_retry = None;
        client
    }
}

fn connection_wake(triggers: Option<&Triggers>) -> impl Future<Output = ()> + '_ {
    // `notified()` registers for `notify_waiters` at creation, not first poll.
    let wake = triggers.map(|triggers| triggers.retry_connection.notified());
    async move {
        match wake {
            Some(wake) => wake.await,
            None => pending().await,
        }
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
        consumer.triggers.unwatched();
        let connected = *state.borrow_and_update() == ConnectionState::Connected;
        replacements.borrow_and_update();
        let mut reports = connected
            .then(|| {
                consumer
                    .installations
                    .as_ref()
                    .map(reporting::Connection::new)
            })
            .flatten();
        let mut watch = if connected {
            // The bus was away, so a change may have been missed.
            consumer.triggers.registry_changed();
            let _ = refresh(consumer).await;
            // Reopen the watch to replay the latest marker even if the SDK
            // already delivered its revision before a failed reconcile.
            open_watch(consumer, bus, &state, &replacements).await
        } else {
            None
        };
        let mut retry_at = (connected && watch.is_none()).then(|| Instant::now() + RETRY_DELAY);
        let mut waiting = VecDeque::new();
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
                        reports.drain().await;
                    }
                    continue;
                }
                () = wait_until(retry_at) => {
                    watch = open_watch(consumer, bus, &state, &replacements).await;
                    retry_at = watch.is_none().then(|| Instant::now() + RETRY_DELAY);
                    continue;
                }
                delivery = next_delivery(&mut waiting, &mut watch) => delivery,
            };
            match delivery {
                Ok(WatchEvent::Marker(Marker { slot, value }))
                    if processed[slot].as_ref() != Some(&value) =>
                {
                    let reconciled = consumer
                        .reconcile_installations(Some(&value), Instant::now() + CHECK_READ_BUDGET);
                    if signalling_registry(consumer, &mut waiting, &mut watch, reconciled)
                        .await
                        .is_ok()
                    {
                        processed[slot] = Some(value);
                    }
                }
                Ok(WatchEvent::Registry) => consumer.triggers.registry_changed(),
                Ok(WatchEvent::Missing) => {
                    *processed = [None, None];
                    watch = None;
                    consumer.triggers.set_fallback(Fallback::Reopening);
                    retry_at = Some(Instant::now() + RETRY_DELAY);
                }
                Ok(WatchEvent::Reset) => {
                    consumer.triggers.registry_changed();
                    *processed = [None, None];
                    refresh_after_watch_change(consumer).await;
                }
                Ok(_) => {}
                Err(refusal) => {
                    record_watch_refusal(&state, &replacements, refusal);
                    watch = None;
                    consumer.triggers.unwatched();
                    retry_at = Some(Instant::now() + RETRY_DELAY);
                }
            }
        }
    }
}

type Delivery = Result<WatchEvent, WatchRefusal>;

/// Do an install's `work`, which can take many seconds, and signal a change of
/// the Fonso registry meanwhile. Everything else that arrives waits its turn.
async fn signalling_registry<T>(
    consumer: &Consumer,
    waiting: &mut VecDeque<Delivery>,
    watch: &mut Option<Box<dyn Markers>>,
    work: impl Future<Output = T>,
) -> T {
    tokio::pin!(work);
    loop {
        // After either of these the watch is opened again, so read no further.
        let ended = matches!(waiting.back(), Some(Ok(WatchEvent::Missing) | Err(_)));
        tokio::select! {
            biased;
            result = &mut work => return result,
            delivery = next_event(watch), if !ended => match delivery {
                Ok(WatchEvent::Registry) => consumer.triggers.registry_changed(),
                other => waiting.push_back(other),
            },
        }
    }
}

async fn next_delivery(
    waiting: &mut VecDeque<Delivery>,
    watch: &mut Option<Box<dyn Markers>>,
) -> Delivery {
    match waiting.pop_front() {
        Some(delivery) => delivery,
        None => next_event(watch).await,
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
            let reopening = *consumer.triggers.fallback.borrow() == Fallback::Reopening;
            if reopening {
                refresh_after_watch_change(consumer).await;
            } else {
                consumer.triggers.set_fallback(Fallback::Off);
            }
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

async fn next_event(watch: &mut Option<Box<dyn Markers>>) -> Delivery {
    match watch {
        Some(watch) => watch.next_event().await,
        None => pending().await,
    }
}
