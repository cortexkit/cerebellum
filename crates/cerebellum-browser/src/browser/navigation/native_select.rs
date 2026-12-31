//! Native options have no layout box while their select is collapsed. Both
//! browser adapters use the same bounded DOM operation instead of mouse input.

use super::*;

#[doc(hidden)]
pub fn target_from_capture(
    capture: &Map<String, Value>,
    identity: &BackendNodeIdentity,
    classification: &NonTypeClassificationRecord,
) -> Result<bool, &'static str> {
    let nodes = parse_flattened_dom_nodes(capture).map_err(|_| "option document is unavailable")?;
    target(&nodes, identity, classification)
}

pub(super) fn target(
    nodes: &[RawDomNode],
    identity: &BackendNodeIdentity,
    classification: &NonTypeClassificationRecord,
) -> Result<bool, &'static str> {
    let Some(option) = nodes.iter().find(|node| {
        node.backend_node_id == identity.backend_node_id && node.local_name == "option"
    }) else {
        return Ok(false);
    };
    let parent = |node: &RawDomNode| {
        node.parent_id
            .and_then(|id| nodes.iter().find(|node| node.node_id == id))
    };
    let mut select = parent(option).ok_or("option has no select")?;
    let group = (select.local_name == "optgroup").then_some(select);
    if group.is_some() {
        select = parent(select).ok_or("option has no select")?;
    }
    if select.local_name != "select" {
        return Err("option has no select");
    }
    if option.attributes.contains_key("disabled")
        || select.attributes.contains_key("disabled")
        || group.is_some_and(|group| group.attributes.contains_key("disabled"))
    {
        return Err("option, optgroup or select is disabled");
    }
    // Changing a select does not submit its form, but it still writes a value
    // into that form. Do not let option refs bypass sensitive-form refusal.
    if classification.credential
        || classification.financial
        || classification
            .associated_form_controls
            .iter()
            .any(|control| {
                control.password
                    || control.autocomplete_tokens.iter().any(|token| {
                        classification::credential_token(token)
                            || classification::financial_token(token)
                    })
            })
    {
        return Err("native options in credential or payment forms cannot be changed");
    }
    Ok(true)
}

#[doc(hidden)]
pub enum SelectionResult {
    Confirmed(String, i64),
    Unconfirmed,
    LabelChanged(String),
}

