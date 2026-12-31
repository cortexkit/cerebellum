//! One managed SDK connection for the bucket watches and the revoke reader.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use cortexkit_bus_client::{BusClient, ConnectionState};
use tokio::{sync::watch, task::JoinHandle, time::Instant};

use crate::bus_health::{ConnectionHealth, BUS_UNREACHABLE_AFTER};

type DialResult<C> = Result<Arc<Connected<C>>, Instant>;
type Connect<C> = Pin<Box<dyn Future<Output = Result<Connected<C>, ()>> + Send>>;

pub struct SharedBus<C = BusClient> {
    connect: Box<dyn Fn() -> Connect<C> + Send + Sync>,
    dial: Mutex<Option<Dial<C>>>,
    successes: watch::Sender<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DialId(u64);

pub enum WatchDial<C> {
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

impl<C: Send + Sync + 'static> SharedBus<C> {
    pub fn with_dial<F>(connect: impl Fn() -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = Result<(C, watch::Receiver<u64>, watch::Receiver<ConnectionState>), ()>>
            + Send
            + 'static,
    {
        Self {
            connect: Box::new(move || {
                let connection = connect();
                Box::pin(async move {
                    let (client, changes, state) = connection.await?;
                    Ok(Connected::new(client, changes, state))
                })
            }),
            dial: Mutex::new(None),
            successes: watch::Sender::new(()),
        }
    }

    #[allow(
        clippy::result_unit_err,
        reason = "the dial error has no caller-visible details"
    )]
    pub async fn acquire(&self) -> Result<Arc<C>, ()> {
        let (_, mut result) = self.current_dial(None);
        let result = result.wait_for(Option::is_some).await.map_err(|_| ())?;
        match result.as_ref().expect("waited for a dial result") {
            Ok(connection) => Ok(connection.client.clone()),
            Err(_) => Err(()),
        }
    }

    pub fn successful_dials(&self) -> watch::Receiver<()> {
        self.successes.subscribe()
    }

    pub fn join_live(&self) -> Option<(DialId, Arc<C>)> {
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

    pub async fn acquire_for_watch(&self, after: Option<DialId>) -> WatchDial<C> {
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

    pub fn unreachable_at(&self, now: Instant, unix_now_ms: u64) -> bool {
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
