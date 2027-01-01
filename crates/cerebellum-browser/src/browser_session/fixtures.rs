use super::*;

impl BrowserSessions {
    /// Sample connection counts and CPU time from a running browser probe.
    /// The clock runs on the owner thread without issuing a browser command or
    /// renewing the session lease.
    #[doc(hidden)]
    #[cfg(any(unix, windows))]
    pub fn connection_observation_for_test(
        &self,
        route: &str,
        clock: fn() -> u64,
    ) -> Option<serde_json::Value> {
        let cell = self.active_cell(route).ok()??;
        let worker = cell.worker.get()?;
        let (cpu, metadata) = worker
            .measure(move |process| (clock(), process.connection_metadata()))
            .ok()?;
        let metrics = worker.metrics();
        Some(json!({"thread_cpu_ns":cpu,"metadata":metadata,
            "ready_wakes":metrics.ready_wakes.load(Ordering::Relaxed),
            "longest_quantum_ns":metrics.longest_quantum_ns.load(Ordering::Relaxed),
            "longest_readable_streak_ns":metrics.longest_readable_streak_ns.load(Ordering::Relaxed)}))
    }
    #[doc(hidden)]
    #[cfg(any(unix, windows))]
    pub fn with_continuous_servicing(self, enabled: bool) -> Self {
        self.legacy_ownership.store(!enabled, Ordering::Release);
        self
    }

    #[doc(hidden)]
    pub fn wait_until_terminal_for_test(&self, route_key: &str) {
        let Some(cell) = self.active_cell_recovering(route_key) else {
            return;
        };
        let mut meta = recovered(cell.meta());
        while meta.terminal.is_none() && !meta.lifecycle.is_settled() {
            meta = recovered(meta.wait(&cell.wake));
        }
    }

    /// Poison the session registry's lock by panicking on a thread that holds
    /// it, so tests can drive every entry point over a poisoned lock.
    #[doc(hidden)]
    pub fn poison_for_test(&self) {
        let sessions = self.clone();
        let _ = std::thread::spawn(move || {
            let _guard = sessions.registry();
            panic!("poisoning the browser session registry lock for a test");
        })
        .join();
    }

    /// Poison one of the route's active session's own locks.
    #[doc(hidden)]
    pub fn poison_session_lock_for_test(&self, route_key: &str, lock: SessionLockForTest) {
        let Some(cell) = self.active_cell_recovering(route_key) else {
            return;
        };
        let _ = std::thread::spawn(move || match lock {
            SessionLockForTest::Meta => {
                let _guard = cell.meta();
                panic!("poisoning a browser session meta lock for a test");
            }
            SessionLockForTest::Driver => {
                let _guard = cell.driver();
                panic!("poisoning a browser session driver lock for a test");
            }
        })
        .join();
    }

    #[doc(hidden)]
    pub fn lease_deadline_for_test(&self, route_key: &str) -> Option<MonoInstant> {
        let retained = {
            let registry = self.registry().ok()?;
            let route = registry.routes.get(route_key)?;
            match route.active.clone() {
                Some(cell) => Err(cell),
                None => Ok(route.retained.last().map(|record| record.lease.deadline())),
            }
        };
        match retained {
            Ok(deadline) => deadline,
            Err(cell) => Some(cell.meta().ok()?.lease.deadline()),
        }
    }

    /// Size the blocking-worker pool, so tests can exhaust it.
    #[doc(hidden)]
    pub fn with_blocking_workers_for_test(mut self, size: usize) -> Self {
        self.permits = BrowserPermits(Arc::new(blocking_permits::PermitPool::new(size)));
        self
    }

    /// Shorten the extra time a write gets to finish after its call times out.
    #[doc(hidden)]
    pub fn with_backstop_slack_for_test(mut self, slack: Duration) -> Self {
        self.backstop_slack = BackstopSlack(slack);
        self
    }
}
