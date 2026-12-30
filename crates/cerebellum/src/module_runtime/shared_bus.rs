//! One managed SDK connection for the bucket watches and the revoke reader.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use cortexkit_bus_client::{BusClient, ConnectionState};
use tokio::{sync::watch, task::JoinHandle, time::Instant};

use crate::event_publish::{ConnectionHealth, BUS_UNREACHABLE_AFTER};

#[cfg(test)]
mod tests;

type DialResult<C> = Result<Arc<Connected<C>>, Instant>;
type Connect<C> = Pin<Box<dyn Future<Output = Result<Connected<C>, ()>> + Send>>;

pub(crate) struct SharedBus<C = BusClient> {
    connect: Box<dyn Fn() -> Connect<C> + Send + Sync>,
    dial: Mutex<Option<Dial<C>>>,
    successes: watch::Sender<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DialId(u64);

pub(crate) enum WatchDial<C> {
    Live(DialId, Arc<C>),
    Failed(DialId),
    Ended(DialId),
}

struct Dial<C> {
    id: DialId,
    since: Instant,
    result: watch::Receiver<Option<DialResult<C>>>,
    task: JoinHandle<()>,
}

impl<C> Drop for Dial<C> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Connected<C> {
    client: Arc<C>,
    changes: watch::Receiver<u64>,
    health: ConnectionHealth,
}

impl<C> Connected<C> {
    fn is_live(&self) -> bool {
        self.changes.has_changed().is_ok()
    }

    fn new(
        client: C,
        changes: watch::Receiver<u64>,
        state: watch::Receiver<ConnectionState>,
    ) -> Self {
        Self {
            client: Arc::new(client),
            changes,
            health: ConnectionHealth::new(state),
        }
    }
}

#[cfg(not(test))]
impl SharedBus {
    pub(super) fn new(config: &crate::ModuleConfig) -> Self {
        use cortexkit_bus_client::BusClientOptions;
        use subc_client_rs::{consumer::ConsumerOptions, SubcConsumer};

        let path = config.connection_file_path.clone();
        let module = config.module_id.clone();
        Self::with_dial(move || {
            let path = path.clone();
            let options = BusClientOptions::new(&module).map_err(|_| ());
            async move {
                let subc = SubcConsumer::connect(&path, ConsumerOptions::default())
                    .await
                    .map_err(|_| ())?;
                let client = BusClient::connect(Arc::new(subc), options?)
                    .await
                    .map_err(|_| ())?;
                let changes = client.connection_changes();
                let state = client.connection_state();
                Ok(Connected::new(client, changes, state))
            }
        })
    }

    pub(super) fn annotate_health(&self, report: &mut crate::health_sentences::Report) {
        if self.unreachable_at(Instant::now(), crate::event_publish::unix_now_ms()) {
            crate::event_publish::annotate_bus_unreachable(report);
        }
    }
}

impl<C: Send + Sync + 'static> SharedBus<C> {
    #[cfg(test)]
    pub(crate) fn for_test<F>(connect: impl Fn() -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = Result<(C, watch::Receiver<u64>, watch::Receiver<ConnectionState>), ()>>
            + Send
            + 'static,
    {
        Self::with_dial(move || {
            let connection = connect();
            async move {
                let (client, changes, state) = connection.await?;
                Ok(Connected::new(client, changes, state))
            }
        })
    }

    fn with_dial<F>(connect: impl Fn() -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = Result<Connected<C>, ()>> + Send + 'static,
    {
        Self {
            connect: Box::new(move || Box::pin(connect())),
            dial: Mutex::new(None),
            successes: watch::Sender::new(()),
        }
    }

    pub(crate) async fn acquire(&self) -> Result<Arc<C>, ()> {
        let (_, mut result) = self.current_dial(None);
        let result = result.wait_for(Option::is_some).await.map_err(|_| ())?;
        match result.as_ref().expect("waited for a dial result") {
            Ok(connection) => Ok(connection.client.clone()),
            Err(_) => Err(()),
        }
    }

    pub(crate) fn successful_dials(&self) -> watch::Receiver<()> {
        self.successes.subscribe()
    }

    pub(crate) fn join_live(&self) -> Option<(DialId, Arc<C>)> {
        let slot = self
            .dial
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dial = slot.as_ref()?;
        let result = dial.result.borrow();
        match result.as_ref() {
            Some(Ok(connection)) if connection.is_live() => {
                Some((dial.id, connection.client.clone()))
            }
            _ => None,
        }
    }

    pub(crate) async fn acquire_for_watch(&self, after: Option<DialId>) -> WatchDial<C> {
        let (id, mut result) = self.current_dial(after);
        let Ok(result) = result.wait_for(Option::is_some).await else {
            return WatchDial::Failed(id);
        };
        match result.as_ref().expect("waited for a dial result") {
            Ok(connection) if connection.is_live() => {
                WatchDial::Live(id, connection.client.clone())
            }
            Ok(_) => WatchDial::Ended(id),
            Err(_) => WatchDial::Failed(id),
        }
    }

    fn current_dial(
        &self,
        after: Option<DialId>,
    ) -> (DialId, watch::Receiver<Option<DialResult<C>>>) {
        let mut slot = self
            .dial
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let mut since = now;
        let id = if let Some(dial) = slot.as_ref() {
            match dial.result.borrow().as_ref() {
                None if !dial.task.is_finished() => return (dial.id, dial.result.clone()),
                Some(Ok(connection)) if connection.is_live() => {
                    return (dial.id, dial.result.clone());
                }
                // A wake naming a superseded dial can observe the newer result,
                // but cannot replace it, even if the newer connection already ended.
                _ if after.is_some_and(|seen| seen != dial.id) => {
                    return (dial.id, dial.result.clone());
                }
                Some(Err(failed))
                    if now.saturating_duration_since(*failed) <= BUS_UNREACHABLE_AFTER =>
                {
                    since = dial.since;
                }
                _ => {}
            }
            DialId(dial.id.0.checked_add(1).expect("bus dial id exhausted"))
        } else {
            DialId(0)
        };
        // The shared owner, not a waiter's timeout, controls the dial's lifetime.
        let (send, result) = watch::channel(None);
        let connect = (self.connect)();
        let successes = self.successes.clone();
        let task = tokio::spawn(async move {
            let result = connect.await.map(Arc::new).map_err(|()| Instant::now());
            let succeeded = result.is_ok();
            send.send_replace(Some(result));
            if succeeded {
                successes.send_replace(());
            }
        });
        *slot = Some(Dial {
            id,
            since,
            result: result.clone(),
            task,
        });
        (id, result)
    }

    fn unreachable_at(&self, now: Instant, unix_now_ms: u64) -> bool {
        let slot = self
            .dial
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(dial) = slot.as_ref() else {
            return false;
        };
        let result = dial.result.borrow();
        match result.as_ref() {
            Some(Ok(connection)) => connection.health.unreachable_at(now, unix_now_ms),
            Some(Err(failed)) if now.saturating_duration_since(*failed) > BUS_UNREACHABLE_AFTER => {
                false
            }
            _ => now.saturating_duration_since(dial.since) >= BUS_UNREACHABLE_AFTER,
        }
    }
}
