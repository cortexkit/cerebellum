use super::*;

pub(super) fn dispatch_acknowledgement(plan: &Value, input: bool) -> bool {
    // The extension acknowledges the native selection plan before it sends
    // any CDP commands. Only the extension's final reply can confirm input.
    input
        && !plan["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|step| step["method"] == input::NATIVE_SELECT_METHOD)
}

pub(super) fn configured_cdp_failure(
    method: &str,
    failure: &Option<(&'static str, i64, String)>,
    input: &mut bool,
) -> Option<Value> {
    let (failing, code, message) = failure.as_ref()?;
    if method == input::NATIVE_SELECT_METHOD
        && matches!(*failing, "Page.createIsolatedWorld" | "DOM.resolveNode")
    {
        *input = false;
    } else if *failing != method {
        return None;
    }
    Some(json!({"code":code,"message":message}))
}

pub(super) fn runtime_result(inputs: &mut Vec<String>, reverted: bool) -> Value {
    inputs.push(input::NATIVE_SELECT_METHOD.into());
    let value = if reverted {
        json!({"selectionConfirmed":false,"value":"ios","selectedIndex":0})
    } else {
        json!({"selectionConfirmed":true,"value":"mac","selectedIndex":1})
    };
    json!({"result":{"value":value}})
}

fn fixture() -> Fixture {
    let fixture = Fixture::new();
    configure_select(&fixture);
    fixture
}

pub(super) fn configure_select(fixture: &Fixture) {
    let mut state = fixture.state.lock().unwrap();
    state.top_level_only = true;
    state.dom_override = Some(json!({"nodes":[
        {"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document","localName":""},
        {"nodeId":2,"parentId":1,"backendNodeId":2,"nodeType":1,"nodeName":"FORM","localName":"form","attributes":[]},
        {"nodeId":3,"parentId":2,"backendNodeId":3,"nodeType":1,"nodeName":"SELECT","localName":"select","attributes":[]},
        {"nodeId":4,"parentId":3,"backendNodeId":4,"nodeType":1,"nodeName":"OPTION","localName":"option","attributes":["value","mac"]}
    ]}));
    state.ax_override = Some(json!({"nodes":[
        {"nodeId":"root","ignored":false,"role":{"value":"RootWebArea"},"name":{"value":"Page"},"backendDOMNodeId":1,"frameId":"main","childIds":["select"]},
        {"nodeId":"select","ignored":false,"role":{"value":"combobox"},"name":{"value":"Platform"},"backendDOMNodeId":3,"childIds":["option"]},
        {"nodeId":"option","ignored":false,"role":{"value":"option"},"name":{"value":"macOS"},"backendDOMNodeId":4}
    ]}));
}

pub(super) async fn prepare(fixture: &Fixture) -> (String, Value, Value) {
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    let click = click(&tab, &snapshot, &reference(&snapshot, "option macOS"));
    (tab, snapshot, click)
}

#[tokio::test]
async fn native_option_uses_pinned_runtime_and_reports_value_without_geometry() {
    let fixture = fixture();
    let (_, _, args) = prepare(&fixture).await;
    let (reply, _) = fixture.call(1, args, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["value"], "mac");
    assert_eq!(reply["selectedIndex"], 1);
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.inputs, [input::NATIVE_SELECT_METHOD]);
    let selection = state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .find(|step| step["method"] == input::NATIVE_SELECT_METHOD)
        .unwrap();
    assert_eq!(selection["frame_id"], "main");
    assert_eq!(
        selection["params"],
        json!({"backendNodeId":4,"selectBackendNodeId":3})
    );
    assert!(!state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .any(|command| command["method"] == "DOM.scrollIntoViewIfNeeded"
            || command["method"] == "DOM.getContentQuads"));
}

#[tokio::test]
async fn revision_42_retains_the_original_native_option_command() {
    let fixture = legacy_fixture(42);
    let (_, _, args) = prepare(&fixture).await;
    let (reply, _) = fixture.call(1, args, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let state = fixture.state.lock().unwrap();
    let selection = state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .find(|step| step["method"] == input::NATIVE_SELECT_METHOD)
        .unwrap();
    assert_eq!(selection["params"], json!({"backendNodeId":4}));
}

#[tokio::test]
async fn browse_can_read_a_native_select_but_needs_edit_to_change_its_value() {
    use super::website_reader::{recovered, store_at, ORIGIN, T};
    use crate::agent_grants::{BrowserTarget, GrantSubject};

    let (store, clock) = store_at(T);
    let fixture = recovered(&store, &[]);
    configure_select(&fixture);
    let old_id = super::agent_enforcement::seed_level(
        &store,
        BrowserTarget::UserBrowser,
        GrantSubject::Origin(ORIGIN.into()),
        2,
    );
    let (_, _, mut args) = prepare(&fixture).await;
    args["severity"]["tier"] = json!(2);
    let (denied, cards) = fixture.call(1, args.clone(), "deny").await;
    assert_eq!(denied["reason"], "consent_declined", "{denied}");
    assert_eq!(cards.len(), 1);
    assert!(fixture.state.lock().unwrap().inputs.is_empty());

    *fixture.site.clock.lock().unwrap() = Some(clock);
    let (allowed, cards) = fixture.call(1, args, "allow_30m").await;
    assert_eq!(allowed["outcome"], "ok", "{allowed}");
    assert_eq!(cards.len(), 1);
    assert_eq!(
        fixture.state.lock().unwrap().inputs,
        [input::NATIVE_SELECT_METHOD]
    );
    let row = store
        .live_rows(None, store.now_ms())
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(row.id, old_id);
    assert_eq!(row.max_level, 3);
}

#[tokio::test]
async fn reverted_native_option_reports_attempted_input_without_success() {
    let fixture = fixture();
    fixture.state.lock().unwrap().option_reverted = true;
    let (_, _, args) = prepare(&fixture).await;
    let (reply, _) = fixture.call(1, args, "allow_30m").await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    assert!(reply.get("value").is_none(), "{reply}");
    assert!(reply.get("selectedIndex").is_none(), "{reply}");
    assert_eq!(
        fixture.state.lock().unwrap().inputs,
        [input::NATIVE_SELECT_METHOD]
    );
}

#[tokio::test]
async fn native_option_preparation_error_is_refused_without_dispatch() {
    for method in ["Page.createIsolatedWorld", "DOM.resolveNode"] {
        let (fixture, reply) = selection_with_cdp_error(method).await;
        assert_eq!(reply["outcome"], "refused", "{method}: {reply}");
        assert_eq!(reply["reason"], "cdp_error", "{method}: {reply}");
        assert_eq!(reply["input_dispatched"], false, "{method}: {reply}");
        assert_selection_journal(&fixture, "refused", false).await;
    }
}

#[tokio::test]
async fn native_option_error_after_dispatch_keeps_the_result_unknown() {
    let (fixture, reply) = selection_with_cdp_error(input::NATIVE_SELECT_METHOD).await;
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    assert_eq!(
        reply["state_text"],
        "Sent, but not confirmed (see the page below).\nNo change seen since the last read.\n",
        "{reply}"
    );
    assert_selection_journal(&fixture, "outcome_unknown", true).await;
}

#[tokio::test]
async fn a_lost_confirmation_is_never_a_refusal_even_if_the_journal_fails_too() {
    let fixture = fixture();
    let (_, _, args) = prepare(&fixture).await;
    fixture.state.lock().unwrap().hang_method = Some(input::NATIVE_SELECT_METHOD);
    let started = fixture.start(1, args, "allow_30m");
    until(|| !fixture.state.lock().unwrap().inputs.is_empty()).await;
    let browser = &fixture.planes.browser;
    browser.fail_next_user_journal_commit_for_test().await;
    let bridge = &fixture.planes.user_browser;
    bridge.disconnect_for_policy_test(fixture.epoch);
    let reply = fixture.finish(started).await;
    assert_eq!(reply["reason"], "journal_unavailable", "{reply}");
    assert_eq!(reply.get("input_dispatched"), Some(&Value::Null), "{reply}");
    assert_eq!(reply["outcome"], "outcome_unknown", "{reply}");
    assert_eq!(reply["remedy"], UNKNOWN_DISPATCH_REMEDY, "{reply}");
    crate::browser::validate_user_browser_result("click", &reply).unwrap();
}

async fn selection_with_cdp_error(method: &'static str) -> (Fixture, Value) {
    let fixture = fixture();
    let (_, _, args) = prepare(&fixture).await;
    fixture.state.lock().unwrap().fail_method =
        Some((method, -32000, "Chrome debugger command failed".into()));
    let (reply, _) = fixture.call(1, args, "allow_30m").await;
    (fixture, reply)
}

async fn assert_selection_journal(fixture: &Fixture, outcome: &str, dispatched: bool) {
    let journal = fixture.planes.browser.journal_export_for_test().await;
    let settlement = journal
        .lines()
        .rev()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .map(|row| row["detail"].clone())
        .find(|detail| detail["browser"] == "user" && detail["action"] == "click")
        .expect("click settlement was journaled");
    assert_eq!(settlement["outcome"], outcome, "{settlement}");
    assert_eq!(settlement["input_dispatched"], dispatched, "{settlement}");
}

#[tokio::test]
async fn native_option_refuses_disabled_controls_and_sensitive_forms_before_input() {
    for kind in ["option", "select", "optgroup", "payment", "credential"] {
        let fixture = fixture();
        {
            let mut state = fixture.state.lock().unwrap();
            let nodes = state.dom_override.as_mut().unwrap()["nodes"]
                .as_array_mut()
                .unwrap();
            match kind {
                "option" => nodes[3]["attributes"] = json!(["disabled", ""]),
                "select" => nodes[2]["attributes"] = json!(["disabled", ""]),
                "optgroup" => {
                    nodes[3]["parentId"] = json!(5);
                    nodes.push(json!({"nodeId":5,"parentId":3,"backendNodeId":5,"nodeType":1,"nodeName":"OPTGROUP","localName":"optgroup","attributes":["disabled",""]}));
                }
                _ => nodes.push(json!({"nodeId":5,"parentId":2,"backendNodeId":5,"nodeType":1,"nodeName":"INPUT","localName":"input","attributes":if kind == "payment" {json!(["autocomplete","cc-number"])} else {json!(["type","password"])}})),
            }
        }
        let (_, _, args) = prepare(&fixture).await;
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["reason"], "target_not_interactive", "{kind}: {reply}");
        assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{kind}");
    }
}

#[tokio::test]
async fn native_option_still_checks_snapshot_person_and_click_tier() {
    for kind in ["snapshot", "person", "tier"] {
        let fixture = fixture();
        let (tab, _, mut args) = prepare(&fixture).await;
        match kind {
            "snapshot" => args["snapshot_id"] = json!("not-a-snapshot"),
            "person" => {
                fixture
                    .state
                    .lock()
                    .unwrap()
                    .tabs
                    .get_mut(&tab)
                    .unwrap()
                    .interaction += 1
            }
            _ => args["severity"]["tier"] = json!(0),
        }
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_ne!(reply["outcome"], "ok", "{kind}: {reply}");
        assert!(fixture.state.lock().unwrap().inputs.is_empty(), "{kind}");
    }
}

#[tokio::test]
async fn revision_seven_refuses_native_selection_before_dispatch() {
    let fixture = legacy_fixture(7);
    let (_, _, args) = prepare(&fixture).await;
    let (reply, _) = fixture.call(1, args, "allow_30m").await;
    assert_eq!(reply["reason"], "extension_outdated", "{reply}");
    assert_eq!(
        reply["detail"]["required_revision"],
        revision::NAVIGATION_GUARD_MIN_REVISION
    );
    assert!(reply["remedy"].as_str().unwrap().contains("reload"));
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
}

#[tokio::test]
async fn older_revisions_allow_snapshots_but_refuse_native_option_selection() {
    for revision in [4, 6] {
        let fixture = legacy_fixture(revision);
        let (_, _, args) = prepare(&fixture).await;
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["reason"], "extension_outdated", "{reply}");
        assert_eq!(
            reply["detail"]["required_revision"],
            revision::NAVIGATION_GUARD_MIN_REVISION
        );
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
    }
}

fn legacy_fixture(revision: u64) -> Fixture {
    let fixture = fixture();
    // Isolate the native-selection compatibility check from the newer
    // connected-peer requirement, which refuses these builds even on reads.
    fixture
        .planes
        .user_browser
        .target()
        .strict_document_peers
        .store(false, Ordering::Relaxed);
    fixture.state.lock().unwrap().extension_revision = Some(Some(revision));
    fixture
}
