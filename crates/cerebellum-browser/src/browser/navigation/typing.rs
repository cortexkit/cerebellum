use super::*;
use crate::browser_type::{
    BrowserTypeDriver, BrowserTypeExecutor, BrowserTypeRequest, BrowserTypeResult,
    RecordingAuthorizer, TypeDispatch, TypeDriverError, TypeGeometry, TypeTarget,
};

pub(super) const TYPE_CLEAR_SOURCE: &str = include_str!("../../../../../extension/type-clear.mjs");

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub fn type_classified(
        &mut self,
        context_key: &str,
        target: &TypeDispatch,
        text: &str,
        clear_first: bool,
        deadline_ms: u64,
    ) -> Result<BrowserTypeResult, NavigationDriveError> {
        let mut clock = SystemNavigationClock;
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        if self
            .ensure_attached(context_key, deadline, &mut clock)
            .is_err()
        {
            self.check_window_open()?;
            return Ok(BrowserTypeResult::NotReady {
                reason_code: "type_attachment_not_ready".into(),
                command_sent: None,
            });
        }
        let mut adapter = TypeAdapter {
            driver: self,
            context_key,
            target,
            deadline_ms,
            deadline,
            clock,
            selected: None,
            clear_key_attempted: false,
            text_missed: false,
            runtime_enabled: false,
            input_sent: false,
            focused: false,
            words_changed: None,
        };
        let snapshot = match adapter.observe_type_target() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                adapter.driver.check_window_open()?;
                if let Some(result) = adapter.words_changed() {
                    return Ok(result);
                }
                return Ok(crate::browser_type::observation_failure(&error));
            }
        };
        let mut request = BrowserTypeRequest::new("ref", "snapshot", text);
        request.replace = clear_first;
        // The caller selected the grant before driving the page. Recheck it
        // at each step without authorizing a different target after focus.
        let context = crate::browser_session::drive_context();
        let direct = cerebellum_core::dispatch_witness::DispatchWitness::armed();
        let mut result = BrowserTypeExecutor::execute(
            &mut adapter,
            || {
                crate::browser::activity::admit(
                    context
                        .as_ref()
                        .and_then(|context| context.terminal.as_deref()),
                    context
                        .as_ref()
                        .and_then(|context| context.grants.as_deref()),
                    context.as_ref().map_or(&direct, |context| &context.witness),
                    || true,
                )
            },
            &mut RecordingAuthorizer::allowing(),
            &snapshot,
            &request,
        );
        if let Err(closed) = adapter.driver.check_window_open() {
            return Err(if adapter.input_sent {
                NavigationDriveError::ClickUnconfirmed
            } else {
                closed
            });
        }
        match &mut result {
            BrowserTypeResult::NotReady {
                reason_code,
                command_sent,
            } if reason_code == "type_clear_not_ready" || adapter.clear_key_attempted => {
                *command_sent = Some(adapter.clear_key_attempted);
            }
            BrowserTypeResult::NotReady { command_sent, .. } if adapter.text_missed => {
                *command_sent = Some(true);
            }
            _ => {}
        }
        Ok(adapter.words_changed().unwrap_or(result))
    }
}

struct TypeAdapter<'a, IO: CdpPipeIo> {
    focused: bool,
    words_changed: Option<shown::Changed>,
    driver: &'a mut CdpNavigationDriver<IO>,
    context_key: &'a str,
    target: &'a TypeDispatch,
    deadline_ms: u64,
    deadline: Instant,
    clock: SystemNavigationClock,
    selected: Option<(String, String)>,
    clear_key_attempted: bool,
    /// The text was sent, but the field's document never saw it.
    text_missed: bool,
    runtime_enabled: bool,
    input_sent: bool,
}

