use super::*;

enum NavigationStart {
    Acknowledged(Map<String, Value>),
    ClosedAfterSend,
}

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub(super) fn navigate_before_deadline<C: NavigationClock>(
        &mut self,
        context_key: &str,
        url: &str,
        wait: NavigationWait,
        deadline_ms: u64,
        tracker: &mut Tracker,
        clock: &mut C,
    ) -> Result<(), NavigationDriveError> {
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        let had_page = self.attachment.is_some();
        if had_page {
            self.ensure_attached(context_key, deadline, clock)?;
        } else {
            self.attach_page(context_key, deadline, clock)?;
        }
        let initial_tracker = had_page.then(|| tracker.clone());
        let started = self.start_page_navigation(context_key, url, deadline, tracker, clock);
        let started = match (started, initial_tracker) {
            (Err(NavigationDriveError::WindowClosed), Some(initial_tracker)) => {
                // Chrome never dispatched the navigation on the old tab.
                // Start it on one replacement within the original deadline.
                *tracker = initial_tracker;
                self.attach_page(context_key, deadline, clock)?;
                self.start_page_navigation(context_key, url, deadline, tracker, clock)?
            }
            (result, _) => result?,
        };
        let NavigationStart::Acknowledged(navigate_result) = started else {
            return Err(NavigationDriveError::ClosedDuringNavigation);
        };
        if navigate_result.get("isDownload").and_then(Value::as_bool) == Some(true)
            && self.downloads_denied
        {
            tracker.download_blocked = true;
            tracker.token("download_blocked");
        }
        if tracker.download_blocked {
            return Ok(());
        }
        if let Some(error_text) = navigate_result
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|error_text| !error_text.is_empty())
        {
            return Err(NavigationDriveError::NavigationFailed {
                error_text: error_text.to_string(),
            });
        }

        if self.continuously_serviced {
            if let Some(loader) = navigate_result.get("loaderId").and_then(Value::as_str) {
                tracker.expect_loader(loader.to_owned());
            } else {
                // Same-document navigation has no new loader and must not
                // borrow the previous document's load token.
                return Ok(());
            }
        }
        if wait == NavigationWait::None {
            return Ok(());
        }

        self.settle_navigation(context_key, tracker, deadline, |_| false, clock)
            .map_err(|error| match error {
                NavigationDriveError::WindowClosed => NavigationDriveError::ClosedDuringNavigation,
                error => error,
            })
    }

    fn start_page_navigation<C: NavigationClock>(
        &mut self,
        context_key: &str,
        url: &str,
        deadline: Instant,
        tracker: &mut Tracker,
        clock: &mut C,
    ) -> Result<NavigationStart, NavigationDriveError> {
        let attachment = self
            .attachment
            .clone()
            .ok_or(NavigationDriveError::CdpFailure)?;

        self.configure_frame_session_tracking(
            &attachment.session_id,
            deadline,
            clock,
            &mut Some((context_key, tracker)),
        )?;

        if self.continuously_serviced {
            self.enable_lifecycle_events(deadline, clock)?;
            tracker.begin_loader_fence(self.frame_generation);
        }
        let mut params = Map::new();
        params.insert("url".into(), Value::String(url.to_string()));
        let mut sent = false;
        let response = self.command_response(
            "Page.navigate",
            Some(params),
            Some(attachment.session_id.clone()),
            deadline,
            Some((context_key, tracker)),
            Some(&mut || sent = true),
            clock,
        );
        match response {
            Ok(response)
                if response
                    .error
                    .as_ref()
                    .is_some_and(crate::cdp::session_not_found) =>
            {
                Err(NavigationDriveError::WindowClosed)
            }
            // A detach alone does not say whether the site got a request.
            Err(NavigationDriveError::WindowClosed) if sent => Ok(NavigationStart::ClosedAfterSend),
            Ok(response) => response
                .result
                .map(NavigationStart::Acknowledged)
                .ok_or_else(|| NavigationDriveError::CdpFailure.at_step("Page.navigate")),
            Err(error) => Err(error),
        }
    }

    pub(super) fn ensure_attached<C: NavigationClock>(
        &mut self,
        context_key: &str,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<(), NavigationDriveError> {
        if let Some(attachment) = &self.attachment {
            return if attachment.context_key == context_key {
                Ok(())
            } else {
                Err(NavigationDriveError::CdpFailure.at_step("Target.attachToTarget"))
            };
        }
        self.check_window_open()?;
        self.attach_page(context_key, deadline, clock)
    }

    fn attach_page<C: NavigationClock>(
        &mut self,
        context_key: &str,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<(), NavigationDriveError> {
        self.ensure_downloads_denied(deadline, clock)?;

        // A dedicated target makes ownership explicit. Selecting an arbitrary
        // pre-existing tab would let one route drive a page whose custody was
        // never established for that route.
        //
        // `background: true` keeps the user's frontmost application in front.
        // Measured on macOS 27 with Chrome 153 (2026-09-23), sampling the
        // frontmost app every 100 ms: a browser launched with
        // `--no-startup-window` that then creates a foreground target (or is
        // handed a startup window, or launched via `open -g` / `open -g -j`)
        // takes focus within 0.4 s; creating the target with
        // `background: true` opens one on-screen window and focus never moves.
        // `newWindow: true` alongside it measured the same, so it is left out:
        // with no startup window Chrome must open a window for this target
        // anyway, and omitting it avoids a second window when one already
        // exists. `browser.present` is the deliberate way to front the page.
        let mut create_params = Map::new();
        create_params.insert("url".into(), Value::String("about:blank".into()));
        create_params.insert("background".into(), Value::Bool(true));
        let created = self.command(
            "Target.createTarget",
            Some(create_params),
            None,
            deadline,
            None,
            clock,
        )?;
        let target_id = required_result_string(&created, "targetId")
            .map_err(|error| error.at_step("Target.createTarget"))?;

        let mut attach_params = Map::new();
        attach_params.insert("targetId".into(), Value::String(target_id.clone()));
        attach_params.insert("flatten".into(), Value::Bool(true));
        let attached = self.command(
            "Target.attachToTarget",
            Some(attach_params),
            None,
            deadline,
            None,
            clock,
        )?;
        let session_id = required_result_string(&attached, "sessionId")
            .map_err(|error| error.at_step("Target.attachToTarget"))?;

        self.identities
            .attach(Attachment {
                target_id: target_id.clone(),
                session_id: session_id.clone(),
                frame_ids: Vec::new(),
                context_key: context_key.to_string(),
            })
            .map_err(|_| NavigationDriveError::CdpFailure.at_step("Target.attachToTarget"))?;
        self.attachment = Some(AttachedTarget {
            target_id,
            session_id,
            context_key: context_key.to_string(),
        });
        self.forget_closed_page_presses();
        self.closed_page_sessions.clear();
        self.read_settlement = Tracker::default();
        Ok(())
    }

    pub(super) fn check_window_open(&self) -> Result<(), NavigationDriveError> {
        if !self.closed_page_sessions.is_empty() {
            return Err(NavigationDriveError::WindowClosed);
        }
        Ok(())
    }

    pub(super) fn observe_page_detach(&mut self, session: &str) {
        if self
            .attachment
            .as_ref()
            .is_none_or(|a| a.session_id != session)
        {
            return;
        }
        let page = self.attachment.take().expect("checked above");
        let _ = self.identities.detach(&page.target_id, &page.session_id);
        self.closed_page_sessions.insert(page.session_id);
        self.closed_page_sessions
            .extend(self.frame_sessions.drain().map(|(_, session)| session));
        self.closed_page_sessions
            .extend(self.configured_frame_sessions.drain());
        self.closed_page_sessions
            .extend(self.focus_emulated_sessions.drain());
        self.pending_responses.retain(|_, response| {
            !response
                .session_id
                .as_ref()
                .is_some_and(|session| self.closed_page_sessions.contains(session))
        });
        self.pending_javascript_dialogs.clear();
        self.frame_revisions.clear();
        self.live_frame_parents.clear();
        self.frame_document_generations.clear();
        // Which address a closed document came from says nothing about the next one. The
        // origins that were seen on the local network stay known for the whole connection.
        self.document_peers.clear();
        self.frame_documents.clear();
        self.read_frames = None;
        self.active_frame = None;
        self.point_frame = None;
        self.point_target = None;
        self.point_viewport = None;
        self.last_snapshot_timings = None;
        self.lifecycle_events_enabled = false;
        self.read_settlement = Tracker::default();
        self.forget_closed_page_presses();
    }

    pub(super) fn forget_closed_page_presses(&self) {
        let Some(context) = crate::browser_session::drive_context() else {
            return;
        };
        for press in context.watch.held() {
            if self.is_closed_page_session(press.session_id.as_deref()) {
                context
                    .watch
                    .released(press.session_id.as_deref(), press.method, &press.control);
            }
        }
    }

    pub(super) fn is_closed_page_session(&self, session: Option<&str>) -> bool {
        session.is_some_and(|session| self.closed_page_sessions.contains(session))
    }

    pub(super) fn ensure_downloads_denied<C: NavigationClock>(
        &mut self,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<(), NavigationDriveError> {
        if !self.downloads_denied {
            // Downloads are not an admitted capability. Deny them on the root
            // session before any page opens, including login verification tabs.
            // All owned targets use Chrome's default browser context.
            self.command(
                "Browser.setDownloadBehavior",
                Some(
                    serde_json::json!({"behavior":"deny","eventsEnabled":true})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                None,
                deadline,
                None,
                clock,
            )?;
            self.downloads_denied = true;
        }
        Ok(())
    }
}
