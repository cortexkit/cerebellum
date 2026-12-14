//! Reporting runs on the marker watch; grant mutations only enqueue intents.

mod sync;

use std::{
    collections::{BTreeMap, BTreeSet},
    future::pending,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::time::{timeout_at, Instant};

use super::{
    super::{
        reader::{CallError, CHECK_READ_BUDGET},
        report_intent::{request_key, Intent, Kind},
        Consumer,
    },
    generation::GenerationRead,
    Reconciler,
};
use sync::{Batch, Snapshot};

const SYNC: &str = "catalog.use_sync";
static UNALIGNED: AtomicU64 = AtomicU64::new(0);
static MISSING_USER: AtomicU64 = AtomicU64::new(0);
static MISSING_PACKAGE: AtomicU64 = AtomicU64::new(0);
static UNLISTED: AtomicU64 = AtomicU64::new(0);
static STALE: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

pub(in crate::ability_catalog) fn add_health_metrics(metrics: &mut Map<String, Value>) {
    for (name, count) in [
        ("ability_use_report_unaligned", &UNALIGNED),
        ("ability_use_report_user_not_found", &MISSING_USER),
        ("ability_use_report_package_not_installed", &MISSING_PACKAGE),
        ("ability_use_report_user_unlisted", &UNLISTED),
        ("ability_use_report_stale", &STALE),
        ("ability_use_report_failed", &FAILED),
    ] {
        metrics.insert(name.into(), json!(count.load(Relaxed)));
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Pin {
    package: String,
    incarnation: String,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct Use {
    #[serde(flatten)]
    pin: Pin,
    user: String,
}

pub(super) type Ledger = BTreeSet<Use>;

impl Use {
    fn new(package: &str, incarnation: &str, user: &str) -> Self {
        Self {
            pin: Pin {
                package: package.into(),
                incarnation: incarnation.into(),
            },
            user: user.into(),
        }
    }

    fn wire(&self) -> Value {
        json!({
            "package": self.pin.package,
            "incarnation": self.pin.incarnation,
            "user": agent(&self.user),
        })
    }
}

fn agent(id: &str) -> Value {
    json!({"kind":"agent", "id":id})
}

#[derive(Default)]
pub(super) struct Locks {
    read: u64,
    revision: u64,
    pins: BTreeMap<String, String>,
}

impl Reconciler {
    pub(super) fn read_report_locks(&self, read: &GenerationRead, reset: bool) {
        let _commit = self.lock_commit();
        let mut locked = self.report_locks.lock().unwrap();
        if reset || read.revision >= locked.revision {
            locked.read += 1;
            locked.revision = read.revision;
            locked.pins = read.locked_incarnations();
        }
    }

    pub(in crate::ability_catalog) fn wake_reports(&self) {
        self.reports.changed();
    }

    fn build_sync(&self, missing_users: &BTreeSet<String>) -> Result<Snapshot, Failed> {
        // Only the watch reads or writes the ledger, so it remains stable while
        // the commit lock pairs the grants, markers and applied incarnations.
        let ledger = self.records.use_ledger().map_err(|_| Failed::Retry)?;
        let _commit = self.serving().map_err(|_| Failed::Retry)?;
        let applied = self.applied.get();
        let locked = self.report_locks.lock().unwrap().pins.clone();
        let pins: BTreeMap<_, _> = applied
            .packages
            .iter()
            .filter(|(name, entry)| locked.get(*name) == Some(&entry.incarnation))
            .map(|(name, entry)| (name.clone(), entry.incarnation.clone()))
            .collect();
        let skipped = applied.packages.len() - pins.len();
        UNALIGNED.fetch_add(skipped as u64, Relaxed);
        let markers = self.records.withdrawn().map_err(|_| Failed::Retry)?;
        let uses: Ledger = self
            .grants
            .plan_catalog(|rows| {
                Ok(rows
                    .into_iter()
                    .filter_map(|row| {
                        let incarnation = pins.get(&row.ability)?;
                        (!missing_users.contains(&row.agent_id))
                            .then(|| Use::new(&row.ability, incarnation, &row.agent_id))
                    })
                    .collect())
            })
            .map_err(|_| Failed::Retry)?;
        let users = uses
            .iter()
            .chain(&ledger)
            .map(|entry| &entry.user)
            .chain(
                markers
                    .iter()
                    .filter(|pair| pins.contains_key(&pair.ability))
                    .map(|pair| &pair.agent_id),
            )
            .filter(|user| !missing_users.contains(*user))
            .cloned()
            .collect();
        let sequence = self.reports.sequence();
        self.reports.cover_through(sequence);
        Ok(Snapshot {
            sequence,
            unaligned: skipped != 0,
            locked,
            batch: Batch {
                seen: pins
                    .into_iter()
                    .map(|(package, incarnation)| Pin {
                        package,
                        incarnation,
                    })
                    .collect(),
                uses,
                users,
            },
        })
    }

    fn take_delta(&self, through: u64) -> Result<Option<Intent>, Failed> {
        let _commit = self.serving().map_err(|_| Failed::Retry)?;
        let applied = self.applied.get();
        let locked = self.report_locks.lock().unwrap();
        while let Some(intent) = self.reports.take_through(through) {
            let still_applied = applied
                .packages
                .get(&intent.package)
                .is_some_and(|entry| entry.incarnation == intent.incarnation);
            let still_locked = locked.pins.get(&intent.package) == Some(&intent.incarnation);
            if still_applied && still_locked {
                return Ok(Some(intent));
            }
            UNALIGNED.fetch_add(1, Relaxed);
            self.reports.retry_later();
        }
        Ok(None)
    }

    fn record_positives(&self, entries: &Ledger) -> Result<(), Failed> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut ledger = self.records.use_ledger().map_err(|_| Failed::Retry)?;
        ledger.extend(entries.iter().cloned());
        self.records
            .write_use_ledger(&ledger)
            .map_err(|_| Failed::Retry)
    }

    fn check_batch_scope(&self, seen: &BTreeSet<Pin>) -> Result<(), Failed> {
        let _commit = self.serving().map_err(|_| Failed::Retry)?;
        let applied = self.applied.get();
        let locked = self.report_locks.lock().unwrap();
        if seen.iter().any(|pin| {
            locked.pins.get(&pin.package) != Some(&pin.incarnation)
                || applied.packages.get(&pin.package).map(|p| &p.incarnation)
                    != Some(&pin.incarnation)
        }) {
            UNALIGNED.fetch_add(1, Relaxed);
            return Err(Failed::Retry);
        }
        Ok(())
    }

    fn forget(&self, remove: impl Fn(&Use) -> bool) -> Result<(), Failed> {
        let mut ledger = self.records.use_ledger().map_err(|_| Failed::Retry)?;
        let previous = ledger.len();
        ledger.retain(|entry| !remove(entry));
        if ledger.len() != previous {
            self.records
                .write_use_ledger(&ledger)
                .map_err(|_| Failed::Retry)?;
        }
        Ok(())
    }
}

#[derive(Debug)]
enum Failed {
    Retry,
    Unlisted,
    Stale(BTreeSet<Pin>),
    MissingUsers(BTreeSet<String>),
    MissingPackages(BTreeSet<String>),
}

fn detail_values<'a>(detail: &'a Option<Value>, key: &str) -> impl Iterator<Item = &'a Value> {
    detail
        .as_ref()
        .and_then(|value| value[key].as_array())
        .into_iter()
        .flatten()
}

fn refusal(error: CallError, seen: &BTreeSet<Pin>) -> Failed {
    let CallError::Refused(code, detail) = error else {
        return Failed::Retry;
    };
    match code.as_str() {
        "peer_build_too_old" => Failed::Retry,
        "user_not_found" => {
            MISSING_USER.fetch_add(1, Relaxed);
            Failed::MissingUsers(
                detail_values(&detail, "users")
                    .filter(|user| user["kind"] == "agent")
                    .filter_map(|user| user["id"].as_str().map(str::to_owned))
                    .collect(),
            )
        }
        "package_not_installed" => {
            MISSING_PACKAGE.fetch_add(1, Relaxed);
            Failed::MissingPackages(
                detail_values(&detail, "packages")
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            )
        }
        "use_user_unlisted" => {
            UNLISTED.fetch_add(1, Relaxed);
            Failed::Unlisted
        }
        "use_stale" => {
            STALE.fetch_add(1, Relaxed);
            let names: BTreeSet<_> = detail_values(&detail, "packages")
                .filter_map(|p| p["package"].as_str())
                .collect();
            Failed::Stale(
                seen.iter()
                    .filter(|pin| names.contains(pin.package.as_str()))
                    .cloned()
                    .collect(),
            )
        }
        _ => Failed::Retry,
    }
}

async fn send(
    consumer: &Consumer,
    method: &'static str,
    params: Value,
    seen: &BTreeSet<Pin>,
) -> Result<(), Failed> {
    let deadline = Instant::now() + CHECK_READ_BUDGET;
    let mut route = timeout_at(deadline, consumer.opener.open())
        .await
        .map_err(|_| Failed::Retry)?
        .map_err(|error| refusal(error, seen))?;
    let reply = timeout_at(deadline, route.call(method, params))
        .await
        .map_err(|_| Failed::Retry)?
        .map_err(|error| refusal(error, seen))?;
    if !reply["generation"].is_u64()
        || !reply["incarnation"].is_string()
        || !reply["noop"].is_boolean()
    {
        return Err(Failed::Retry);
    }
    Ok(())
}

pub(in crate::ability_catalog) struct Connection<'a> {
    install: &'a Reconciler,
    read_at_connect: u64,
    observed: u64,
    initial: bool,
    missing_users: BTreeSet<String>,
}

