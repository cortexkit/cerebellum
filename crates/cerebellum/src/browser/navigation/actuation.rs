use super::*;
use crate::browser::keys::KeyTarget;

#[cfg(test)]
pub(super) mod order_tests;

const PRESS_OBJECTS: &str = "cerebellum-press-guard";

fn press_call(object: &str, arguments: Vec<Value>) -> Value {
    serde_json::json!({"objectId":object,"arguments":arguments,"functionDeclaration":crate::user_browser::functions::PRESS_GUARD,"returnByValue":true})
}

fn press_world_gone(error: &Map<String, Value>) -> bool {
    error
        .get("message")
        .and_then(Value::as_str)
        .is_some_and(|message| {
            matches!(
                message.trim_end_matches('.'),
                "Could not find object with given id"
                    | "Cannot find context with specified id"
                    | "Execution context was destroyed"
                    | "Inspected target navigated or closed"
                    | "No session with given id"
            )
        })
}

pub(super) struct PressTarget<'a> {
    pub node: &'a BackendNodeIdentity,
    pub alternate: Option<u64>,
    pub seen: u64,
    pub client: BrowserClickPosition,
}

pub(super) type PreparedPoint<'a> = (
    Option<(String, BrowserClickPosition)>,
    Tracker,
    &'a BackendNodeIdentity,
);

pub(super) enum Input<'a> {
    Mouse(BrowserClickPosition, Option<PressTarget<'a>>),
    Key(crate::browser::keys::Key),
}

