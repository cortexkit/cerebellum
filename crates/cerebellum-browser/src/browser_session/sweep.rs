use super::*;

impl BrowserSessions {
    /// Wait for another thread's teardown of this route to finish. This joins
    /// a teardown, so it recovers a poisoned lock like the teardown does.
    /// Stop waiting if shutdown had to hold the profile because it could not
    /// confirm the browser had stopped; that session stays in the route.
    pub fn wait_until_inactive(&self, route_key: &str) {
        self.wait_for_retirement(route_key, None);
    }

    pub(crate) fn wait_for_retirement(&self, route_key: &str, session_id: Option<&str>) {
        let mut registry = recovered(self.registry());
        loop {
            let Some(cell) = registry
                .routes
                .get(route_key)
                .and_then(|route| route.active.as_ref())
                .filter(|cell| session_id.is_none_or(|id| id == cell.browser_session_id))
            else {
                return;
            };
            if recovered(cell.meta()).lifecycle == Lifecycle::CustodyHeld {
                return;
            }
            registry = recovered(registry.wait(&self.registry.1));
        }
    }

    /// Return as soon as a browser is starting or running.
    #[doc(hidden)]
    pub async fn wait_until_active(&self) {
        self.wait_until_active_after(|| {}).await;
    }

    /// `found_none` runs between the look at the sessions and the sleep.
    async fn wait_until_active_after(&self, mut found_none: impl FnMut()) {
        loop {
            // Made before the look: it also hears of a launch that comes after the
            // look and before the sleep.
            let activated = self.activated.notified();
            let active = recovered(self.registry())
                .routes
                .values()
                .any(|route| route.active.is_some());
            if active {
                return;
            }
            found_none();
            activated.await;
        }
    }

    /// Whether any browser is starting, running or being closed.
    #[cfg(any(test, browser_fixtures, target_os = "macos"))]
    #[doc(hidden)]
    pub fn any_open(&self) -> bool {
        self.active_cells_recovering()
            .iter()
            .any(|cell| !recovered(cell.meta()).lifecycle.is_settled())
    }

    /// Call it without the registry's lock, which those who wait take next.
    pub(super) fn tell_settled(&self) {
        self.registry.1.notify_all();
        self.registry.2.notify_waiters();
    }

    #[cfg(any(test, browser_fixtures, target_os = "macos"))]
    #[doc(hidden)]
    pub fn settled(&self) -> &tokio::sync::Notify {
        &self.registry.2
    }

    /// Tear down sessions whose browsers have exited. First check each for
    /// an overdue CDP command that requires killing the browser process.
    ///
    /// Asks each browser's exit probe, which never waits for a call in
    /// progress. A browser without a probe is checked through its driver slot
    /// only when that slot is free; a busy one is looked at on the next sweep,
    /// and its call in progress fails on its own if the browser is gone.
    ///
    /// A session with an operation still pending is skipped and revisited on
    /// the next sweep: its teardown would wait for that operation, and one
    /// session's stuck operation must not stall the sweep for every other.
    /// Returns (route key, session ID) pairs for the page contexts to retire.
    pub fn observe_exits_all(&self, config: &BrowserConfig) -> Vec<(String, String)> {
        #[cfg(test)]
        self.sweeps.fetch_add(1, Ordering::Relaxed);
        let mut ended = Vec::new();
        for cell in self.active_cells_recovering() {
            self.write_backstop(&cell);
            let backstop_fired = {
                let meta = recovered(cell.meta());
                if meta.lifecycle != Lifecycle::Ready
                    || (meta.terminal.is_some() && !meta.backstop_fired)
                {
                    continue;
                }
                meta.backstop_fired
            };
            // A browser the backstop killed is gone whatever its probe says.
            let exited = (backstop_fired && self.cell_killed(&cell))
                || match cell.exit_probe.get() {
                    Some(probe) => probe.generation_gone(),
                    None => cell.try_driver().is_some_and(|driver| {
                        driver
                            .as_ref()
                            .is_some_and(|process| process.generation_gone())
                    }),
                };
            if !exited {
                continue;
            }
            {
                // Checked and recorded under the same meta lock: with no
                // operation pending and the terminal set, none can be
                // admitted, so the teardown below never waits on one.
                let mut meta = recovered(cell.meta());
                if meta.lifecycle != Lifecycle::Ready
                    || meta.pending_operations != 0
                    || (meta.terminal.is_some() && !meta.backstop_fired)
                {
                    continue;
                }
                meta.terminal
                    .get_or_insert(BrowserSessionTerminalOutcome::BrowserCrashed);
            }
            cell.notify();
            // The collected session itself, not whatever the route holds
            // now, so a session that replaced it is not torn down.
            self.finish_teardown(
                &cell,
                BrowserSessionTerminalOutcome::BrowserCrashed,
                configured_grace(config),
            );
            ended.push((cell.route_key.clone(), cell.browser_session_id.clone()));
        }
        ended
    }

    /// Returns (route key, session ID) pairs for the expired page contexts.
    pub fn expire_all<C: MonotonicClock>(
        &self,
        clock: &C,
        config: &BrowserConfig,
    ) -> Vec<(String, String)> {
        self.active_cells_recovering()
            .into_iter()
            .filter(|cell| self.expire_cell(cell, clock, config))
            .map(|cell| (cell.route_key.clone(), cell.browser_session_id.clone()))
            .collect()
    }
}

#[cfg(test)]
#[path = "sweep_tests.rs"]
mod tests;