impl<'a> Connection<'a> {
    pub(in crate::ability_catalog) fn new(install: &'a Reconciler) -> Self {
        Self {
            install,
            read_at_connect: install.report_locks.lock().unwrap().read,
            observed: install.reports.sequence(),
            initial: true,
            missing_users: BTreeSet::new(),
        }
    }

    pub(in crate::ability_catalog) async fn ready(connection: Option<&Self>) {
        match connection {
            Some(connection) => connection.install.reports.after(connection.observed).await,
            None => pending().await,
        }
    }

    pub(in crate::ability_catalog) async fn drain(&mut self, consumer: &Consumer) {
        self.observed = self.install.reports.sequence();
        if self.install.report_locks.lock().unwrap().read == self.read_at_connect {
            // Require a valid install read since connect before using the locked incarnations.
            return;
        }

        let mut outcome = if std::mem::take(&mut self.initial) || self.install.reports.dirty() {
            self.sync(consumer).await
        } else {
            self.deltas(consumer).await
        };
        let mut rebuilt = false;
        let mut reconciled = false;
        loop {
            match outcome {
                Err(Failed::Unlisted) if !rebuilt => rebuilt = true,
                Err(Failed::Stale(pins)) if !reconciled => {
                    reconciled = true;
                    if let Some(install) = consumer.installations.as_ref() {
                        let _ = install
                            .reconcile(
                                consumer.opener.as_ref(),
                                None,
                                Instant::now() + CHECK_READ_BUDGET,
                            )
                            .await;
                    }
                    // Coalesce changes made during the recovery read. If it did
                    // not align a named pin, wait for a later change.
                    self.observed = self.install.reports.sequence();
                    let applied = self.install.applied.get();
                    if !pins.iter().any(|pin| {
                        applied
                            .packages
                            .get(&pin.package)
                            .is_some_and(|entry| entry.incarnation != pin.incarnation)
                    }) {
                        self.install.reports.retry_later();
                        return;
                    }
                }
                Ok(()) => return,
                Err(failure) => {
                    if matches!(failure, Failed::Retry) {
                        FAILED.fetch_add(1, Relaxed);
                    }
                    self.install.reports.retry_later();
                    return;
                }
            }
            outcome = self.sync(consumer).await;
        }
    }

