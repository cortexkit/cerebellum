use super::*;
use cerebellum_core::identity::RouteIdentity;

impl BrowserSessions {
    /// Install a test browser without matching the current launch attempt.
    ///
    /// Returns the session id, its lease, and whether a close won the race
    /// while the browser was starting. The closing operation owns teardown then.
    /// Use [`Self::try_establish_ready`] to get a refused browser back.
    #[cfg(any(test, browser_fixtures))]
    pub fn establish_ready<C: MonotonicClock>(
        &self,
        route_key: &str,
        disposition: ProfileDisposition,
        config: &BrowserConfig,
        clock: &C,
        process: Box<dyn OwnedBrowserProcess>,
        cleanup: Box<dyn SessionCleanup>,
    ) -> Option<(String, BrowserLease, bool)> {
        self.try_establish_ready(route_key, disposition, config, clock, process, cleanup)
            .ok()
    }

    /// [`Self::establish_ready`], handing a refused browser back.
    #[cfg(any(test, browser_fixtures))]
    pub fn try_establish_ready<C: MonotonicClock>(
        &self,
        route_key: &str,
        disposition: ProfileDisposition,
        config: &BrowserConfig,
        clock: &C,
        process: Box<dyn OwnedBrowserProcess>,
        cleanup: Box<dyn SessionCleanup>,
    ) -> Result<(String, BrowserLease, bool), UnestablishedBrowser> {
        self.try_establish_matching_slot(
            route_key,
            None,
            disposition,
            config,
            clock,
            UnestablishedBrowser { process, cleanup },
        )
    }

    #[doc(hidden)]
    pub fn guard_launch_attempt<'a>(
        &'a self,
        route_key: &'a str,
        session_id: &'a str,
    ) -> LaunchAttemptGuard<'a> {
        LaunchAttemptGuard {
            sessions: self,
            route_key,
            session_id,
        }
    }

    /// Give back a launch slot whose launch failed before readiness.
    pub fn abandon_launch_slot(&self, route_key: &str) {
        self.abandon_matching_launch_slot(route_key, None);
    }

    pub(crate) fn abandon_launch_attempt(&self, route_key: &str, session_id: &str) {
        self.abandon_matching_launch_slot(route_key, Some(session_id));
    }

    fn abandon_matching_launch_slot(&self, route_key: &str, session_id: Option<&str>) {
        let removed = {
            let mut registry = recovered(self.registry());
            let Some(route) = registry.routes.get_mut(route_key) else {
                return;
            };
            let Some(cell) = route.active.as_ref() else {
                return;
            };
            if session_id.is_some_and(|expected| expected != cell.browser_session_id) {
                return;
            }
            // Marked while the registry lock is still held, so an
            // establishment that already found this session sees it abandoned
            // and hands its browser back instead of installing it.
            {
                let mut meta = recovered(cell.meta());
                if meta.lifecycle != Lifecycle::Launching {
                    return;
                }
                meta.lifecycle = Lifecycle::Abandoned;
            }
            route.active.take()
        };
        if let Some(cell) = removed {
            cell.notify();
        }
        self.tell_settled();
    }
}

#[doc(hidden)]
pub struct LaunchAttemptGuard<'a> {
    sessions: &'a BrowserSessions,
    route_key: &'a str,
    session_id: &'a str,
}

impl Drop for LaunchAttemptGuard<'_> {
    fn drop(&mut self) {
        self.sessions
            .abandon_launch_attempt(self.route_key, self.session_id);
    }
}

/// Owns the launched process until it is handed to the session table.
pub(crate) struct PendingBrowser {
    browser: Option<UnestablishedBrowser>,
    grace: Duration,
    pub(crate) executable_identity_checkpoints: ExecutableIdentityCheckpoints,
}

impl PendingBrowser {
    pub(crate) fn new(browser: LaunchedBrowser, config: &BrowserConfig) -> Self {
        Self {
            browser: Some(UnestablishedBrowser {
                process: browser.process,
                cleanup: browser.cleanup,
            }),
            grace: configured_grace(config),
            executable_identity_checkpoints: browser.executable_identity_checkpoints,
        }
    }

    pub(crate) fn establish<C: MonotonicClock>(
        &mut self,
        sessions: &BrowserSessions,
        identity: &RouteIdentity,
        session_id: &str,
        config: &BrowserConfig,
        clock: &C,
    ) -> Result<(String, BrowserLease, bool), ()> {
        let browser = self.browser.take().expect("one establishment per launch");
        match sessions.try_establish_matching_slot(
            &identity.conversation_key,
            Some(session_id),
            identity.profile_disposition,
            config,
            clock,
            browser,
        ) {
            Ok(ready) => Ok(ready),
            Err(browser) => {
                self.browser = Some(browser);
                Err(())
            }
        }
    }

    pub(crate) async fn reap(mut self) -> Value {
        tokio::task::spawn_blocking(move || {
            let browser = self.browser.take().expect("refused browser to reap");
            reap_unpublished(browser, self.grace)
        })
        .await
        .unwrap_or_else(|_| json!({"outcome":"internal_failure"}))
    }
}

impl Drop for PendingBrowser {
    fn drop(&mut self) {
        if let Some(browser) = self.browser.take() {
            let grace = self.grace;
            // A dropped task or blocking result can still own a live child.
            // Reap off the runtime thread, even while the runtime shuts down.
            // If thread creation fails, leave the durable claim for recovery.
            let _ = std::thread::Builder::new()
                .name("browser-launch-reap".into())
                .spawn(cerebellum_core::thread_entry::protect(move || {
                    reap_unpublished(browser, grace);
                }));
        }
    }
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
fn reap_unpublished(browser: UnestablishedBrowser, _grace: Duration) -> Value {
    crate::browser_launch_service::reap_unpublished(browser)
}

#[cfg(not(all(windows, windows_agent_browser_reviewed)))]
fn reap_unpublished(mut browser: UnestablishedBrowser, grace: Duration) -> Value {
    if teardown_process_with_grace(browser.process.as_mut(), grace).is_err() {
        return json!({"outcome":"cleanup_failure", "stage":CleanupStage::Reap.as_str()});
    }
    browser
        .cleanup
        .set_terminal_outcome(BrowserSessionTerminalOutcome::ConnectorFailure);
    match browser.cleanup.after_reap() {
        Ok(_) => json!({"outcome":"internal_failure"}),
        Err(stage) => json!({"outcome":"cleanup_failure", "stage":stage.as_str()}),
    }
}