impl<IO: CdpPipeIo> TypeAdapter<'_, IO> {
    fn words_changed(&mut self) -> Option<BrowserTypeResult> {
        let change = self.words_changed.take()?;
        Some(BrowserTypeResult::TargetChanged {
            remedy: if self.focused {
                change.after_focus()
            } else {
                change.remedy()
            },
            focused: self.focused,
        })
    }
    fn type_clear_state(&mut self, object_id: &str, mode: &str) -> Result<Value, TypeDriverError> {
        let declaration = TYPE_CLEAR_SOURCE.trim_start_matches("export default ");
        let reply = self.command("Runtime.callFunctionOn", serde_json::json!({"objectId":object_id,"functionDeclaration":declaration,"returnByValue":true,"arguments":[{"value":mode}]}))?;
        reply
            .get("result")
            .and_then(|result| result.get("value"))
            .filter(|value| value["kind"].is_string())
            .cloned()
            .ok_or_else(|| TypeDriverError::new("type_clear_not_ready"))
    }

    /// The field in an isolated world, where a page's own JavaScript can't wrap
    /// the DOM functions that answer about it.
    fn resolve_field(&mut self) -> Result<String, TypeDriverError> {
        let target = self.target;
        input_focus::resolve(&target.identity, |method, params| {
            self.command(method, params)
        })?
        .ok_or_else(|| TypeDriverError::new("type_context_not_ready"))
    }

    fn verify_focus(&mut self, object_id: &str) -> Result<(), TypeDriverError> {
        if input_focus::watch(object_id, |method, params| self.command(method, params))? {
            Ok(())
        } else {
            Err(TypeDriverError::new("type_focus_not_ready"))
        }
    }

    fn command(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Map<String, Value>, TypeDriverError> {
        // Initialize Runtime before asking a cold renderer for a remote DOM object.
        // Its acknowledgement establishes the execution-context domain on this session.
        if method == "Page.createIsolatedWorld" && !self.runtime_enabled {
            self.command("Runtime.enable", serde_json::json!({}))?;
            self.runtime_enabled = true;
        }
        let attachment = self
            .driver
            .frame_attachment(&self.target.identity)
            .map_err(|_| TypeDriverError::new("type_frame_not_ready"))?;
        if self.clock.now() >= self.deadline {
            return Err(TypeDriverError::new("type_deadline_expired"));
        }
        if method == "Input.dispatchKeyEvent"
            && matches!(params["key"].as_str(), Some("a" | "Backspace"))
        {
            // If Chrome doesn't answer, the key may still have reached the page.
            self.clear_key_attempted = true;
        }
        let not_ready = match method {
            "DOM.focus" => "type_focus_not_ready",
            "Page.createIsolatedWorld" | "DOM.resolveNode" => "type_context_not_ready",
            "Runtime.enable" => "type_runtime_not_ready",
            "Input.dispatchKeyEvent" if params["key"] == "End" => "type_caret_not_ready",
            "Input.dispatchKeyEvent" => "type_clear_not_ready",
            "Input.insertText" => "type_insert_not_ready",
            "Runtime.callFunctionOn"
                if params["functionDeclaration"]
                    .as_str()
                    .is_some_and(|function| function.starts_with("function typeClearState(")) =>
            {
                "type_clear_not_ready"
            }
            "Runtime.callFunctionOn"
                if params["functionDeclaration"]
                    .as_str()
                    .is_some_and(|function| function.contains("collapse(false)")) =>
            {
                "type_caret_not_ready"
            }
            _ => "type_focus_not_ready",
        };
        let input_sent = &mut self.input_sent;
        let mut dispatched = || *input_sent |= method.starts_with("Input.");
        let response = self
            .driver
            .command_response(
                method,
                params.as_object().cloned(),
                Some(attachment.session_id),
                self.deadline,
                None,
                Some(&mut dispatched),
                &mut self.clock,
            )
            .map_err(|_| {
                TypeDriverError::new(if self.clock.now() >= self.deadline {
                    "type_deadline_expired"
                } else {
                    not_ready
                })
            })?;
        if response.error.is_some() {
            return Err(TypeDriverError::new(not_ready));
        }
        response
            .result
            .ok_or_else(|| TypeDriverError::new("cdp_failure"))
    }
}

