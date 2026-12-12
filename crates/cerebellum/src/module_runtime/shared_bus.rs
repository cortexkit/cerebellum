//! One managed SDK connection for the install watch and the revoke reader.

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
}

struct Dial<C> {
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

    pub(super) fn annotate_health(
        &self,
        report: &mut subc_protocol::session::ModuleControlResponse,
    ) {
        if self.unreachable_at(Instant::now(), crate::event_publish::unix_now_ms()) {
            crate::event_publish::annotate_bus_unreachable(report);
        }
    }
}

impl<C: Send + Sync + 'static> SharedBus<C> {
    fn with_dial<F>(connect: impl Fn() -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = Result<Connected<C>, ()>> + Send + 'static,
    {
        Self {
            connect: Box::new(move || Box::pin(connect())),
            dial: Mutex::new(None),
        }
    }

    pub(crate) async fn acquire(&self) -> Result<Arc<C>, ()> {
        let mut result = self.current_dial();
        let result = result.wait_for(Option::is_some).await.map_err(|_| ())?;
        match result.as_ref().expect("waited for a dial result") {
            Ok(connection) => Ok(connection.client.clone()),
            Err(_) => Err(()),
        }
    }

    fn current_dial(&self) -> watch::Receiver<Option<DialResult<C>>> {
        let mut slot = self
            .dial
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let mut since = now;
        if let Some(dial) = slot.as_ref() {
            match dial.result.borrow().as_ref() {
                None if !dial.task.is_finished() => return dial.result.clone(),
                Some(Ok(connection)) if connection.changes.has_changed().is_ok() => {
                    return dial.result.clone();
                }
                Some(Err(failed))
                    if now.saturating_duration_since(*failed) <= BUS_UNREACHABLE_AFTER =>
                {
                    since = dial.since;
                }
                _ => {}
            }
        }
        // The shared owner, not a waiter's timeout, controls the dial's lifetime.
        let (send, result) = watch::channel(None);
        let connect = (self.connect)();
        let task = tokio::spawn(async move {
            send.send_replace(Some(
                connect.await.map(Arc::new).map_err(|()| Instant::now()),
            ));
        });
        *slot = Some(Dial {
            since,
            result: result.clone(),
            task,
        });
        result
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