impl Input<'_> {
    fn event(&self, down: bool) -> (&'static str, Map<String, Value>, BrowserInputEvent) {
        match *self {
            Self::Mouse(position, _) => {
                let (kind, event) = if down {
                    ("mousePressed", BrowserInputEvent::Press(position))
                } else {
                    ("mouseReleased", BrowserInputEvent::Release(position))
                };
                let mut params = mouse_event_params(kind, position);
                params.insert("button".into(), Value::String("left".into()));
                params.insert("clickCount".into(), Value::Number(1.into()));
                (MOUSE_EVENT, params, event)
            }
            Self::Key(key) => (
                KEY_EVENT,
                crate::browser::keys::event(key, down)
                    .as_object()
                    .expect("CDP command parameters")
                    .clone(),
                if down {
                    BrowserInputEvent::KeyPress
                } else {
                    BrowserInputEvent::KeyRelease
                },
            ),
        }
    }
}

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub(super) fn click_point_with_clock<C: NavigationClock>(
        &mut self,
        context_key: &str,
        position: BrowserClickPosition,
        deadline_ms: u64,
        input_dispatched: &mut dyn FnMut(BrowserInputEvent),
        clock: &mut C,
        prepared: Option<PreparedPoint<'_>>,
    ) -> Result<BrowserClickOutcome, ClickPointDriveError> {
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        self.ensure_attached(context_key, deadline, clock)?;
        let attachment = self
            .attachment
            .clone()
            .filter(|attachment| attachment.context_key == context_key)
            .ok_or(NavigationDriveError::CdpFailure)?;
        // A scroll between classification and dispatch can invalidate the picture.
        let visual = self.read_css_visual_viewport(&attachment.session_id, deadline, clock)?;
        self.check_point_viewport(&visual)?;
        let viewport = visual.rect;
        match geometry::require_point_in_viewport(position.x_css, position.y_css, viewport) {
            Ok(()) => {}
            Err(geometry::GeometryError::OutsideViewport) => {
                return Err(ClickPointDriveError::OutsideViewport(ViewportRefusal {
                    position,
                    viewport,
                }));
            }
            Err(_) => return Err(NavigationDriveError::CdpFailure.into()),
        }
        let (target, tracker, node) = match prepared {
            Some((target, tracker, node)) => (target, tracker, Some(node)),
            None => (
                None,
                self.prepare_actuation(&attachment.session_id, deadline, clock)?,
                None,
            ),
        };
        let (session, local) = target.unwrap_or((attachment.session_id, position));
        let guard = if let Some(node) = node {
            let client = self.press_client_point(&node.frame_id, local, deadline, clock)?;
            Some(PressTarget {
                node,
                alternate: None,
                seen: node.backend_node_id,
                client,
            })
        } else {
            None
        };
        let outcome = self.send_input(
            context_key,
            &session,
            Input::Mouse(local, guard),
            tracker,
            deadline,
            deadline_ms,
            input_dispatched,
            clock,
        )?;
        // Return the point in the screenshot, not the child session's point.
        Ok(match outcome {
            BrowserClickOutcome::Clicked { navigation, .. } => BrowserClickOutcome::Clicked {
                position,
                navigation,
            },
            BrowserClickOutcome::JavaScriptDialogDismissed {
                dialogs,
                navigation,
                ..
            } => BrowserClickOutcome::JavaScriptDialogDismissed {
                position,
                dialogs,
                navigation,
            },
            other => other,
        })
    }

    fn arm_press(
        target: &PressTarget<'_>,
        mut command: impl FnMut(&str, Value) -> Result<Map<String, Value>, NavigationDriveError>,
    ) -> Result<String, NavigationDriveError> {
        let gone = |method: &str| NavigationDriveError::NodeUnavailable {
            method: method.into(),
        };
        let world = command(
            "Page.createIsolatedWorld",
            serde_json::json!({"frameId":target.node.frame_id,"worldName":PRESS_OBJECTS}),
        )?;
        let context = world
            .get("executionContextId")
            .and_then(Value::as_u64)
            .filter(|id| *id != 0)
            .ok_or_else(|| gone("Page.createIsolatedWorld"))?;
        let mut resolve = |backend: u64| {
            command("DOM.resolveNode", serde_json::json!({"backendNodeId":backend,"executionContextId":context,"objectGroup":PRESS_OBJECTS}))?
                .get("object").and_then(|object| object["objectId"].as_str()).map(str::to_owned)
                .ok_or_else(|| gone("DOM.resolveNode"))
        };
        let object = resolve(target.node.backend_node_id)?;
        let mut resolve_optional = |backend| match resolve(backend) {
            Ok(object) => Ok(Some(object)),
            Err(NavigationDriveError::NodeUnavailable { .. }) => Ok(None),
            Err(error) => Err(error),
        };
        let alternate = target
            .alternate
            .map(&mut resolve_optional)
            .transpose()?
            .flatten();
        let resolved_seen;
        let seen = if target.seen == target.node.backend_node_id {
            Some(object.as_str())
        } else if target.alternate == Some(target.seen) {
            alternate.as_deref()
        } else {
            resolved_seen = resolve_optional(target.seen)?;
            resolved_seen.as_deref()
        };
        let node_arg = |id: Option<&str>| match id {
            Some(id) => serde_json::json!({"objectId":id}),
            None => serde_json::json!({"value":null}),
        };
        let args = vec![
            serde_json::json!({"value":"arm"}),
            serde_json::json!({"value":target.client.x_css}),
            serde_json::json!({"value":target.client.y_css}),
            node_arg(alternate.as_deref()),
            node_arg(seen),
        ];
        let reply = command("Runtime.callFunctionOn", press_call(&object, args))?;
        if reply.get("exceptionDetails").is_some()
            || !reply
                .get("result")
                .is_some_and(|result| result["value"] == true)
        {
            return Err(gone("Runtime.callFunctionOn"));
        }
        Ok(object)
    }

    pub fn press_key_classified(
        &mut self,
        context: &str,
        target: &KeyTarget,
        deadline_ms: u64,
        input_dispatched: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        let mut clock = SystemNavigationClock;
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(ClickDriveError::Navigation(
                NavigationDriveError::CdpFailure,
            ))?;
        self.ensure_attached(context, deadline, &mut clock)
            .map_err(ClickDriveError::Navigation)?;
        let attachment = self
            .frame_attachment(&target.node)
            .map_err(ClickDriveError::Navigation)?;
        for focused in [false, true] {
            if let Some(frame) = self.active_frame.clone() {
                if !self
                    .prepare_frame(context, &frame, deadline_ms)
                    .map_err(ClickDriveError::Navigation)?
                {
                    return Err(ClickDriveError::ClassificationChanged);
                }
            }
            let nodes = self
                .flattened_dom_nodes_before(&attachment, deadline, &mut clock)
                .map_err(ClickDriveError::Navigation)?
                .map_err(|_| ClickDriveError::ClassificationChanged)?;
            let node = BackendNodeIdentity {
                backend_node_id: element_of_pseudo(&nodes, target.node.backend_node_id),
                ..target.node.clone()
            };
            let live = document_origin(&target.origin).and_then(|origin| {
                build_non_type_classification(
                    &nodes,
                    &node,
                    target.expected.document_epoch,
                    &origin,
                )
            });
            if !live
                .is_ok_and(|record| target.key.matches_classification(&target.expected, &record))
            {
                return Err(ClickDriveError::ClassificationChanged);
            }
            shown::check(&nodes, target.node.backend_node_id, target.shown.as_ref())
                .map_err(|change| ClickDriveError::words_changed(change, focused))?;
            if !focused {
                let mut command = |method, params: Value| {
                    self.command(
                        method,
                        params.as_object().cloned(),
                        Some(attachment.session_id.clone()),
                        deadline,
                        None,
                        &mut clock,
                    )
                    .map_err(ClickDriveError::Navigation)
                };
                command(
                    "Emulation.setFocusEmulationEnabled",
                    serde_json::json!({"enabled":true}),
                )?;
                command(
                    "DOM.focus",
                    serde_json::json!({"backendNodeId":target.node.backend_node_id}),
                )?;
            }
        }
        // Everything that takes time comes before the focus check.
        let tracker = self
            .prepare_actuation(&attachment.session_id, deadline, &mut clock)
            .map_err(ClickDriveError::Navigation)?;
        let mut command = |method: &str, params: Value| {
            self.command(
                method,
                params.as_object().cloned(),
                Some(attachment.session_id.clone()),
                deadline,
                None,
                &mut clock,
            )
            .map_err(ClickDriveError::Navigation)
        };
        command("Runtime.enable", Value::Null)?;
        let Some(object_id) = input_focus::resolve(&target.node, &mut command)? else {
            return Err(ClickDriveError::ClassificationChanged);
        };
        let focus_lost = || {
            ClickDriveError::Intercepted(serde_json::json!({"reason_code":"type_focus_not_ready"}))
        };
        if !input_focus::watch(&object_id, &mut command)? {
            return Err(focus_lost());
        }
        let outcome = self
            .send_input(
                context,
                &attachment.session_id,
                Input::Key(target.key),
                tracker,
                deadline,
                deadline_ms,
                input_dispatched,
                &mut clock,
            )
            .map_err(ClickDriveError::Navigation)?;
        // The old document is gone when the key made the page load another one.
        let same_document = matches!(
            &outcome,
            BrowserClickOutcome::KeyPressed {
                navigation: ClickNavigation::NoneObserved { .. }
                    | ClickNavigation::SameDocument { .. },
                ..
            }
        );
        if same_document
            && !input_focus::arrived(&object_id, |method, params| {
                self.command(
                    method,
                    params.as_object().cloned(),
                    Some(attachment.session_id.clone()),
                    deadline,
                    None,
                    &mut clock,
                )
            })
        {
            return Err(focus_lost());
        }
        Ok(outcome)
    }

    /// Everything that has to be on before input goes out. The page can change
    /// meanwhile, so a caller does this before its last look at the target.
    pub(super) fn prepare_actuation<C: NavigationClock>(
        &mut self,
        session_id: &str,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<Tracker, NavigationDriveError> {
        // Page events must be enabled before either input dispatch. Arming after a
        // blocked release would leave the first dialog waiting for an answer,
        // and the events that show the click starting a navigation arrive
        // while the input commands are still in flight.
        self.command(
            "Page.enable",
            None,
            Some(session_id.to_string()),
            deadline,
            None,
            clock,
        )?;
        // Network events are what a navigation settles on (in-flight requests
        // reaching quiet) and where the landing document's status comes from.
        self.command(
            "Network.enable",
            None,
            Some(session_id.to_string()),
            deadline,
            None,
            clock,
        )?;

        // Tracked from the press onward: Chrome reports a link click's
        // navigation request before it acknowledges the release.
        let mut tracker = Tracker::default();
        if self.continuously_serviced {
            self.enable_lifecycle_events(deadline, clock)?;
            tracker.begin_loader_fence(self.frame_generation);
        }
        Ok(tracker)
    }

    /// Dispatch a press and release, then report what happened to the main
    /// frame. `settle_deadline_ms` bounds the wait for a navigation the input
    /// started, measured from when it was seen to start,
    /// as `browser.navigate` bounds its own.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn send_input<C: NavigationClock>(
        &mut self,
        context_key: &str,
        session_id: &str,
        input: Input<'_>,
        mut tracker: Tracker,
        deadline: Instant,
        settle_deadline_ms: u64,
        input_dispatched: &mut dyn FnMut(BrowserInputEvent),
        clock: &mut C,
    ) -> Result<BrowserClickOutcome, NavigationDriveError> {
        let mut dialogs = Vec::new();
        let guarded = match &input {
            Input::Mouse(_, Some(target)) => Some(Self::arm_press(target, |method, params| {
                self.command(
                    method,
                    params.as_object().cloned(),
                    Some(session_id.into()),
                    deadline,
                    Some((context_key, &mut tracker)),
                    clock,
                )
            })?),
            _ => None,
        };
        let mut sent = false;
        for down in [true, false] {
            let (method, params, event) = input.event(down);
            let mut dispatched = || {
                sent = true;
                input_dispatched(event);
            };
            let reply = self
                .command_response_handling_javascript_dialogs(
                    method,
                    Some(params),
                    Some(session_id.to_string()),
                    deadline,
                    Some(&mut dispatched),
                    &mut dialogs,
                    (context_key, &mut tracker),
                    clock,
                )
                .map_err(|error| match error {
                    NavigationDriveError::WindowClosed if sent => {
                        NavigationDriveError::ClickUnconfirmed
                    }
                    other => other,
                })?;
            if reply.error.is_some() {
                return Err(NavigationDriveError::CdpFailure);
            }
        }

        if let Some(object) = guarded {
            let reply = self.command_response_handling_javascript_dialogs(
                "Runtime.callFunctionOn",
                press_call(&object, vec![serde_json::json!({"value":"read"})])
                    .as_object()
                    .cloned(),
                Some(session_id.into()),
                deadline,
                None,
                &mut dialogs,
                (context_key, &mut tracker),
                clock,
            );
            let _ = self.command(
                "Runtime.releaseObjectGroup",
                Some(Map::from_iter([(
                    "objectGroup".into(),
                    PRESS_OBJECTS.into(),
                )])),
                Some(session_id.into()),
                deadline,
                Some((context_key, &mut tracker)),
                clock,
            );
            // If navigation destroyed the original world, follow the page as
            // usual. A different read failure cannot confirm the press.
            let receipt = match &reply {
                Ok(reply) if reply.error.as_ref().is_some_and(press_world_gone) => Some("gone"),
                Ok(reply) => reply
                    .result
                    .as_ref()
                    .and_then(|result| result.get("result"))
                    .and_then(|result| result["value"].as_str()),
                Err(_) => None,
            };
            match receipt {
                Some("stopped") => return Err(NavigationDriveError::TargetMoved),
                Some("reached" | "gone") => {}
                _ => return Err(NavigationDriveError::ClickUnconfirmed),
            }
        }
        let navigation = self
            .observe_click_navigation(context_key, tracker, settle_deadline_ms, clock)
            .map_err(|error| match error {
                NavigationDriveError::WindowClosed => NavigationDriveError::ClickUnconfirmed,
                other => other,
            })?;
        Ok(match input {
            Input::Key(_) => BrowserClickOutcome::KeyPressed {
                navigation,
                dialogs,
            },
            Input::Mouse(position, _) if dialogs.is_empty() => BrowserClickOutcome::Clicked {
                position,
                navigation,
            },
            Input::Mouse(position, _) => BrowserClickOutcome::JavaScriptDialogDismissed {
                position,
                dialogs,
                navigation,
            },
        })
    }

    /// Wait up to [`CLICK_NAVIGATION_WINDOW`] for the main frame to start
    /// navigating, and if it does, settle that navigation exactly as
    /// `browser.navigate` settles its own.
    pub(super) fn observe_click_navigation<C: NavigationClock>(
        &mut self,
        context_key: &str,
        mut tracker: Tracker,
        settle_deadline_ms: u64,
        clock: &mut C,
    ) -> Result<ClickNavigation, NavigationDriveError> {
        let window_end = clock
            .now()
            .checked_add(CLICK_NAVIGATION_WINDOW)
            .ok_or(NavigationDriveError::CdpFailure)?;
        while !tracker.main_frame_navigation_observed()
            && tracker.same_document_url().is_none()
            && clock.now() < window_end
            && !read_cancelled()
        {
            let turn = self.read_turn(None, Some((context_key, &mut tracker)), clock.now())?;
            self.check_window_open()?;
            if tracker.main_frame_navigation_observed() || tracker.same_document_url().is_some() {
                break;
            }
            if matches!(turn, ReadTurn::WouldBlock) {
                self.wait_for_chrome(window_end, clock)?;
            }
        }

        if tracker.main_frame_navigation_observed() {
            // Prepend the same first lifecycle entry as `browser.navigate`.
            // The landing page may have fired `load` during input dispatch.
            tracker.lifecycle.insert(0, "navigation_started".into());
            let settle_deadline = clock
                .now()
                .checked_add(Duration::from_millis(settle_deadline_ms))
                .ok_or(NavigationDriveError::CdpFailure)?;
            self.settle_navigation(
                context_key,
                &mut tracker,
                settle_deadline,
                Tracker::navigation_ended_without_commit,
                clock,
            )?;
            return Ok(ClickNavigation::MainFrame(Box::new(tracker)));
        }
        if let Some(url) = tracker.same_document_url() {
            return Ok(ClickNavigation::SameDocument {
                url: url.to_string(),
            });
        }
        Ok(ClickNavigation::NoneObserved {
            window_ms: CLICK_NAVIGATION_WINDOW.as_millis() as u64,
        })
    }
}
