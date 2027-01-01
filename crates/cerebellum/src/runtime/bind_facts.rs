//! The accepted identity and effective scope retained for each bound route.

use crate::{scope_watch, tool_display, user_browser_bridge};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub use cerebellum_core::identity::AcceptedBindFacts;

/// Accepted bind facts retained for the lifetime of a route.
///
/// This is an in-memory route table, not a profile registry or storage layer.
/// It lets data-plane frames inherit the identity and effective scope that the
/// daemon accepted on `route.bind`.
#[derive(Clone, Default)]
pub struct RouteBindings {
    pub(crate) inner: Arc<RwLock<HashMap<(u16, u32), AcceptedBindFacts>>>,
    pub(crate) removed: Arc<tokio::sync::Notify>,
    /// When each bound route's bind was accepted, as a sequence number that
    /// only grows. Re-recording an already-bound route's facts keeps its
    /// place. Writers lock `inner` before this; `bind_sequence` locks this
    /// alone or while `inner` is held, never the other way round.
    pub(crate) bind_order: Arc<std::sync::Mutex<BindOrder>>,
    pub(crate) display: Arc<tool_display::Records>,
}

#[derive(Default)]
pub(crate) struct BindOrder {
    next: u64,
    sequence: HashMap<(u16, u32), u64>,
}

impl RouteBindings {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn insert(&self, channel: u16, epoch: u32, facts: AcceptedBindFacts) {
        if let Ok(mut routes) = self.inner.write() {
            routes.insert((channel, epoch), facts);
            let mut order = self
                .bind_order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next = order.next;
            if let std::collections::hash_map::Entry::Vacant(entry) =
                order.sequence.entry((channel, epoch))
            {
                entry.insert(next);
                order.next += 1;
            }
        }
    }

    /// The order in which this route's bind was accepted among all routes
    /// bound now or before; lower is older.
    pub(crate) fn bind_sequence(&self, channel: u16, epoch: u32) -> Option<u64> {
        self.bind_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sequence
            .get(&(channel, epoch))
            .copied()
    }

    /// Keep a ready reply enqueue on the same side of an unbind as its
    /// checked route. Contention is not proof that the route has ended.
    #[cfg(any(test, module_fixtures, mail_source_reviewed))]
    pub(crate) fn try_at_bind<T>(
        &self,
        key: (u16, u32),
        sequence: u64,
        f: impl FnOnce(&AcceptedBindFacts) -> T,
    ) -> Result<Option<T>, ()> {
        let routes = self.inner.try_read().map_err(|_| ())?;
        let order = self.bind_order.try_lock().map_err(|_| ())?;
        if order.sequence.get(&key) != Some(&sequence) {
            return Ok(None);
        }
        Ok(routes.get(&key).map(f))
    }

    pub(crate) fn get(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        self.inner
            .read()
            .ok()
            .and_then(|routes| routes.get(&(channel, epoch)).cloned())
    }

    /// Return the facts recorded when this route was bound, unchanged.
    #[doc(hidden)]
    #[cfg(any(test, module_fixtures))]
    pub fn accepted_bind_for_test(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        self.get(channel, epoch)
    }

    /// Record a route's facts without a control bind, for fixtures that need a
    /// head or run route under an exact scope the control path would have to
    /// mint first.
    #[doc(hidden)]
    #[cfg(any(test, module_fixtures))]
    pub fn insert_for_test(&self, channel: u16, epoch: u32, facts: AcceptedBindFacts) {
        self.insert(channel, epoch, facts);
    }

    /// Every route's scope stamp, for fixtures that must see what a union
    /// walks.
    #[doc(hidden)]
    #[cfg(any(test, module_fixtures))]
    pub fn scope_stamps_for_test(&self) -> Vec<subc_protocol::scope::ScopeStamp> {
        self.inner
            .read()
            .unwrap()
            .values()
            .filter_map(|facts| facts.scope.clone())
            .collect()
    }

    pub(crate) fn remove(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        let facts = self.inner.write().ok().and_then(|mut routes| {
            self.bind_order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sequence
                .remove(&(channel, epoch));
            routes.remove(&(channel, epoch))
        });
        self.removed.notify_waiters();
        facts
    }

    pub(crate) async fn closed(&self, channel: u16, epoch: u32) {
        loop {
            let removed = self.removed.notified();
            tokio::pin!(removed);
            // Subscribe before checking so an unbind between the check and the
            // wait cannot leave a detached grant question alive on a dead route.
            removed.as_mut().enable();
            if self.get(channel, epoch).is_none() {
                return;
            }
            removed.await;
        }
    }

    /// Only a route admitted to act in a conversation can keep it alive.
    /// Another caller's bind may carry the same string as an attribution label.
    pub(crate) fn carries_conversation(&self, conversation_key: &str) -> bool {
        self.inner.read().ok().is_some_and(|routes| {
            routes.values().any(|facts| {
                facts.admits_session_calls() && facts.identity.conversation_key == conversation_key
            })
        })
    }

    /// Whether any admitted session route was stamped with this scope.
    pub(crate) fn carries_scope(&self, key: &scope_watch::ScopeKey) -> bool {
        !self.conversations_under_scope(key).is_empty()
    }

    /// The admitted conversations of the routes stamped with this session scope.
    pub(crate) fn conversations_under_scope(
        &self,
        key: &scope_watch::ScopeKey,
    ) -> std::collections::BTreeSet<String> {
        self.inner
            .read()
            .map(|routes| {
                routes
                    .values()
                    .filter(|facts| facts.admits_session_calls())
                    .filter(|facts| facts.scope.as_ref().is_some_and(|stamp| key.names(stamp)))
                    .map(|facts| facts.identity.conversation_key.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Exact head-scope routes whose person-browser state ends with that scope.
    pub(crate) fn user_browser_head_routes_under_scope(
        &self,
        key: &scope_watch::ScopeKey,
    ) -> Vec<user_browser_bridge::Route> {
        self.inner
            .read()
            .expect("route bindings lock poisoned")
            .iter()
            .filter(|(_, facts)| facts.admits_session_calls())
            .filter(|(_, facts)| {
                facts.scope.as_ref().is_some_and(|stamp| {
                    stamp.kind == subc_protocol::scope::ScopeKind::Head && key.names(stamp)
                })
            })
            .map(|(&(channel, epoch), _)| user_browser_bridge::Route { channel, epoch })
            .collect()
    }
}