impl<IO: CdpPipeIo> BrowserTypeDriver for TypeAdapter<'_, IO> {
    fn observe_type_target(&mut self) -> Result<TypeTarget, TypeDriverError> {
        let live = self
            .driver
            .committed_document(self.context_key, self.deadline_ms)
            .map_err(|_| TypeDriverError::new("type_document_not_ready"))?;
        super::super::typing::check_type_document(self.target.document.as_ref(), Ok(live))
            .map_err(|_| TypeDriverError::new("document_changed"))?;
        if let Some(frame) = &self.target.frame {
            if !self
                .driver
                .prepare_frame(self.context_key, frame, self.deadline_ms)
                .map_err(|_| TypeDriverError::new("type_frame_not_ready"))?
            {
                return Err(TypeDriverError::new("frame_changed"));
            }
        }
        let attachment = self
            .driver
            .frame_attachment(&self.target.identity)
            .map_err(|_| TypeDriverError::new("type_frame_not_ready"))?;
        let nodes = self
            .driver
            .flattened_dom_nodes_before(&attachment, self.deadline, &mut self.clock)
            .map_err(|_| TypeDriverError::new("cdp_failure"))?
            .map_err(|_| TypeDriverError::new("classification_unavailable"))?;
        let expected = &self.target.classification;
        let actual = build_non_type_classification(
            &nodes,
            &self.target.identity,
            expected.document_epoch,
            &expected.current_top_level_origin,
        )
        .map_err(|_| TypeDriverError::new("classification_unavailable"))?;
        // Name/id hints are deliberately excluded from the stored fingerprint.
        // Recheck their typing verdict so a focus handler cannot turn an
        // ordinary field into a sensitive one between observations.
        if &actual != expected
            || cerebellum_permissions::classification::type_field_reason(&actual)
                != cerebellum_permissions::classification::type_field_reason(expected)
        {
            return Err(TypeDriverError::new("classification_changed"));
        }
        if let Err(change) = shown::check(
            &nodes,
            self.target.identity.backend_node_id,
            self.target.shown.as_ref(),
        ) {
            self.words_changed = Some(change);
            return Err(TypeDriverError::new("classification_changed"));
        }
        let node = nodes
            .iter()
            .find(|node| node.backend_node_id == self.target.identity.backend_node_id)
            .ok_or_else(|| TypeDriverError::new("node_changed"))?;
        let attrs = &node.attributes;
        let input_type = attrs
            .get("type")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "text".into());
        let writable = node.local_name == "textarea"
            || (node.local_name == "input"
                && cerebellum_permissions::classification::type_input_supported(&input_type));
        let mut inert = attrs.contains_key("inert");
        let mut editable = attrs.get("contenteditable").map(|value| value != "false");
        let mut parent_id = node.parent_id;
        while let Some(parent) =
            parent_id.and_then(|id| nodes.iter().find(|node| node.node_id == id))
        {
            inert |= parent.attributes.contains_key("inert");
            if editable.is_none() {
                editable = parent
                    .attributes
                    .get("contenteditable")
                    .map(|value| value != "false");
            }
            parent_id = parent.parent_id;
        }
        self.driver
            .content_quad_position(
                node.backend_node_id,
                &attachment.session_id,
                self.deadline,
                &mut self.clock,
            )
            .map_err(|_| TypeDriverError::new("no_geometry"))?;
        Ok(TypeTarget {
            node_identity: actual.node_identity,
            document_epoch: actual.document_epoch,
            form_owner: actual.form_owner,
            autocomplete_tokens: actual.target_autocomplete_tokens,
            password: actual.target_password,
            writable_text_control: writable,
            editable_region: editable.unwrap_or(false),
            disabled: attrs.contains_key("disabled"),
            readonly: attrs.contains_key("readonly"),
            inert,
            form_descendants: Vec::new(),
            geometry: TypeGeometry::default(),
        })
    }

    fn focus_type_target(
        &mut self,
        _admission: cerebellum_computer::dispatch::MayAct,
        _: &str,
    ) -> Result<(), TypeDriverError> {
        // Emulate document focus without activating Chrome or raising its window.
        // Separate frame targets have their own sessions and need their own setting.
        let session = self
            .driver
            .frame_attachment(&self.target.identity)
            .map_err(|_| TypeDriverError::new("type_frame_not_ready"))?
            .session_id;
        if !self.driver.focus_emulated_sessions.contains(&session) {
            self.command(
                "Emulation.setFocusEmulationEnabled",
                serde_json::json!({"enabled":true}),
            )?;
            self.driver.focus_emulated_sessions.insert(session);
        }
        self.command(
            "DOM.focus",
            serde_json::json!({"backendNodeId":self.target.identity.backend_node_id}),
        )?;
        self.focused = true;
        Ok(())
    }

    fn select_type_target_contents(
        &mut self,
        _admission: cerebellum_computer::dispatch::MayAct,
        _: &str,
    ) -> Result<(), TypeDriverError> {
        let object_id = self.resolve_field()?;
        let state = self.type_clear_state(&object_id, "prepare")?;
        let kind = state["kind"]
            .as_str()
            .expect("type_clear_state validates kind");
        if kind == "mirror" {
            return Err(TypeDriverError::new("type_clear_not_ready"));
        }
        if !matches!(kind, "field" | "editable") {
            let modifiers = state["modifiers"]
                .as_u64()
                .filter(|value| matches!(*value, 2 | 4))
                .ok_or_else(|| TypeDriverError::new("type_clear_not_ready"))?;
            for event in ["keyDown", "keyUp"] {
                self.command("Input.dispatchKeyEvent", serde_json::json!({"type":event,"key":"a","code":"KeyA","windowsVirtualKeyCode":65,"modifiers":modifiers}))?;
            }
        }
        self.selected = Some((object_id, kind.into()));
        Ok(())
    }

    fn insert_type_text(
        &mut self,
        _admission: cerebellum_computer::dispatch::MayAct,
        _: &str,
        text: &str,
    ) -> Result<(), TypeDriverError> {
        // The executor has rechecked the page document and target classification
        // after selecting. Only now may deleting the selection change the value.
        //
        // In each case the focus is checked last, right before the text.
        let object_id;
        if let Some((selected, kind)) = self.selected.take() {
            object_id = selected;
            self.verify_focus(&object_id)?;
            self.command("Input.dispatchKeyEvent", serde_json::json!({"type":"keyDown","key":"Backspace","code":"Backspace","windowsVirtualKeyCode":8}))?;
            self.command("Input.dispatchKeyEvent", serde_json::json!({"type":"keyUp","key":"Backspace","code":"Backspace","windowsVirtualKeyCode":8}))?;
            if !crate::browser_type::browser_type_dispatch_eligible(&self.observe_type_target()?) {
                return Err(TypeDriverError::new("classification_changed"));
            }
            let mode = if kind == "field" { "replace" } else { "read" };
            self.verify_focus(&object_id)
                .map_err(|_| TypeDriverError::new("type_clear_not_ready"))?;
            // This check asks about the focus once more itself.
            let readback = self.type_clear_state(&object_id, mode)?;
            if readback["kind"] != kind
                || !(readback["empty"] == true || kind == "field" && readback["selected"] == true)
            {
                return Err(TypeDriverError::new("type_clear_not_ready"));
            }
        } else if matches!(
            self.target.classification.effective_input_type.as_deref(),
            Some("number" | "email")
        ) {
            object_id = self.resolve_field()?;
            self.verify_focus(&object_id)?;
            // Number and email inputs reject setSelectionRange; a native End
            // key moves their caret without changing the value.
            for event in ["keyDown", "keyUp"] {
                self.command("Input.dispatchKeyEvent", serde_json::json!({"type":event,"key":"End","code":"End","windowsVirtualKeyCode":35}))?;
            }
            // Key handlers can change the field or move focus. Revalidate both
            // before any text follows the caret movement.
            let live = self.observe_type_target()?;
            if !crate::browser_type::browser_type_dispatch_eligible(&live) {
                return Err(TypeDriverError::new("classification_changed"));
            }
            self.verify_focus(&object_id)?;
        } else {
            object_id = self.resolve_field()?;
            // Focus does not establish an append caret. Move it only after the
            // executor's live-document and classification rechecks, just before insertion.
            let moved = self.command("Runtime.callFunctionOn", serde_json::json!({"objectId":object_id,"functionDeclaration":"function() { if (typeof this.setSelectionRange === 'function') { const end = this.value.length; this.setSelectionRange(end, end); } else { const range = this.ownerDocument.createRange(); range.selectNodeContents(this); range.collapse(false); const selection = this.ownerDocument.getSelection(); selection.removeAllRanges(); selection.addRange(range); } return true; }","returnByValue":true}))?;
            if moved.contains_key("exceptionDetails")
                || moved
                    .get("result")
                    .and_then(|result| result.get("value"))
                    .and_then(Value::as_bool)
                    != Some(true)
            {
                return Err(TypeDriverError::new("type_caret_not_ready"));
            }
            self.verify_focus(&object_id)?;
        }
        self.command("Input.insertText", serde_json::json!({"text":text}))?;
        // An empty text causes no event.
        if !text.is_empty()
            && !input_focus::arrived(&object_id, |method, params| self.command(method, params))
        {
            self.text_missed = true;
            return Err(TypeDriverError::new("type_focus_not_ready"));
        }
        Ok(())
    }
}