    async fn deltas(&mut self, consumer: &Consumer) -> Result<(), Failed> {
        while let Some(intent) = self.install.take_delta(self.observed)? {
            if self.missing_users.contains(&intent.agent_id) {
                continue;
            }
            let entry = Use::new(&intent.package, &intent.incarnation, &intent.agent_id);
            let method = match intent.kind {
                Kind::Set => {
                    self.install.record_positives(&[entry.clone()].into())?;
                    "catalog.use_set"
                }
                Kind::Clear => "catalog.use_clear",
            };
            let mut params = entry.wire();
            params["owner"] = json!("cerebellum");
            params["request_key"] = json!(intent.request_key);
            match send(consumer, method, params, &[entry.pin.clone()].into()).await {
                Ok(()) if intent.kind == Kind::Clear => self.install.forget(|old| *old == entry)?,
                Ok(()) | Err(Failed::MissingPackages(_)) => (),
                Err(Failed::MissingUsers(_)) => self.drop_users([intent.agent_id].into())?,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn sync(&mut self, consumer: &Consumer) -> Result<(), Failed> {
        let Snapshot {
            sequence,
            unaligned,
            locked,
            batch,
        } = self.install.build_sync(&self.missing_users)?;
        self.observed = sequence;
        let mut missing_packages = BTreeSet::new();
        for mut batch in batch.split() {
            batch.drop_users(&self.missing_users);
            batch.drop_packages(&missing_packages);
            self.sync_batch(consumer, batch, &locked, &mut missing_packages)
                .await?;
        }
        if unaligned {
            self.install.reports.retry_later();
        } else {
            self.install.reports.synced_through(sequence);
        }
        Ok(())
    }

    async fn sync_batch(
        &mut self,
        consumer: &Consumer,
        mut batch: Batch,
        locked: &BTreeMap<String, String>,
        missing_packages: &mut BTreeSet<String>,
    ) -> Result<(), Failed> {
        loop {
            self.install.check_batch_scope(&batch.seen)?;
            let key = request_key().map_err(|_| Failed::Retry)?;
            self.install.record_positives(&batch.uses)?;
            match send(consumer, SYNC, batch.params(&key), &batch.seen).await {
                Ok(()) => {
                    return self
                        .install
                        .forget(|entry| batch.covers(entry, locked) && !batch.uses.contains(entry))
                }
                Err(Failed::MissingUsers(mut users)) => {
                    users.retain(|user| batch.users.contains(user));
                    if !batch.drop_users(&users) {
                        return Ok(());
                    }
                    self.drop_users(users)?;
                    if batch.users.is_empty() {
                        return Ok(());
                    }
                }
                Err(Failed::MissingPackages(packages)) => {
                    if !batch.drop_packages(&packages) {
                        return Ok(());
                    }
                    missing_packages.extend(packages);
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn drop_users(&mut self, users: BTreeSet<String>) -> Result<(), Failed> {
        self.install.forget(|entry| users.contains(&entry.user))?;
        self.missing_users.extend(users);
        Ok(())
    }
}