#[doc(hidden)]
pub fn selection_result(result: &Value) -> Option<SelectionResult> {
    if result.get("exceptionDetails").is_some() {
        return None;
    }
    let value = result.pointer("/result/value")?;
    if value["optionLabelChanged"] == true {
        return Some(SelectionResult::LabelChanged(
            value["optionLabel"].as_str()?.to_owned(),
        ));
    }
    if !value["selectionConfirmed"].as_bool()? {
        return Some(SelectionResult::Unconfirmed);
    }
    let selected_index = value["selectedIndex"]
        .as_i64()
        .filter(|index| *index >= -1)?;
    Some(SelectionResult::Confirmed(
        value["value"].as_str()?.to_owned(),
        selected_index,
    ))
}

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn choose_native_option<C: NavigationClock>(
        &mut self,
        context_key: &str,
        identity: &BackendNodeIdentity,
        attachment: &AttachedTarget,
        expected: (
            u64,
            &str,
            &NonTypeClassificationRecord,
            Option<&shown::Shown>,
        ),
        deadline: Instant,
        deadline_ms: u64,
        clock: &mut C,
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        let session = Some(attachment.session_id.clone());
        for method in ["Page.enable", "Network.enable", "Runtime.enable"] {
            self.command(method, None, session.clone(), deadline, None, clock)
                .map_err(ClickDriveError::Navigation)?;
        }
        // Resolve the node in an isolated world so page scripts cannot replace
        // the DOM setters, getters or event methods used by the selection helper.
        let world = self
            .command(
                "Page.createIsolatedWorld",
                serde_json::json!({"frameId":identity.frame_id,"worldName":"cerebellum-native-selection"})
                    .as_object()
                    .cloned(),
                session.clone(),
                deadline,
                None,
                clock,
            )
            .map_err(ClickDriveError::Navigation)?;
        let execution_context = world
            .get("executionContextId")
            .and_then(Value::as_u64)
            .filter(|id| *id != 0)
            .ok_or(ClickDriveError::ClassificationChanged)?;
        let select_backend = expected
            .2
            .native_option_select
            .ok_or(ClickDriveError::ClassificationChanged)?;
        let mut resolve = |backend| {
            let resolved = self
                .command_response(
                    "DOM.resolveNode",
                    serde_json::json!({"backendNodeId":backend,"executionContextId":execution_context})
                        .as_object()
                        .cloned(),
                    session.clone(),
                    deadline,
                    None,
                    None,
                    clock,
                )
                .map_err(ClickDriveError::Navigation)?;
            resolved
                .result
                .as_ref()
                .and_then(|result| result.get("object"))
                .and_then(|object| object.get("objectId"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or(ClickDriveError::ClassificationChanged)
        };
        let object = resolve(identity.backend_node_id)?;
        let select = resolve(select_backend)?;
        let mut tracker = Tracker::default();
        if self.continuously_serviced {
            self.enable_lifecycle_events(deadline, clock)
                .map_err(ClickDriveError::Navigation)?;
            tracker.begin_loader_fence(self.frame_generation);
        }
        // The last look: nothing else may come between it and the choice.
        let nodes = self
            .flattened_dom_nodes_before(attachment, deadline, clock)
            .map_err(ClickDriveError::Navigation)?
            .map_err(|_| ClickDriveError::ClassificationChanged)?;
        let actual = build_non_type_classification(&nodes, identity, expected.0, expected.1)
            .map_err(|_| ClickDriveError::ClassificationChanged)?;
        if actual != *expected.2 {
            return Err(ClickDriveError::ClassificationChanged);
        }
        if target(&nodes, identity, &actual) != Ok(true) {
            return Err(ClickDriveError::Intercepted(
                serde_json::json!({"reason_code":"target_not_interactive","problem":"option or select is disabled, sensitive, or unavailable"}),
            ));
        }
        let current = shown::Index::new(&nodes)
            .shown(identity.backend_node_id)
            .ok_or(ClickDriveError::ClassificationChanged)?;
        if let Some(expected) = expected.3 {
            expected
                .compare(&current)
                .map_err(|change| ClickDriveError::words_changed(change, false))?;
        }
        let label = current
            .option_label
            .ok_or(ClickDriveError::ClassificationChanged)?;
        let mut dialogs = Vec::new();
        let mut sent = false;
        let response = self.command_response_handling_javascript_dialogs("Runtime.callFunctionOn", Some(serde_json::json!({"objectId":object,"arguments":[{"objectId":select},{"value":label}],"functionDeclaration":crate::browser::functions::LABELLED_CHOOSE_OPTION,"returnByValue":true}).as_object().unwrap().clone()), session, deadline, Some(&mut || sent = true), &mut dialogs, (context_key, &mut tracker), clock)
            .map_err(|error| ClickDriveError::Navigation(if error == NavigationDriveError::WindowClosed && sent {
                NavigationDriveError::ClickUnconfirmed
            } else {
                error
            }))?;
        let selection = response.result
            .and_then(|result| selection_result(&Value::Object(result)))
            .ok_or_else(|| ClickDriveError::Intercepted(serde_json::json!({"reason_code":"target_not_interactive","problem":"option or select is disabled or unavailable; selection could not be verified"})))?;
        if let SelectionResult::LabelChanged(now) = selection {
            return Err(ClickDriveError::words_changed(
                shown::Changed::option(&label, &now),
                false,
            ));
        }
        let navigation = self.observe_click_navigation(context_key, tracker, deadline_ms, clock);
        if matches!(navigation, Err(NavigationDriveError::WindowClosed)) {
            return Err(ClickDriveError::Navigation(
                NavigationDriveError::ClickUnconfirmed,
            ));
        }
        // Even when a handler undoes the choice, it may have also changed the
        // document. Observe navigation without discarding the dispatch result.
        let (selection, navigation) = match selection {
            SelectionResult::Confirmed(value, index) => (
                Some((value, index)),
                Some(navigation.map_err(ClickDriveError::Navigation)?),
            ),
            SelectionResult::Unconfirmed => (None, navigation.ok()),
            SelectionResult::LabelChanged(_) => {
                unreachable!("changed labels were refused before selection")
            }
        };
        Ok(BrowserClickOutcome::NativeOption {
            selection,
            navigation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn drive_native_option(
        value: Value,
    ) -> (Result<BrowserClickOutcome, ClickDriveError>, Vec<Value>) {
        drive_native_option_from("option", value)
    }

    fn option_dom(tag: &str) -> Value {
        json!({"nodes":[
            {"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document","localName":""},
            {"nodeId":2,"parentId":1,"backendNodeId":2,"nodeType":1,"nodeName":"SELECT","localName":"select","attributes":[]},
            {"nodeId":3,"parentId":2,"backendNodeId":3,"nodeType":1,"nodeName":tag.to_ascii_uppercase(),"localName":tag,"attributes":["value","mac"]}
        ]})
    }

    fn drive_native_option_from(
        captured_tag: &str,
        value: Value,
    ) -> (Result<BrowserClickOutcome, ClickDriveError>, Vec<Value>) {
        drive_native_option_with_live_dom(captured_tag, option_dom("option"), value)
    }

    fn drive_native_option_with_live_dom(
        captured_tag: &str,
        live: Value,
        value: Value,
    ) -> (Result<BrowserClickOutcome, ClickDriveError>, Vec<Value>) {
        let dom = option_dom("option");
        let identity = BackendNodeIdentity::new("target-own", "main", 3).unwrap();
        let expected = classify_flattened_document(
            option_dom(captured_tag).as_object().unwrap(),
            &identity,
            1,
            "https://example.test",
        )
        .unwrap();
        let results = [
            json!({}),
            dom,
            json!({}),
            json!({}),
            json!({}),
            json!({"executionContextId":42}),
            json!({"object":{"objectId":"option-object"}}),
            json!({"object":{"objectId":"select-object"}}),
            json!({}),
            live,
            json!({"result":{"value":value}}),
        ];
        let mut driver = super::super::tests::attached_driver(results.into_iter().enumerate().map(
            |(index, result)| json!({"id":index+1,"sessionId":"session-own","result":result}),
        ));
        let result = driver.click_with_clock(
            "route-own",
            &identity,
            1000,
            &mut |_| {},
            Some((1, "https://example.test", Some(&expected), None)),
            &mut super::super::tests::FakeClock::new(),
        );
        (result, driver.pipe.writes)
    }

    #[test]
    fn a_changed_option_tag_refuses_live_click_without_changing_the_frozen_record() {
        let identity = BackendNodeIdentity::new("target-own", "main", 3).unwrap();
        let classify = |tag| {
            classify_flattened_document(
                option_dom(tag).as_object().unwrap(),
                &identity,
                1,
                "https://example.test",
            )
            .unwrap()
        };
        let option = classify("option");
        let lookalike = classify("span");
        assert!(option.native_option);
        assert!(!lookalike.native_option);
        assert!(!option.native_select && !lookalike.native_select);
        let serialized = serde_json::to_value(&option).unwrap();
        assert_eq!(serialized, serde_json::to_value(&lookalike).unwrap());
        assert!(serialized.get("native_option").is_none());
        assert_eq!(
            option.canonical_bytes().unwrap(),
            lookalike.canonical_bytes().unwrap()
        );
        assert_eq!(option.fingerprint(), lookalike.fingerprint());

        let (result, writes) = drive_native_option_from(
            "span",
            json!({"selectionConfirmed":true,"value":"mac","selectedIndex":1}),
        );
        assert!(
            matches!(result, Err(ClickDriveError::ClassificationChanged)),
            "{result:?}"
        );
        assert!(writes
            .iter()
            .all(|command| command["method"] != "Runtime.callFunctionOn"));
    }

    #[test]
    fn a_changed_select_refuses_the_choice_after_the_option_is_resolved() {
        let mut live = option_dom("option");
        live["nodes"][1]["backendNodeId"] = json!(20);
        let (result, writes) = drive_native_option_with_live_dom("option", live, Value::Null);
        assert!(matches!(
            result,
            Err(ClickDriveError::ClassificationChanged)
        ));
        assert!(writes
            .iter()
            .any(|command| command["method"] == "DOM.resolveNode"));
        assert!(writes
            .iter()
            .all(|command| command["method"] != "Runtime.callFunctionOn"));
    }

    #[test]
    fn closed_native_option_uses_the_production_click_driver_without_layout() {
        let (result, writes) =
            drive_native_option(json!({"selectionConfirmed":true,"value":"mac","selectedIndex":1}));
        let result = result.unwrap();
        assert!(
            matches!(result, BrowserClickOutcome::NativeOption { selection: Some((ref value, 1)), .. } if value == "mac"),
            "{result:?}"
        );
        let methods: Vec<_> = writes
            .iter()
            .map(|command| command["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                "DOM.enable",
                "DOM.getFlattenedDocument",
                "Page.enable",
                "Network.enable",
                "Runtime.enable",
                "Page.createIsolatedWorld",
                "DOM.resolveNode",
                "DOM.resolveNode",
                "DOM.enable",
                "DOM.getFlattenedDocument",
                "Runtime.callFunctionOn"
            ]
        );
        assert_eq!(
            writes.last().unwrap()["params"]["functionDeclaration"],
            crate::browser::functions::LABELLED_CHOOSE_OPTION
        );
        assert_eq!(
            writes.last().unwrap()["params"]["arguments"],
            json!([{"objectId":"select-object"},{"value":""}])
        );
    }

    #[test]
    fn native_option_resolves_in_the_verified_frames_isolated_world() {
        let (_, writes) =
            drive_native_option(json!({"selectionConfirmed":true,"value":"mac","selectedIndex":1}));
        assert!(writes
            .iter()
            .any(|command| command["method"] == "Page.createIsolatedWorld"
                && command["sessionId"] == "session-own"
                && command["params"]["frameId"] == "main"
                && command["params"].get("grantUniveralAccess").is_none()));
        let resolved: Vec<_> = writes
            .iter()
            .filter(|command| command["method"] == "DOM.resolveNode")
            .map(|command| &command["params"])
            .collect();
        assert_eq!(
            resolved,
            [
                &json!({"backendNodeId":3,"executionContextId":42}),
                &json!({"backendNodeId":2,"executionContextId":42}),
            ]
        );
    }

    #[test]
    fn reverted_native_option_does_not_report_success() {
        let (result, _) = drive_native_option(
            json!({"selectionConfirmed":false,"value":"ios","selectedIndex":0}),
        );
        assert!(
            matches!(
                result,
                Ok(BrowserClickOutcome::NativeOption {
                    selection: None,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn native_option_runtime_is_a_mutation_at_the_terminal_dispatch_gate() {
        let params =
            json!({"functionDeclaration":crate::browser::functions::LABELLED_CHOOSE_OPTION});
        assert_eq!(
            command_effect(
                "Runtime.callFunctionOn",
                params.as_object(),
                Some("session-own")
            ),
            CommandEffect::Mutation
        );
    }
}
