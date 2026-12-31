//! Head claims outlive individual tool routes. The bridge still speaks Route,
//! so one original route is retained as an opaque alias for each stamped session.

use super::*;

#[derive(Clone, Debug, Eq)]
struct SessionKey {
    owner: String,
    scope_ref: String,
}

impl SessionKey {
    fn projection(&self) -> cerebellum_permissions::cingulate_client::live_call::SessionKey {
        // Head moves advance the epoch without changing tab custody. Reuse
        // the scope-owner projection with a fixed, non-identifying epoch.
        cerebellum_permissions::cingulate_client::live_call::SessionKey {
            owner: self.owner.clone(),
            scope_ref: self.scope_ref.clone(),
            scope_epoch: 0,
        }
    }

    fn new(scope: &subc_protocol::scope::ScopeStamp) -> Self {
        Self {
            owner: serde_json::to_string(&scope.owner).expect("principal serializes"),
            scope_ref: scope.scope_ref.clone(),
        }
    }
}

impl PartialEq for SessionKey {
    fn eq(&self, other: &Self) -> bool {
        self.projection() == other.projection()
    }
}

impl PartialOrd for SessionKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SessionKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.projection().cmp(&other.projection())
    }
}

impl std::hash::Hash for SessionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.projection().hash(state);
    }
}

struct SessionClaim {
    alias: Route,
    last_call: std::time::Instant,
}

#[derive(Default)]
pub(super) struct SessionClaims {
    owners: BTreeMap<SessionKey, SessionClaim>,
    #[cfg(chrome_fixtures)]
    clock: Option<std::time::Instant>,
}

impl SessionClaims {
    fn now(&self) -> std::time::Instant {
        #[cfg(chrome_fixtures)]
        if let Some(now) = self.clock {
            return now;
        }
        std::time::Instant::now()
    }
}

impl UserBrowser {
    pub fn session_route(&self, scope: &subc_protocol::scope::ScopeStamp, initial: Route) -> Route {
        let mut sessions = self.sessions.lock().unwrap();
        let now = sessions.now();
        let session = sessions
            .owners
            .entry(SessionKey::new(scope))
            .or_insert(SessionClaim {
                alias: initial,
                last_call: now,
            });
        session.last_call = now;
        session.alias
    }

    pub fn retains_route(&self, route: Route) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .owners
            .values()
            .any(|session| session.alias == route)
    }

    pub fn end_session(
        &self,
        key: &cerebellum_permissions::permission_scope::ScopeKey,
    ) -> Option<Route> {
        self.sessions
            .lock()
            .unwrap()
            .owners
            .remove(&SessionKey {
                owner: serde_json::to_string(&key.owner).expect("principal serializes"),
                scope_ref: key.scope_ref.clone(),
            })
            .map(|session| session.alias)
    }

    pub fn has_session(&self, key: &cerebellum_permissions::permission_scope::ScopeKey) -> bool {
        let sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions.owners.get(&SessionKey {
            owner: serde_json::to_string(&key.owner).expect("principal serializes"),
            scope_ref: key.scope_ref.clone(),
        }) else {
            return false;
        };
        self.state()
            .claims
            .values()
            .any(|owner| **owner == session.alias)
    }

    pub(super) fn stale_claim(
        &self,
        tab: &str,
        claimant: Route,
        routes: &dyn super::BoundRoutes,
    ) -> Option<Route> {
        let owner = self.state().claim_owner(tab)?;
        if owner == claimant {
            return None;
        }
        let mut sessions = self.sessions.lock().unwrap();
        let (key, session) = sessions
            .owners
            .iter()
            .find(|(_, session)| session.alias == owner)?;
        if sessions.now().saturating_duration_since(session.last_call)
            < std::time::Duration::from_secs(30 * 60)
            || routes.has_user_browser_session(&key.owner, &key.scope_ref)
        {
            return None;
        }
        let key = key.clone();
        sessions.owners.remove(&key);
        Some(owner)
    }

    /// A retained alias can remain live after its initial tools route closes.
    /// Check liveness without retiring the session or taking over its claims.
    pub(super) fn claim_route_is_live(
        &self,
        owner: Route,
        routes: &dyn super::BoundRoutes,
    ) -> bool {
        if routes.is_bound(owner) {
            return true;
        }
        let sessions = self.sessions.lock().unwrap();
        sessions.owners.iter().any(|(key, session)| {
            session.alias == owner
                && (sessions.now().saturating_duration_since(session.last_call)
                    < std::time::Duration::from_secs(30 * 60)
                    || routes.has_user_browser_session(&key.owner, &key.scope_ref))
        })
    }

    #[cfg(chrome_fixtures)]
    pub(super) fn set_claim_clock(&self, now: std::time::Instant) {
        self.sessions.lock().unwrap().clock = Some(now);
    }
}

#[cfg(test)]
mod rename_tests {
    use super::*;

    #[test]
    fn prefrontal_rename_tab_claim_session_survives_owner_and_epoch_changes() {
        use std::hash::{Hash, Hasher};
        for (before, after) in [
            ("prefrontal-core", "prefrontal"),
            ("prefrontal", "prefrontal-core"),
        ] {
            let mut stamp = cerebellum_permissions::computer_grants::tests::stamp("head");
            stamp.owner = subc_protocol::Principal::Reserved {
                module_id: before.into(),
            };
            let old = SessionKey::new(&stamp);
            let mut claims = SessionClaims::default();
            let alias = Route {
                channel: 1,
                epoch: 1,
            };
            claims.owners.insert(
                old.clone(),
                SessionClaim {
                    alias,
                    last_call: std::time::Instant::now(),
                },
            );
            stamp.owner = subc_protocol::Principal::Reserved {
                module_id: after.into(),
            };
            stamp.scope_epoch += 1;
            let new = SessionKey::new(&stamp);
            assert_eq!(old, new);
            assert_eq!(old.cmp(&new), std::cmp::Ordering::Equal);
            let hash = |key: &SessionKey| {
                let mut state = std::collections::hash_map::DefaultHasher::new();
                key.hash(&mut state);
                state.finish()
            };
            assert_eq!(hash(&old), hash(&new));
            assert_eq!(claims.owners.remove(&new).unwrap().alias, alias);
            stamp.scope_ref.push_str("-different");
            assert_ne!(old, SessionKey::new(&stamp));
            stamp.scope_ref = "head".into();
            stamp.owner = subc_protocol::Principal::Direct;
            assert_ne!(old, SessionKey::new(&stamp));
        }
    }
}
