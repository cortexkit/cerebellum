use super::*;
use crate::{browser_session::BrowserSessions, BrowserConfig};
use cerebellum_core::clock::MonotonicClock;

impl BrowserPlane {
    /// Test seam for the per-context dispatch lane.
    ///
    /// The lane's mutual exclusion is an ordering property with no observable
    /// effect on any single call's result, so it cannot be asserted through the
    /// public dispatch surface alone.  Exposing the guard lets a test hold two
    /// lanes concurrently and observe that the same context never grants both.
    #[doc(hidden)]
    pub async fn lane_for_test(&self, key: &str) -> OwnedMutexGuard<()> {
        self.lane(key).await
    }

    pub(super) async fn lane(&self, key: &str) -> OwnedMutexGuard<()> {
        let lane = {
            let mut lanes = self.lanes.lock().await;
            // Guards and waiters keep the strong reference. Never remove a
            // live lane: replacing it would let two calls bypass each other.
            lanes.retain(|_, lane| lane.strong_count() > 0);
            match lanes.get(key).and_then(std::sync::Weak::upgrade) {
                Some(lane) => lane,
                None => {
                    let lane = Arc::new(Mutex::new(()));
                    lanes.insert(key.to_string(), Arc::downgrade(&lane));
                    lane
                }
            }
        };
        lane.lock_owned().await
    }
    pub async fn open_context(&self, identity: RouteIdentity) -> Result<(), BrowserError> {
        let _lane = self.lane(&identity.conversation_key).await;
        self.replace_context(identity, None, || Ok(())).await
    }

    pub(crate) async fn publish_session_context<T, E>(
        &self,
        identity: RouteIdentity,
        session_id: &str,
        publish: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        // A page call must not see the new driver with the previous browser's
        // state. Keep dispatch behind the lane until both are installed.
        let _lane = self.lane(&identity.conversation_key).await;
        self.replace_context(identity, Some(session_id), publish)
            .await
    }

    async fn replace_context<T, E>(
        &self,
        identity: RouteIdentity,
        session_id: Option<&str>,
        publish: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let mut state = self.state.lock().await;
        // A refused driver never owns the page state, even briefly.
        let result = publish()?;
        // A relaunch can overtake cleanup of the previous context. Discard its
        // page state here rather than making the new browser wait for cleanup.
        // Snapshot and ref counters carry over without their old bindings:
        // restarting either counter would mint names a caller may still hold,
        // allowing a stale name to address a different page. Snapshot ids
        // also mix in the new context's random nonce, which keeps them
        // distinct even when the module restarts and the counter is lost.
        let key = identity.conversation_key.clone();
        let next_snapshot_seed = state
            .contexts
            .get(&key)
            .map_or(state.retired_snapshot_seed, |previous| {
                previous.next_snapshot_seed
            });
        let mut refs = state.retired_refs.next_document();
        if let Some(previous) = state.contexts.get(&key) {
            refs.advance_past(&previous.refs);
        }
        let mut context = ContextState::new(identity);
        context.browser_session_id = session_id.map(str::to_owned);
        context.refs = refs;
        context.next_snapshot_seed = next_snapshot_seed;
        let replaced = state.contexts.insert(key.clone(), context).is_some();
        // Dialogs, downloads and policy rejections queued for the previous
        // browser describe pages that no longer exist; surfacing them from
        // browser.wait_for on the new browser would report events it never had.
        state.late_events.remove(&key);
        if replaced {
            state.invocations.remove(&key);
            drop(state);
            self.journal.lock().await.invocations.remove(&key);
            self.grants
                .lock()
                .await
                .declined_sites()
                .end_conversation(&key);
        }
        Ok(result)
    }

    pub async fn end_context(&self, identity: &RouteIdentity, _crashed: bool) {
        self.end_context_inner(&identity.conversation_key, None)
            .await;
    }

    pub(crate) async fn end_session_context(&self, key: &str, session_id: &str) {
        self.end_context_inner(key, Some(session_id)).await;
    }

    async fn end_context_inner(&self, key: &str, session_id: Option<&str>) {
        let lane = self.lane(key).await;
        {
            let mut state = self.state.lock().await;
            // An old close or sweep can reach the lane after a relaunch. Check
            // the context's owner under the same lane used to replace it.
            if session_id.is_some()
                && state
                    .contexts
                    .get(key)
                    .and_then(|context| context.browser_session_id.as_deref())
                    != session_id
            {
                return;
            }
            if let Some(mut context) = state.contexts.remove(key) {
                context.snapshots.begin_teardown();
                let _ = context.snapshots.complete_teardown();
                // One lifetime-wide watermark prevents retired names from
                // being recycled without keeping a tombstone per conversation.
                state.retired_refs.advance_past(&context.refs);
                state.retired_snapshot_seed =
                    state.retired_snapshot_seed.max(context.next_snapshot_seed);
            }
            state.invocations.remove(key);
            state.late_events.remove(key);
        }
        self.journal.lock().await.invocations.remove(key);
        self.grants
            .lock()
            .await
            .declined_sites()
            .end_conversation(key);
        drop(lane);
        self.lanes
            .lock()
            .await
            .retain(|_, lane| lane.strong_count() > 0);
    }

    /// Sweep for as long as a browser is active, and sleep without a timer when none is.
    pub(crate) async fn keep_sweeping<C: MonotonicClock + Send + Sync + 'static>(
        self: Arc<Self>,
        sessions: BrowserSessions,
        clock: Arc<C>,
        config: BrowserConfig,
    ) {
        let period = Duration::from_millis(
            config
                .browser_idle_timeout_ms
                .min(config.browser_exit_observation_deadline_ms)
                .min(50),
        );
        loop {
            sessions.wait_until_active().await;
            tokio::time::sleep(period).await;
            self.sweep_owned_contexts(sessions.clone(), Arc::clone(&clock), config.clone())
                .await;
        }
    }

    pub(crate) async fn sweep_owned_contexts<C: MonotonicClock + Send + Sync + 'static>(
        &self,
        sessions: BrowserSessions,
        clock: Arc<C>,
        config: BrowserConfig,
    ) {
        let ended = tokio::task::spawn_blocking(move || {
            let mut ended = sessions.observe_exits_all(&config);
            ended.extend(sessions.expire_all(clock.as_ref(), &config));
            ended
        })
        .await;
        if let Ok(ended) = ended {
            for (key, session_id) in ended {
                self.end_session_context(&key, &session_id).await;
            }
        }
    }
}
