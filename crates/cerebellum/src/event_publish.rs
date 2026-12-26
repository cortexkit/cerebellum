//! Best-effort bus notices and startup view publication. Call records, stored
//! display records (served by `display.read`) and tool.views remain
//! authoritative when the bus is unavailable.

use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{
            AtomicBool, AtomicU64, AtomicU8,
            Ordering::{Acquire, Relaxed, Release},
        },
        Arc, Mutex, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use cortexkit_role_tool_display::DisplayWrite;
use cortexkit_role_tool_provider::{
    late_result_ready_msg_id, late_result_ready_reader, LateResultReady, LATE_RESULT_READY_EVENT,
    LATE_RESULT_READY_VERSION,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::{sync::mpsc, time::Instant};

use crate::ability_grants::{AccessState, CommittedChange};

mod access_notice;
mod health;
mod late_result;
mod records;
pub(crate) use health::ConnectionHealth;
pub(crate) use late_result::outcome as late_result_outcome;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(not(test))]
mod transport;
mod views;

#[cfg(not(test))]
pub(crate) use transport::BusTransport;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
const CAPACITY: usize = 128;
const OPEN_WINDOW: Duration = Duration::from_secs(5);
const PUBLISH_WINDOW: Duration = Duration::from_secs(3);
const QUEUE_WINDOW: Duration = Duration::from_secs(10);
const LINGER: Duration = Duration::from_secs(30);
pub(crate) const BUS_UNREACHABLE_AFTER: Duration = Duration::from_secs(60);
const ABILITY_ACCESS_CHANGED_EVENT: &str = "ability_access_changed";

/// The transport builds subjects with `cortexkit-bus-naming` and the credential's
/// account. No account, session, or agent name is inferred at the commit hooks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    LateResultReady { custodian_module: Option<String> },
    DisplayRecordReady,
    AbilityAccessChanged { agent_id: String, ability: String },
}

impl Kind {
    pub(crate) fn subject(&self, account: &str) -> Result<String, Failure> {
        let names = cortexkit_bus_naming::AccountNames::derive(account)
            .map_err(|_| Failure::Unavailable)?;
        let (event, version, qualifier) = self.publish_parts();
        match qualifier {
            Some(reader) => names.event_subject_with_reader("cerebellum", event, version, reader),
            None => names.event_subject("cerebellum", event, version),
        }
        .map_err(|_| Failure::Unavailable)
    }

