//! What the socket writer sends the extension: the bounded queue of action
//! messages, and the Goodbyes of ended routes.
//!
//! The daemon can end many routes in one burst, when a service holding them
//! stops. Goodbyes must not compete for the action queue's few places then: a
//! refused one would leave an ended route its tabs, and ending the connection
//! instead would drop every other agent's claims. They wait in their own list
//! on the connection. It holds only routes that sent the extension an action,
//! so it cannot grow with routes that never used the person's Chrome.
//!
//! Goodbyes go ahead of queued action messages. A tab taken over from an ended
//! route is claimed only after the extension has released it, and an action of
//! the ended route still in the queue is already cancelled, so the writer
//! drops its Attach and Dispatch.

use super::*;
use tokio::sync::Notify;

/// The Goodbyes waiting on one connection.
#[derive(Default)]
pub(super) struct Goodbyes {
    /// Routes that sent the extension an action and have not ended since.
    used: BTreeSet<Route>,
    waiting: VecDeque<Route>,
    added: Arc<Notify>,
}

impl Goodbyes {
    pub(super) fn note_action(&mut self, route: Route) {
        self.used.insert(route);
    }

    /// Queue `route`'s Goodbye. False when none is needed: the extension knows
    /// nothing of a route that sent it no action.
    pub(super) fn add(&mut self, route: Route) -> bool {
        let used = self.used.remove(&route);
        if used {
            self.waiting.push_back(route);
            self.added.notify_one();
        }
        used
    }

    pub(super) fn added(&self) -> Arc<Notify> {
        Arc::clone(&self.added)
    }
}

/// The writer's end of one connection.
pub struct Outgoing {
    bridge: UserBrowserBridge,
    epoch: u64,
    actions: mpsc::Receiver<Message>,
    added: Arc<Notify>,
    /// Taken from `actions`, and sent once no Goodbye waits.
    next: Option<Message>,
}

impl Outgoing {
    pub(super) fn new(
        bridge: UserBrowserBridge,
        epoch: u64,
        actions: mpsc::Receiver<Message>,
        added: Arc<Notify>,
    ) -> Self {
        Self {
            bridge,
            epoch,
            actions,
            added,
            next: None,
        }
    }

    /// The next message to write, or `None` once the connection is gone.
    pub async fn recv(&mut self) -> Option<Message> {
        loop {
            if let Some(message) = self.goodbye().or_else(|| self.next.take()) {
                return Some(message);
            }
            tokio::select! {
                () = self.added.notified() => {}
                // A Goodbye may have been added while this message arrived, so
                // look for one again before sending it.
                message = self.actions.recv() => self.next = Some(message?),
            }
        }
    }

    #[cfg(any(test, chrome_fixtures))]
    pub fn try_recv(&mut self) -> Option<Message> {
        self.goodbye()
            .or_else(|| self.next.take())
            .or_else(|| self.actions.try_recv().ok())
    }

    fn goodbye(&self) -> Option<Message> {
        let route = self
            .bridge
            .state()
            .connection
            .as_mut()
            .filter(|connection| connection.epoch == self.epoch)?
            .goodbyes
            .waiting
            .pop_front()?;
        Some(Message {
            id: 0,
            epoch: self.epoch,
            body: MessageBody::Goodbye { route },
        })
    }
}
