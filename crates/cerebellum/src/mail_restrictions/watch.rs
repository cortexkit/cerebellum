//! Watch lifecycle for the shared Mail marker. Markers invalidate; they never
//! supply restriction or residence facts.

use std::future::Future;

use cortexkit_bus_client::{BucketItem, BucketWatch, BusClient, ConnectionState, Error};
use tokio::{sync::watch, time::sleep};

use crate::{
    ability_catalog::marker_watch::{Triggers, WatchDials, RETRY_DELAY},
    module_runtime::shared_bus::SharedBus,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Update {
    Opened,
    MarkerChanged,
    KeyDeleted,
    Reset,
    Closed,
}

/// Receives lifecycle changes synchronously, including close on cancellation.
/// An open or invalidation asks the reader for a new inventory; the reader
/// must not wait for that read in the callback, since the watch stays active.
#[allow(dead_code, reason = "the Mail registry reader will drive this watch")]
pub(crate) async fn run(
    bus: &SharedBus,
    triggers: Option<&Triggers>,
    report: impl FnMut(Update) + Send,
) {
    watch(bus, triggers, report).await;
}

async fn watch<B: Bus + Send + Sync + 'static>(
    bus: &SharedBus<B>,
    triggers: Option<&Triggers>,
    report: impl FnMut(Update) + Send,
) {
    let mut status = Status {
        open: false,
        report,
    };
    let mut connections = WatchDials::new(bus, triggers, Some(RETRY_DELAY));
    loop {
        let client = connections.next().await;
        on_connection(&*client, &mut status).await;
    }
}

struct Status<F: FnMut(Update)> {
    open: bool,
    report: F,
}

impl<F: FnMut(Update)> Status<F> {
    fn update(&mut self, update: Update) {
        match update {
            Update::Opened => self.open = true,
            Update::Closed => self.open = false,
            _ => {}
        }
        (self.report)(update);
    }
}

impl<F: FnMut(Update)> Drop for Status<F> {
    fn drop(&mut self) {
        if self.open {
            self.update(Update::Closed);
        }
    }
}

trait Bus {
    fn state(&self) -> watch::Receiver<ConnectionState>;
    fn replacements(&self) -> watch::Receiver<u64>;
    fn open(&self) -> impl Future<Output = Result<impl Markers + Send, Error>> + Send;
}

trait Markers {
    fn next_item(&mut self) -> impl Future<Output = Result<BucketItem, Error>> + Send;
}

impl Bus for BusClient {
    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.connection_state()
    }

    fn replacements(&self) -> watch::Receiver<u64> {
        self.connection_changes()
    }

    async fn open(&self) -> Result<impl Markers + Send, Error> {
        Ok(self
            .bucket("entorhinal", "changes")?
            .watch()
            .await?
            .report_missing())
    }
}

impl Markers for BucketWatch {
    async fn next_item(&mut self) -> Result<BucketItem, Error> {
        self.next().await
    }
}

async fn on_connection(bus: &impl Bus, status: &mut Status<impl FnMut(Update)>) {
    let mut state = bus.state();
    let mut replacements = bus.replacements();
    replacements.borrow_and_update();
    // The SDK handles ordinary loss inside this connection. Stop the watch
    // before waiting for recovery, and only return for a terminal end.
    loop {
        let connected = *state.borrow_and_update() == ConnectionState::Connected;
        let changed = tokio::select! {
            biased;
            replacement = replacements.changed() => Some((true, replacement.is_err())),
            state = state.changed() => Some((connected || state.is_err(), state.is_err())),
            () = while_connected(bus, status), if connected => None,
        };
        if let Some((close, ended)) = changed {
            if close {
                status.update(Update::Closed);
            }
            if ended {
                return;
            }
        }
    }
}

async fn while_connected(bus: &impl Bus, status: &mut Status<impl FnMut(Update)>) {
    loop {
        if let Ok(mut markers) = bus.open().await {
            status.update(Update::Opened);
            let mut last_marker = None;
            loop {
                match markers.next_item().await {
                    Ok(BucketItem::Put { key, value, .. }) if key == "mail" => {
                        if last_marker.as_ref() != Some(&value) {
                            last_marker = Some(value);
                            status.update(Update::MarkerChanged);
                        }
                    }
                    Ok(BucketItem::Delete { key, .. }) if key == "mail" => {
                        last_marker = None;
                        status.update(Update::KeyDeleted);
                    }
                    Err(Error::BucketReset { .. }) => {
                        last_marker = None;
                        status.update(Update::Reset);
                    }
                    Ok(BucketItem::Missing) | Err(_) => {
                        status.update(Update::Closed);
                        break;
                    }
                    Ok(_) => {}
                }
            }
        }
        sleep(RETRY_DELAY).await;
    }
}
