//! Connection-owned I/O for the assigned Mail management route.

mod notice;
mod page;
pub(in crate::mail_address) mod wire;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use sha2::{Digest, Sha256};
use subc_protocol::MachineId;
use tokio::{
    sync::{watch, Mutex as AsyncMutex, OwnedMutexGuard},
    time::Instant,
};

use super::{
    checks::{self, Clock, Gate},
    index::{Index, Route},
    progress::ProgressFile,
    task::{self, State, Task},
};
use crate::{
    ability_grants::{mail_limit::CHECK_READ_BUDGET, AbilityGrants},
    mail_address::MailWorker,
    mail_restrictions,
};

pub use notice::{Notice, NoticeResponse, Queue};
pub use page::{GapRequest, StateRequest};
pub use wire::{avoided, error, source_unavailable};

type PickerResult = Result<Arc<Vec<u8>>, State>;
type PickerFlight = watch::Receiver<Option<PickerResult>>;
type Serial = Arc<OwnedMutexGuard<()>>;

pub struct Service {
    task: Task,
    restrictions: Weak<mail_restrictions::Task>,
    grants: Arc<AbilityGrants>,
    mail: Arc<MailWorker>,
    machine: Arc<MachineId>,
    data_home: PathBuf,
    wall: Clock,
    picker: Mutex<Weak<PickerFlight>>,
    serial: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    #[cfg(any(test, ability_fixtures))]
    after_save: TestPause,
}

#[cfg(any(test, ability_fixtures))]
type Pause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[cfg(any(test, ability_fixtures))]
#[derive(Clone, Default)]
pub struct TestPause(Arc<Mutex<Option<Pause>>>);

#[cfg(any(test, ability_fixtures))]
impl TestPause {
    pub fn hold(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (entered, wait) = tokio::sync::oneshot::channel();
        let (release, proceed) = tokio::sync::oneshot::channel();
        *self.0.lock().unwrap() = Some((entered, proceed));
        (wait, release)
    }

    pub async fn arrive(&self) {
        let pause = self.0.lock().unwrap().take();
        if let Some((entered, proceed)) = pause {
            let _ = entered.send(());
            let _ = proceed.await;
        }
    }
}

impl Service {
    #[cfg(not(test))]
    pub fn start(
        restrictions: &Arc<mail_restrictions::Task>,
        grants: Arc<AbilityGrants>,
        mail: Arc<MailWorker>,
        machine: MachineId,
        home: &Path,
        publish: impl Fn(task::MatchesChanged<'_>) + Send + Sync + 'static,
    ) -> Option<Self> {
        let task = Task::start(
            restrictions,
            Arc::clone(&grants),
            Arc::clone(&mail),
            machine.clone(),
            home,
            publish,
        )?;
        Some(Self::new(
            task,
            restrictions,
            grants,
            mail,
            machine,
            home,
            Arc::new(checks::clock),
        ))
    }

    fn new(
        task: Task,
        restrictions: &Arc<mail_restrictions::Task>,
        grants: Arc<AbilityGrants>,
        mail: Arc<MailWorker>,
        machine: MachineId,
        home: &Path,
        wall: Clock,
    ) -> Self {
        Self {
            task,
            restrictions: Arc::downgrade(restrictions),
            grants,
            mail,
            machine: Arc::new(machine),
            data_home: home.into(),
            wall,
            picker: Mutex::default(),
            serial: Mutex::default(),
            #[cfg(any(test, ability_fixtures))]
            after_save: TestPause::default(),
        }
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn pause_after_save(&self) -> TestPause {
        self.after_save.clone()
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn picker_waiters(&self) -> usize {
        self.picker.lock().unwrap().strong_count().saturating_sub(1)
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn simulated(
        registry: &mail_restrictions::SourceRegistry,
        mail: Arc<MailWorker>,
        wall: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        let wall = Arc::new(wall);
        let clock = Arc::clone(&wall);
        let task = Task::simulated(registry, Arc::clone(&mail), move || clock(), |_| {});
        Self::new(
            task,
            &registry.task,
            registry.store(),
            mail,
            MachineId::parse(mail_restrictions::SourceRegistry::MACHINE).unwrap(),
            registry.home(),
            wall,
        )
    }

    pub fn close(&self) {
        self.task.stop();
    }

    pub fn open(&self) -> bool {
        self.task.open()
    }

    pub fn watch(&self) -> task::StateWatch {
        self.task.watch()
    }

    pub async fn addresses(self: &Arc<Self>, deadline: Instant) -> Vec<u8> {
        let result = tokio::time::timeout_at(deadline, async {
            let flight = self.inventory_flight();
            let mut view = flight.as_ref().clone();
            loop {
                if let Some(result) = view.borrow_and_update().clone() {
                    return result;
                }
                if view.changed().await.is_err() {
                    return Err(State::Unknown);
                }
            }
        })
        .await
        .unwrap_or(Err(State::Unknown));
        result.map_or_else(wire::source_unavailable, |body| body.as_ref().clone())
    }

    fn inventory_flight(self: &Arc<Self>) -> Arc<PickerFlight> {
        let mut slot = self.picker.lock().unwrap();
        if let Some(flight) = slot.upgrade().filter(|flight| flight.borrow().is_none()) {
            return flight;
        }
        let (send, view) = watch::channel(None);
        let flight = Arc::new(view);
        *slot = Arc::downgrade(&flight);
        let in_flight = Arc::clone(&flight);
        let source = Arc::clone(self);
        tokio::spawn(async move {
            let end = Instant::now() + Duration::from_secs(10);
            let open = Arc::downgrade(&source);
            let result = source
                .mail
                .source_inventory(
                    Arc::new(move || open.upgrade().is_some_and(|source| source.open())),
                    end.into_std(),
                )
                .await
                .map_err(task::run::mail_state)
                .and_then(|inventory| {
                    let picker = inventory.picker(&source.machine).ok_or(State::Unknown)?;
                    Ok(wire::result(picker))
                });
            if let Ok(body) = &result {
                let _ = tokio::time::timeout_at(
                    end,
                    source.task.addresses_changed(Sha256::digest(body).into()),
                )
                .await;
            }
            send.send_replace(Some(result.map(Arc::new)));
            drop(in_flight);
        });
        flight
    }

    async fn routed(
        &self,
        id: &str,
        revision: u64,
        deadline: Instant,
    ) -> Result<(Arc<Index>, Route), task::NotChecked> {
        use task::NotChecked::Unavailable;
        let restrictions = self
            .restrictions
            .upgrade()
            .filter(|_| self.open())
            .ok_or(Unavailable(State::Unknown))?;
        let index = restrictions
            .assignment_index(deadline.min(Instant::now() + CHECK_READ_BUDGET))
            .await
            .ok_or(Unavailable(State::Unknown))?;
        let route = index.route(id, revision)?;
        Ok((index, route))
    }

    fn file(&self, id: &str, route: &Route) -> Result<Arc<ProgressFile>, task::NotChecked> {
        ProgressFile::new(
            &self.data_home,
            id,
            checks::binding(&self.machine, &route.owner, route.address),
        )
        .map(Arc::new)
        .map_err(|_| task::run::UNKNOWN)
    }

    async fn serial(&self, id: &str) -> Serial {
        let lock = {
            let mut all = self.serial.lock().unwrap();
            all.retain(|_, lock| lock.strong_count() != 0);
            all.get(id).and_then(Weak::upgrade).unwrap_or_else(|| {
                let lock = Arc::new(AsyncMutex::new(()));
                all.insert(id.into(), Arc::downgrade(&lock));
                lock
            })
        };
        Arc::new(lock.lock_owned().await)
    }
}