    fn publish_parts(&self) -> (&'static str, u32, Option<&str>) {
        match self {
            Self::LateResultReady { custodian_module } => (
                LATE_RESULT_READY_EVENT,
                LATE_RESULT_READY_VERSION
                    .try_into()
                    .expect("late-result event version fits u32"),
                custodian_module.as_deref(),
            ),
            Self::DisplayRecordReady => (
                cortexkit_role_tool_display::DISPLAY_RECORD_READY_EVENT,
                cortexkit_role_tool_display::DISPLAY_RECORD_READY_VERSION
                    .try_into()
                    .expect("display event version fits u32"),
                None,
            ),
            Self::AbilityAccessChanged { .. } => (ABILITY_ACCESS_CHANGED_EVENT, 1, None),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Failure {
    Unavailable = 1,
    Timeout,
    Overflow,
    Expired,
    RecordCapacity,
}

pub(crate) trait Transport: Send + Sync {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn Connection>, Failure>>;
}

/// Dropping a connection must release all client owners and background work.
/// Success means the JetStream acknowledgement arrived, not just a socket write.
pub(crate) trait Connection: Send {
    fn health(&self) -> Option<&ConnectionHealth> {
        None
    }

    fn views_bucket(&self) -> Result<Box<dyn views::Bucket>, Failure> {
        Err(Failure::Unavailable)
    }

    fn publish<'a>(
        &'a mut self,
        kind: &'a Kind,
        message_id: &'a str,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<(), Failure>>;
}

#[derive(Clone, Copy)]
struct FailedOpenRun {
    first: Instant,
    latest: Instant,
}

/// Health counters reported under the module's health metrics.
#[derive(Default)]
pub(crate) struct Gauges {
    /// `busEventsPublished`: notices the bus acknowledged.
    published: AtomicU64,
    /// `busEventsFailed`: notices that were not published, for any reason,
    /// including a display record the full store refused (so no pointer exists).
    failed: AtomicU64,
    /// `busEventsLastFailureReason`: the reason word of the latest failure.
    last_failure: AtomicU8,
    /// First and latest failed opens in the current run of recent failures.
    failed_open_run: Mutex<Option<FailedOpenRun>>,
    live_connections: health::LiveConnections,
    /// `displayRecordsHeld`: display records the store holds right now.
    display_held: AtomicU64,
    /// `displayRecordDiskWriteFailures`: display store disk operations that failed.
    display_disk_failures: AtomicU64,
    /// `displayRecordsLoadedAtStartup`: records reloaded from disk at startup.
    display_loaded: AtomicU64,
    /// `displayRecordDamagedFilesSkipped`: unreadable record files discarded.
    display_damaged: AtomicU64,
    /// `displayRecordsDroppedStoreFull`: new display records dropped because
    /// the store was at its record-count or byte limit. Nothing else delivers
    /// a dropped record, so the display module never sees that call.
    display_dropped_full: AtomicU64,
}

static GAUGES: OnceLock<Arc<Gauges>> = OnceLock::new();

pub(crate) fn gauges() -> &'static Arc<Gauges> {
    GAUGES.get_or_init(|| Arc::new(Gauges::default()))
}

pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn annotate_bus_unreachable(report: &mut subc_protocol::session::ModuleControlResponse) {
    const REASON: &str = "bus_unreachable";
    if matches!(report, subc_protocol::session::ModuleControlResponse::HealthCheck {
        detail: Some(detail), ..
    } if detail.split("; ").any(|reason| reason == REASON))
    {
        return;
    }
    let sentence = crate::health_sentences::Sentence::BusUnreachable;
    crate::control::degrade_health(report, REASON, Some(sentence));
}

impl Gauges {
    pub(crate) fn record_connect<T, E>(&self, result: Result<T, E>) -> Result<T, E> {
        let mut run = self
            .failed_open_run
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if result.is_err() {
            let now = Instant::now();
            let first = run
                .filter(|run| now.saturating_duration_since(run.latest) <= BUS_UNREACHABLE_AFTER)
                .map_or(now, |run| run.first);
            *run = Some(FailedOpenRun { first, latest: now });
        } else {
            *run = None;
        }
        result
    }

    pub(crate) fn track_connection(&self, connection: Option<&ConnectionHealth>) {
        if let Some(connection) = connection {
            self.live_connections.track(connection);
        }
    }

    pub(crate) fn annotate_health(
        &self,
        report: &mut subc_protocol::session::ModuleControlResponse,
    ) {
        self.annotate_health_at(report, Instant::now(), unix_now_ms());
    }

    fn annotate_health_at(
        &self,
        report: &mut subc_protocol::session::ModuleControlResponse,
        now: Instant,
        unix_now_ms: u64,
    ) {
        let failed_open_run = *self
            .failed_open_run
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let live_unreachable = self.live_connections.unreachable_at(now, unix_now_ms);
        // Failed opens must span the threshold, and the latest must still be recent.
        // A lazy publisher can go idle without another open to clear its failures.
        if live_unreachable
            || failed_open_run.is_some_and(|run| {
                run.latest.saturating_duration_since(run.first) >= BUS_UNREACHABLE_AFTER
                    && now.saturating_duration_since(run.latest) <= BUS_UNREACHABLE_AFTER
            })
        {
            annotate_bus_unreachable(report);
        }
    }

    fn failed(&self, reason: Failure) {
        self.last_failure.store(reason as u8, Relaxed);
        self.failed.fetch_add(1, Relaxed);
    }

    /// A new display record the full store refused: it is dropped, and its
    /// bus pointer is never queued.
    fn display_dropped_full(&self) {
        self.display_dropped_full.fetch_add(1, Relaxed);
        self.failed(Failure::RecordCapacity);
    }

    pub(crate) fn insert_into(&self, metrics: &mut Map<String, Value>) {
        metrics.insert(
            "busEventsPublished".into(),
            json!(self.published.load(Relaxed)),
        );
        metrics.insert("busEventsFailed".into(), json!(self.failed.load(Relaxed)));
        let reason = match self.last_failure.load(Relaxed) {
            1 => Some("unavailable"),
            2 => Some("timeout"),
            3 => Some("overflow"),
            4 => Some("expired"),
            5 => Some("record_capacity"),
            _ => None,
        };
        metrics.insert("busEventsLastFailureReason".into(), json!(reason));
        for (name, count) in [
            ("displayRecordsHeld", &self.display_held),
            (
                "displayRecordDiskWriteFailures",
                &self.display_disk_failures,
            ),
            ("displayRecordsLoadedAtStartup", &self.display_loaded),
            ("displayRecordDamagedFilesSkipped", &self.display_damaged),
            ("displayRecordsDroppedStoreFull", &self.display_dropped_full),
        ] {
            metrics.insert(name.into(), json!(count.load(Relaxed)));
        }
    }
}

pub(crate) struct Publisher {
    sender: mpsc::Sender<Queued>,
    receiver: Mutex<Option<mpsc::Receiver<Queued>>>,
    transport_installed: AtomicBool,
    gauges: Arc<Gauges>,
    records: DisplayStore,
}

enum DisplayStore {
    Memory(Mutex<records::Records>),
    Disk(records::DiskWorker),
    Unavailable,
}

impl Default for Publisher {
    fn default() -> Self {
        Self::new(gauges().clone())
    }
}

struct Event {
    kind: Kind,
    message_id: String,
    bytes: Vec<u8>,
    queued_at: Instant,
}

enum Queued {
    Single(Event),
    AbilityBatch(Vec<Event>),
}

fn identity(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Publisher {
    pub(crate) fn production() -> Self {
        let gauges = Arc::clone(gauges());
        let Some(home) = cerebellum_core::platform_dirs::data_home() else {
            return Self::with_store(gauges, DisplayStore::Unavailable);
        };
        Self::with_display_directory(
            cerebellum_core::format_floor::module_directory(&home).join("display-records"),
            gauges,
        )
    }

    pub(crate) fn with_display_directory(directory: PathBuf, gauges: Arc<Gauges>) -> Self {
        let records = records::Records::open(directory, &gauges);
        Self::with_store(
            gauges,
            DisplayStore::Disk(records::DiskWorker::new(records)),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_display_directory_at(directory: PathBuf, now: u64) -> Self {
        let gauges = Arc::default();
        let records = records::Records::open_at(directory, &gauges, now);
        Self::with_store(
            gauges,
            DisplayStore::Disk(records::DiskWorker::new(records)),
        )
    }

    fn new(gauges: Arc<Gauges>) -> Self {
        Self::with_store(gauges, DisplayStore::Memory(Mutex::default()))
    }

    fn with_store(gauges: Arc<Gauges>, records: DisplayStore) -> Self {
        let (sender, receiver) = mpsc::channel(CAPACITY);
        Self {
            sender,
            receiver: Mutex::new(Some(receiver)),
            transport_installed: AtomicBool::new(false),
            gauges,
            records,
        }
    }

    // Recovery can queue notices before installation, without a task or timer.
    #[cfg(test)]
    pub(crate) fn connect(&self, transport: Arc<dyn Transport>) {
        self.install(transport, false);
    }

    pub(crate) fn connect_and_reconcile(&self, transport: Arc<dyn Transport>) {
        self.install(transport, true);
    }

    fn install(&self, transport: Arc<dyn Transport>, reconcile_views: bool) {
        if let Some(receiver) = self.receiver.lock().unwrap().take() {
            tokio::spawn(run(
                transport,
                receiver,
                self.gauges.clone(),
                reconcile_views,
            ));
            self.transport_installed.store(true, Release);
        }
        if let DisplayStore::Disk(records) = &self.records {
            records.start(self.sender.clone(), self.gauges.clone());
        }
    }

    pub(crate) fn late_result(
        &self,
        principal: &str,
        call_key: &str,
        event_id: &str,
        outcome: &str,
    ) {
        let Some(reader) = late_result_ready_reader(principal) else {
            self.gauges.failed(Failure::Unavailable);
            return;
        };
        self.enqueue(
            Kind::LateResultReady {
                custodian_module: Some(reader.to_owned()),
            },
            late_result_ready_msg_id(event_id, reader),
            serde_json::to_vec(&LateResultReady::new(call_key, outcome))
                .expect("notice serializes"),
        );
    }

    /// Queue a notice without waiting. It is a hint that access may have changed,
    /// and it can get lost: a full queue or an unreachable bus drops it.
    pub(crate) fn ability_access_changed(&self, change: CommittedChange) {
        if change.state == AccessState::None && !change.row_removed {
            return;
        }
        match Self::access_change_event(&change) {
            Ok(event) => {
                self.try_enqueue(Queued::Single(event));
            }
            Err(error) => self.gauges.failed(error),
        }
    }

    /// Accept all notices or none, even if a commit changes more rows than the
    /// queue has slots. The durable commit can retry without waiting for the bus.
    pub(crate) fn ability_access_batch(&self, changes: &[CommittedChange]) -> bool {
        if changes.is_empty() {
            return true;
        }
        match changes
            .iter()
            .map(Self::access_change_event)
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(events) => self.try_enqueue(Queued::AbilityBatch(events)),
            Err(error) => {
                self.gauges.failed(error);
                false
            }
        }
    }

    fn access_change_event(change: &CommittedChange) -> Result<Event, Failure> {
        let mut notice_id = [0; 16];
        getrandom::getrandom(&mut notice_id).map_err(|_| Failure::Unavailable)?;
        let message_id = format!(
            "{ABILITY_ACCESS_CHANGED_EVENT}:{:032x}",
            u128::from_be_bytes(notice_id)
        );
        let bytes = serde_json::to_vec(&json!({
            "agent_id": change.agent_id,
            "ability": change.ability,
            "state": change.state.as_str(),
        }))
        .expect("notice serializes");
        Ok(Event {
            kind: Kind::AbilityAccessChanged {
                agent_id: change.agent_id.clone(),
                ability: change.ability.clone(),
            },
            message_id,
            bytes,
            queued_at: Instant::now(),
        })
    }

    fn try_enqueue(&self, queued: Queued) -> bool {
        try_enqueue(&self.sender, &self.gauges, queued)
    }

    pub(crate) fn tool_display(&self, write: &DisplayWrite) {
        let Some(id) = display_identity(write) else {
            return;
        };
        let bytes = serde_json::to_vec(write).expect("display write serializes");
        let publish = self.transport_installed.load(Acquire);
        match &self.records {
            DisplayStore::Memory(records) => {
                let mut records = records.lock().unwrap();
                let now = records.now();
                if records
                    .insert(id.clone(), bytes, now, &self.gauges)
                    .expect("memory store")
                {
                    if publish {
                        let pointer = display_pointer(&id);
                        self.enqueue(Kind::DisplayRecordReady, id, pointer);
                    }
                } else {
                    self.gauges.display_dropped_full();
                }
            }
            DisplayStore::Disk(records) => {
                records.start(self.sender.clone(), self.gauges.clone());
                if let Err(reason) = records.store(id, bytes, publish) {
                    self.gauges.failed(reason);
                }
            }
            DisplayStore::Unavailable => {
                self.gauges.display_disk_failures.fetch_add(1, Relaxed);
                self.gauges.failed(Failure::Unavailable);
            }
        }
    }

    pub(crate) async fn display_read(&self, id: &str) -> Result<Option<Vec<u8>>, ()> {
        match &self.records {
            DisplayStore::Memory(records) => {
                let mut records = records.try_lock().map_err(|_| ())?;
                let now = records.now();
                Ok(records.read(id, now, &self.gauges))
            }
            DisplayStore::Disk(records) => {
                records.start(self.sender.clone(), self.gauges.clone());
                records.read(id).await
            }
            DisplayStore::Unavailable => Err(()),
        }
    }

    pub(crate) fn confirm_display_read(&self, id: String) {
        let result = match &self.records {
            DisplayStore::Memory(records) => {
                records.try_lock().map_err(|_| ()).and_then(|mut records| {
                    let now = records.now();
                    records.confirm_read(&id, now).map_err(|_| ())
                })
            }
            DisplayStore::Disk(records) => records.confirm_read(id),
            DisplayStore::Unavailable => Err(()),
        };
        // If the worker cannot accept a confirmation, keep unread retention
        // rather than blocking the connection writer or losing the record.
        if result.is_err() {
            self.gauges.display_disk_failures.fetch_add(1, Relaxed);
        }
    }

    /// A publisher with its own counters and an in-memory display store.
    #[cfg(test)]
    pub(crate) fn in_memory(gauges: Arc<Gauges>) -> Self {
        Self::new(gauges)
    }

    #[cfg(test)]
    pub(crate) fn drain_queued_access_changes(&self) -> Vec<Value> {
        let mut receiver = self.receiver.lock().unwrap();
        let receiver = receiver.as_mut().expect("test publisher is not connected");
        std::iter::from_fn(|| receiver.try_recv().ok())
            .flat_map(|queued| match queued {
                Queued::Single(event) => vec![event],
                Queued::AbilityBatch(events) => events,
            })
            .filter(|event| matches!(event.kind, Kind::AbilityAccessChanged { .. }))
            .map(|event| serde_json::from_slice(&event.bytes).unwrap())
            .collect()
    }

    #[cfg(test)]
    fn memory(&self) -> &Mutex<records::Records> {
        let DisplayStore::Memory(records) = &self.records else {
            panic!("test requires an isolated display store");
        };
        records
    }

    #[cfg(test)]
    pub(crate) fn seed_display(&self, id: &str, write: &DisplayWrite) {
        let mut records = self.memory().lock().unwrap();
        let now = records.now();
        assert!(records
            .insert(
                id.into(),
                serde_json::to_vec(write).unwrap(),
                now,
                &self.gauges
            )
            .unwrap());
    }

    #[cfg(test)]
    pub(crate) fn limit_display(&self, count: usize, bytes: usize) {
        *self.memory().lock().unwrap() = records::Records::with_limits(count, bytes);
    }

    #[cfg(test)]
    pub(crate) fn unavailable_display(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self.memory().lock().unwrap();
            panic!("simulate unavailable display map");
        }));
    }

    fn enqueue(&self, kind: Kind, message_id: String, bytes: Vec<u8>) {
        enqueue(&self.sender, &self.gauges, kind, message_id, bytes);
    }
}

fn enqueue(
    sender: &mpsc::Sender<Queued>,
    gauges: &Gauges,
    kind: Kind,
    message_id: String,
    bytes: Vec<u8>,
) {
    let event = Event {
        kind,
        message_id,
        bytes,
        queued_at: Instant::now(),
    };
    try_enqueue(sender, gauges, Queued::Single(event));
}

fn try_enqueue(sender: &mpsc::Sender<Queued>, gauges: &Gauges, queued: Queued) -> bool {
    match sender.try_send(queued) {
        Ok(()) => true,
        Err(error) => {
            gauges.failed(match error {
                mpsc::error::TrySendError::Full(_) => Failure::Overflow,
                mpsc::error::TrySendError::Closed(_) => Failure::Unavailable,
            });
            false
        }
    }
}

fn display_identity(write: &DisplayWrite) -> Option<String> {
    use cortexkit_role_tool_display::{
        DisplayLimits, MAX_COMPLETION_BYTES, MAX_DETAIL_BYTES, MAX_RECORD_BYTES,
    };
    let limits = DisplayLimits::new(MAX_RECORD_BYTES, MAX_DETAIL_BYTES, MAX_COMPLETION_BYTES, 0);
    cortexkit_role_tool_display::validate_write(write, &limits).ok()?;
    let writer = subc_protocol::Principal::Reserved {
        module_id: "cerebellum".into(),
    };
    let key = cortexkit_role_tool_display::idempotency_key(&writer, write)
        .expect("display identity serializes");
    Some(identity(&key))
}

fn display_pointer(record_id: &str) -> Vec<u8> {
    let ready = cortexkit_role_tool_display::DisplayRecordReady::new(record_id);
    debug_assert!(ready.validate().is_ok());
    serde_json::to_vec(&ready).expect("display pointer serializes")
}

async fn run(
    transport: Arc<dyn Transport>,
    mut events: mpsc::Receiver<Queued>,
    gauges: Arc<Gauges>,
    reconcile_views: bool,
) {
    let mut connection: Option<Box<dyn Connection>> = None;
    let mut idle_close = None;
    let mut reconciling = None;
    let mut view_retry_at = None;
    if reconcile_views {
        match open(transport.as_ref(), &gauges, Instant::now() + OPEN_WINDOW).await {
            Ok(opened) => {
                reconciling = Some(reconcile_view_templates(opened.as_ref(), &gauges));
                connection = Some(opened);
            }
            Err(reason) => {
                gauges.failed(reason);
                view_retry_at = Some(Instant::now() + views::RETRY_DELAY);
            }
        }
    }
    // Startup recovery may predate transport installation. Its queue budget
    // starts when delivery becomes possible, not while no client exists.
    let installed_at = Instant::now();
    let mut batch = Vec::new().into_iter();
    loop {
        let event = if let Some(event) = batch.next() {
            event
        } else {
            let queued = tokio::select! {
                event = events.recv() => match event { Some(event) => event, None => break },
                repaired = async { reconciling.as_mut().expect("guarded").await }, if reconciling.is_some() => {
                    reconciling = None;
                    if !matches!(repaired, Ok(true)) {
                        view_retry_at = Some(Instant::now() + views::RETRY_DELAY);
                    }
                    // With no notice published meanwhile, close now so the bus
                    // client's credential renewal task and the publisher's idle
                    // timer need not stay alive.
                    if idle_close.is_none() {
                        connection = None;
                    }
                    continue;
                }
                _ = async { tokio::time::sleep_until(view_retry_at.expect("guarded")).await }, if view_retry_at.is_some() => {
                    view_retry_at = None;
                    if connection.is_none() {
                        match open(transport.as_ref(), &gauges, Instant::now() + OPEN_WINDOW).await {
                            Ok(opened) => connection = Some(opened),
                            Err(reason) => {
                                gauges.failed(reason);
                                view_retry_at = Some(Instant::now() + views::RETRY_DELAY);
                                continue;
                            }
                        }
                    }
                    reconciling = connection.as_deref().map(|bus| reconcile_view_templates(bus, &gauges));
                    continue;
                }
                _ = async {
                    match idle_close {
                        Some(until) => tokio::time::sleep_until(until).await,
                        None => std::future::pending().await,
                    }
                } => {
                    connection = None;
                    idle_close = None;
                    continue;
                }
            };
            match queued {
                Queued::Single(event) => event,
                Queued::AbilityBatch(events) => {
                    batch = events.into_iter();
                    continue;
                }
            }
        };
        if idle_close.is_some_and(|until| until <= Instant::now()) {
            connection = None;
            idle_close = None;
        }
        let expires = event.queued_at.max(installed_at) + QUEUE_WINDOW;
        if expires <= Instant::now() {
            gauges.failed(Failure::Expired);
            continue;
        }
        if connection.is_none() {
            match open(
                transport.as_ref(),
                &gauges,
                expires.min(Instant::now() + OPEN_WINDOW),
            )
            .await
            {
                Ok(opened) => connection = Some(opened),
                Err(reason) => {
                    gauges.failed(reason);
                    continue;
                }
            }
        }
        let bus = connection.as_mut().expect("opened connection");
        let result = tokio::time::timeout_at(
            expires.min(Instant::now() + PUBLISH_WINDOW),
            bus.publish(&event.kind, &event.message_id, &event.bytes),
        )
        .await;
        idle_close = Some(Instant::now() + LINGER);
        match result {
            Ok(Ok(())) => {
                gauges.published.fetch_add(1, Relaxed);
            }
            failure => {
                gauges.failed(match failure {
                    Ok(Err(reason)) => reason,
                    _ => Failure::Timeout,
                });
                connection = None;
                idle_close = None;
            }
        }
    }
    if let Some(reconciling) = reconciling {
        reconciling.abort();
    }
}

// A slow snapshot must not hold up notices that the connection can publish now.
fn reconcile_view_templates(
    bus: &dyn Connection,
    gauges: &Arc<Gauges>,
) -> tokio::task::JoinHandle<bool> {
    let bucket = bus.views_bucket();
    let gauges = Arc::clone(gauges);
    tokio::spawn(async move {
        let bucket = match bucket {
            Ok(bucket) => bucket,
            Err(reason) => {
                gauges.failed(reason);
                return false;
            }
        };
        match tokio::time::timeout(
            views::RECONCILE_WINDOW,
            views::reconcile(
                bucket.as_ref(),
                crate::tool_provider::view_replies(),
                &gauges,
            ),
        )
        .await
        {
            Ok(repaired) => repaired,
            Err(_) => {
                gauges.failed(Failure::Timeout);
                false
            }
        }
    })
}

async fn open(
    transport: &dyn Transport,
    gauges: &Gauges,
    deadline: Instant,
) -> Result<Box<dyn Connection>, Failure> {
    let result = tokio::time::timeout_at(deadline, transport.open())
        .await
        .unwrap_or(Err(Failure::Timeout));
    let connection = gauges.record_connect(result)?;
    gauges.track_connection(connection.health());
    Ok(connection)
}
