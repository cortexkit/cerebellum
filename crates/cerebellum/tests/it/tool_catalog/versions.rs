use super::{bind, body, catalog, exchange, planes};
use cerebellum::journal::call_records::{
    CallRecords, CallState, InMemoryCallRecordStorage, Lookup,
};
use cerebellum::Planes;
use cortexkit_role_tool_provider::call::{SchemaPin, ToolMajorPin, VersionedSchemaPin};
use cortexkit_role_tool_provider::catalog::{CatalogAnswer, CatalogTool, ToolVersion};
use cortexkit_role_tool_provider::views::{ViewEntry, ViewTool, ViewsReply, ViewsRequest};
use serde_json::{json, Value};
use std::sync::Arc;
use subc_protocol::{Frame, FrameType};

const CHANNEL: u16 = 9;
const PRINCIPAL: &str = "reserved:prefrontal";
const BROWSER: &str = "browser_use";
const COMPUTER: &str = "computer_use";
const ABILITY: &str = "ability_use";
const SENTINEL: &str = "private-wire-fixture-value";
const OTHER_DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const INITIAL: ToolVersion = ToolVersion::new(1, 0, 0);

const BROWSER_HISTORY: [&str; 4] = [
    "tp1:browser_use:1a91daf0ea738488ff8e10dbc4844f04ab333a5fbcf535823aca083c70aaabfc:1",
    "tp1:browser_use:87247b7d017d8d89804236fe6077abf3b065475fe7b650e5243a7b7b01e0587c:1",
    "tp1:browser_use:e1b534c70f50f0f50b03ab190ee62389011feac9a04dba6d54f965ac4228b786:1",
    "tp1:browser_use:5b46497176a6e025850b51f527aa4d833d1b38cff32f9df6743b6ca7bb6a9a65:1",
];
const COMPUTER_HISTORY: [&str; 3] = [
    "tp1:computer_use:9ee42a746247a28d0b25686acd76b0687e8b6c7f439d0776fd5d6fd9cc67b9a2:1",
    "tp1:computer_use:3e33782bc32be6f74ca93bf1e6f7283076e388ad22fa9a1df475ef9086ee8370:1",
    "tp1:computer_use:60bc251692df735e657a97e196b3e10d0ae73d003b4da6a5765d2843a0d4de11:1",
];

fn current_browser_legacy_pin() -> String {
    let views: std::collections::BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../../resources/tool-views/published-v8.json"
    ))
    .unwrap();
    assert_eq!(views.len(), 1);
    views.into_keys().next().unwrap()
}

struct Wire {
    planes: Planes,
    storage: InMemoryCallRecordStorage,
    principal: &'static str,
}

impl Wire {
    fn new(mut planes: Planes) -> Self {
        let storage = InMemoryCallRecordStorage::new();
        planes.calls = Arc::new(CallRecords::open(Box::new(storage.clone()), 0));
        Self {
            planes,
            storage,
            principal: PRINCIPAL,
        }
    }

    async fn exchange(&self, request: Value) -> Frame {
        exchange(&self.planes, CHANNEL, request).await
    }

    async fn tool(&self, name: &str) -> CatalogTool {
        let reply = catalog(&self.planes, json!({})).await;
        assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
        let answer: CatalogAnswer = serde_json::from_slice(&reply.body).unwrap();
        answer
            .tools
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap()
    }

    fn assert_not_reserved(&self, key: &str) {
        let entry = self.planes.calls.lookup(self.principal, key);
        assert!(matches!(entry, Lookup::Unknown), "{key}: {entry:?}");
    }

    fn assert_settled(&self, key: &str, outcome: &str, reply: &Frame) {
        let entry = self.planes.calls.lookup(self.principal, key);
        let Lookup::Own(entry) = entry else {
            panic!("expected a call record for {key}, got {entry:?}");
        };
        assert_ne!(entry.state, CallState::Started, "{key}: {entry:?}");
        assert_eq!(entry.outcome.as_deref(), Some(outcome));
        assert_eq!(entry.reply.unwrap().result(), Some(body(reply)));
    }

    async fn assert_early_refusal(&self, request: Value, code: &str, detail: Value) {
        let before = self.storage.contents();
        let journal = self.planes.browser.journal_export_for_test().await;
        // A bad key must not hide an earlier pin or argument refusal.
        for key in [None, Some("version:never-reserved"), Some("bad key")] {
            let reply = self.exchange(with_key(request.clone(), key)).await;
            assert_error(&reply, code, &detail);
            if let Some(key) = key {
                self.assert_not_reserved(key);
            }
        }
        assert_eq!(
            self.storage.contents(),
            before,
            "refusal wrote a call record"
        );
        assert_eq!(self.planes.browser.journal_export_for_test().await, journal);
    }
}

fn call(name: &str, arguments: Value, pin: Option<&str>) -> Value {
    let mut request = json!({"name":name,"arguments":arguments});
    if let Some(pin) = pin {
        request["schema_pin"] = json!(pin);
    }
    request
}

fn with_key(mut request: Value, key: Option<&str>) -> Value {
    if let Some(key) = key {
        request["call_key"] = json!(key);
    }
    request
}

fn tp2(name: &str, digest: &str, major: u64) -> String {
    ToolMajorPin::new(name, digest, major).encode().unwrap()
}

fn legacy_pin(tool: &CatalogTool) -> String {
    SchemaPin::new(&tool.name, &tool.schema_digest, tool.semantics)
        .encode()
        .unwrap()
}

fn versioned_pin(tool: &CatalogTool) -> String {
    let advertised = tool.schema_pin();
    assert!(matches!(advertised, VersionedSchemaPin::Tp2(_)));
    assert_eq!(tool.version, Some(super::expected_tool_version(&tool.name)));
    advertised.encode().unwrap()
}

fn assert_no_echo(reply: &Frame) {
    assert!(!std::str::from_utf8(&reply.body).unwrap().contains(SENTINEL));
}

fn assert_error(reply: &Frame, code: &str, detail: &Value) {
    let response = body(reply);
    assert_eq!(reply.header.ty, FrameType::Error, "{response}");
    assert_eq!(response["code"], code, "{response}");
    assert_eq!(response.get("detail"), Some(detail), "{response}");
    assert_no_echo(reply);
}

fn argument_detail(field: &str, reason_code: &str) -> Value {
    json!({"field":field,"reason_code":reason_code})
}

fn pin_detail(
    tool: &CatalogTool,
    expected: impl serde::Serialize,
    current: impl serde::Serialize,
) -> Value {
    json!({"tool":tool.name,"expected":expected,"current":current})
}

fn structured(reply: &Frame, outcome: &str) -> Value {
    let response = body(reply);
    assert_eq!(reply.header.ty, FrameType::Response, "{response}");
    let structured = &response["structuredContent"];
    assert_eq!(structured["outcome"], outcome, "{response}");
    assert_no_echo(reply);
    structured.clone()
}

fn assert_native_invalid(reply: &Frame, field: &str, reason_code: &str) {
    assert_eq!(
        structured(reply, "invalid_request")["detail"],
        argument_detail(field, reason_code)
    );
}

async fn assert_noncurrent_history(wire: &Wire, tool: &CatalogTool, history: &[&str]) {
    let current = legacy_pin(tool);
    assert!(
        history.contains(&current.as_str()),
        "unrecognized live pin: {current}"
    );
    for &pin in history.iter().filter(|&&pin| pin != current) {
        let pin_fields = SchemaPin::parse(pin).unwrap();
        assert_eq!(pin_fields.tool, tool.name);
        let bad = json!({"action":SENTINEL});
        wire.assert_early_refusal(
            call(&tool.name, bad.clone(), Some(pin)),
            "invalid_request",
            argument_detail("arguments.action", "unsupported_value"),
        )
        .await;
        // A kept digest alone is insufficient to pass the legacy pin check.
        let wrong_semantics = SchemaPin::new(&tool.name, &pin_fields.schema_digest, 2)
            .encode()
            .unwrap();
        wire.assert_early_refusal(
            call(&tool.name, bad, Some(&wrong_semantics)),
            "tool_schema_changed",
            pin_detail(tool, pin_fields.schema_digest, &tool.schema_digest),
        )
        .await;
    }
}

#[tokio::test]
async fn browser_status_accepts_shipped_legacy_exact_versioned_and_unkept_pins() {
    let wire = Wire::new(planes(true));
    bind(&wire.planes, CHANNEL, "prefrontal").await;
    let tool = wire.tool(BROWSER).await;
    let current = versioned_pin(&tool);
    let unkept = tp2(BROWSER, OTHER_DIGEST, 1);
    assert_ne!(unkept, current);

    let ability = versioned_pin(&wire.tool(ABILITY).await);
    let request = ViewsRequest::new(vec![current.clone(), unkept.clone(), ability.clone()]);
    let reply = wire
        .exchange(json!({"name":"tool.views","arguments":request}))
        .await;
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
    let reply: ViewsReply = serde_json::from_slice(&reply.body).unwrap();
    reply.validate_for(&request).unwrap();
    assert!(matches!(reply.views[&current], ViewEntry::Manifest(_)));
    assert!(matches!(reply.views[&unkept], ViewEntry::Unknown));
    assert!(matches!(reply.views[&ability], ViewEntry::Unknown));

    let journal = wire.planes.browser.journal_export_for_test().await;
    let args = json!({"action":"status"});
    let unpinned = wire.exchange(call(BROWSER, args.clone(), None)).await;
    structured(&unpinned, "no_session");
    let current_legacy = current_browser_legacy_pin();
    assert_eq!(legacy_pin(&tool), current_legacy);
    assert!(!BROWSER_HISTORY.contains(&current_legacy.as_str()));
    for (index, pin) in [None, Some(current.as_str()), Some(unkept.as_str())]
        .into_iter()
        .chain(BROWSER_HISTORY.map(Some))
        .chain([Some(current_legacy.as_str())])
        .enumerate()
    {
        let request = call(BROWSER, args.clone(), pin);
        let before = wire.storage.contents();
        let reply = wire.exchange(request.clone()).await;
        assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
        assert_eq!(reply.body, unpinned.body, "{pin:?}");
        assert_eq!(
            wire.storage.contents(),
            before,
            "unpinned or pinned unkeyed call reserved a key"
        );
        let key = format!("version:status:{index}");
        let reply = wire.exchange(with_key(request, Some(&key))).await;
        assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
        assert_eq!(reply.body, unpinned.body, "{pin:?}");
        wire.assert_settled(&key, "no_session", &reply);
    }
    assert_eq!(wire.planes.browser.journal_export_for_test().await, journal);
}

#[tokio::test]
async fn legacy_browser_history_and_semantics_keep_their_refusal_order() {
    let wire = Wire::new(planes(true));
    bind(&wire.planes, CHANNEL, "prefrontal").await;
    let tool = wire.tool(BROWSER).await;
    let current = current_browser_legacy_pin();
    let pins = BROWSER_HISTORY
        .into_iter()
        .chain([current.as_str()])
        .collect::<Vec<_>>();
    assert_noncurrent_history(&wire, &tool, &pins).await;

    let bad = json!({"action":SENTINEL});
    for (digest, code, detail) in [
        (
            OTHER_DIGEST,
            "tool_schema_changed",
            pin_detail(&tool, OTHER_DIGEST, &tool.schema_digest),
        ),
        (
            tool.schema_digest.as_str(),
            "tool_semantics_changed",
            pin_detail(&tool, 2, 1),
        ),
    ] {
        let pin = SchemaPin::new(BROWSER, digest, 2).encode().unwrap();
        wire.assert_early_refusal(call(BROWSER, bad.clone(), Some(&pin)), code, detail)
            .await;
    }
}

#[tokio::test]
async fn pin_syntax_and_name_precede_availability_which_precedes_major() {
    let disabled = planes(false);
    #[cfg(any(target_os = "macos", windows))]
    let disabled = {
        let mut disabled = disabled;
        disabled.computer_admitted = Arc::default();
        disabled
    };
    let wire = Wire::new(disabled);
    bind(&wire.planes, CHANNEL, "prefrontal").await;
    let bad = json!({"action":SENTINEL});
    for pin in [
        json!(null),
        json!(3),
        json!("tp2:not-a-canonical-pin"),
        json!(tp2(COMPUTER, OTHER_DIGEST, 2)),
        json!(COMPUTER_HISTORY[0]),
    ] {
        let mut request = call(BROWSER, bad.clone(), None);
        request["schema_pin"] = pin;
        wire.assert_early_refusal(request, "invalid_request", json!({"field":"schema_pin"}))
            .await;
    }
    let current_browser_pin = current_browser_legacy_pin();
    let current_browser = SchemaPin::parse(&current_browser_pin).unwrap();
    let current_computer = SchemaPin::parse(COMPUTER_HISTORY[0]).unwrap();
    for (name, pin, code) in [
        (BROWSER, current_browser_pin, "tool_disabled"),
        (
            BROWSER,
            tp2(BROWSER, &current_browser.schema_digest, 2),
            "tool_disabled",
        ),
        (COMPUTER, COMPUTER_HISTORY[0].to_owned(), "tool_disabled"),
        (
            COMPUTER,
            tp2(COMPUTER, &current_computer.schema_digest, 2),
            "tool_disabled",
        ),
        (
            "absent_wire_tool",
            tp2("absent_wire_tool", OTHER_DIGEST, 2),
            "unknown_tool",
        ),
    ] {
        wire.assert_early_refusal(
            call(name, bad.clone(), Some(&pin)),
            code,
            json!({"tool":name}),
        )
        .await;
    }
}

#[tokio::test]
async fn browser_exact_digest_leaves_the_native_argument_refusal_intact() {
    let wire = Wire::new(planes(true));
    bind(&wire.planes, CHANNEL, "prefrontal").await;
    let tool = wire.tool(BROWSER).await;
    let legacy = legacy_pin(&tool);
    let current = versioned_pin(&tool);
    let other = tp2(BROWSER, OTHER_DIGEST, 1);
    let journal = wire.planes.browser.journal_export_for_test().await;

    for (args, field, reason) in [
        (
            json!({"action":"status","unoffered":SENTINEL}),
            "unoffered",
            "unknown_field",
        ),
        (json!({"action":SENTINEL}), "action", "unsupported_value"),
    ] {
        wire.assert_early_refusal(
            call(BROWSER, args.clone(), Some(&other)),
            "invalid_request",
            argument_detail(&format!("arguments.{field}"), reason),
        )
        .await;
        for (index, pin) in [None, Some(legacy.as_str()), Some(&current)]
            .into_iter()
            .enumerate()
        {
            let request = call(BROWSER, args.clone(), pin);
            let before = wire.storage.contents();
            let native = wire.exchange(request.clone()).await;
            assert_native_invalid(&native, field, reason);
            assert_eq!(wire.storage.contents(), before);

            // Native refusals still go through the ordinary keyed reservation and settlement.
            let key = format!("version:native:{field}:{index}");
            let keyed = wire.exchange(with_key(request, Some(&key))).await;
            assert_native_invalid(&keyed, field, reason);
            assert_eq!(keyed.body, native.body);
            wire.assert_settled(&key, "invalid_request", &keyed);
        }
    }
    assert_eq!(wire.planes.browser.journal_export_for_test().await, journal);
}

#[tokio::test]
async fn browser_replay_keeps_one_reservation_but_still_checks_the_pin_and_current_schema() {
    let wire = Wire::new(planes(true));
    bind(&wire.planes, CHANNEL, "prefrontal").await;
    let tool = wire.tool(BROWSER).await;
    let first_pin = tp2(BROWSER, OTHER_DIGEST, 1);
    let wrong_major = tp2(BROWSER, OTHER_DIGEST, 2);
    let current = versioned_pin(&tool);

    // Model a compatible caller whose flat schema had one extra mode. Keeps
    // the action as status even when a replay carries the removed enum value.
    let mut previous_schema = tool.input_schema.clone();
    let modes = previous_schema["properties"]["mode"]["enum"]
        .as_array_mut()
        .unwrap();
    assert!(!modes.contains(&json!(SENTINEL)));
    modes.push(json!(SENTINEL));
    let second_pin = ViewTool::new_versioned(BROWSER, previous_schema, INITIAL)
        .schema_pin()
        .unwrap();
    assert_ne!(second_pin, current);
    assert_ne!(second_pin, first_pin);

    // Reuse the same bind and direct origin for every attempt at this key.
    let key = "version:replay";
    let journal = wire.planes.browser.journal_export_for_test().await;
    wire.assert_not_reserved(key);
    let ok = json!({"action":"status"});
    let first = wire
        .exchange(with_key(
            call(BROWSER, ok.clone(), Some(&first_pin)),
            Some(key),
        ))
        .await;
    structured(&first, "no_session");
    wire.assert_settled(key, "no_session", &first);
    let settled = wire.storage.contents();
    assert!(settled.is_some());

    let parser_rejects = json!({"action":"status","url":SENTINEL});
    for (pin, args) in [
        (&first_pin, &ok),
        (&second_pin, &ok),
        (&second_pin, &parser_rejects),
    ] {
        let reply = wire
            .exchange(with_key(call(BROWSER, args.clone(), Some(pin)), Some(key)))
            .await;
        assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
        assert_eq!(reply.body, first.body);
        wire.assert_settled(key, "no_session", &first);
        assert_eq!(
            wire.storage.contents(),
            settled,
            "replay wrote another reservation"
        );
    }

    let unsupported = json!({"action":"status","unoffered":SENTINEL});
    for (pin, args, code, detail) in [
        (
            &wrong_major,
            &unsupported,
            "tool_major_changed",
            pin_detail(&tool, &wrong_major, &current),
        ),
        (
            &second_pin,
            &unsupported,
            "invalid_request",
            argument_detail("arguments.unoffered", "unknown_field"),
        ),
        (
            &second_pin,
            &json!({"action":"status","mode":SENTINEL}),
            "invalid_request",
            argument_detail("arguments.mode", "unsupported_value"),
        ),
    ] {
        let request = call(BROWSER, args.clone(), Some(pin));
        let refused = wire.exchange(with_key(request.clone(), Some(key))).await;
        assert_error(&refused, code, &detail);
        wire.assert_settled(key, "no_session", &first);
        assert_eq!(wire.storage.contents(), settled);
        wire.assert_early_refusal(request, code, detail).await;
    }

    let control = "version:native-control";
    let native = wire
        .exchange(with_key(
            call(BROWSER, parser_rejects, Some(&second_pin)),
            Some(control),
        ))
        .await;
    assert_native_invalid(&native, "url", "unknown_field");
    wire.assert_settled(control, "invalid_request", &native);

    let corrected = "version:corrected";
    let before = wire.storage.contents();
    let invalid = wire
        .exchange(with_key(
            call(BROWSER, unsupported, Some(&second_pin)),
            Some(corrected),
        ))
        .await;
    assert_error(
        &invalid,
        "invalid_request",
        &argument_detail("arguments.unoffered", "unknown_field"),
    );
    wire.assert_not_reserved(corrected);
    assert_eq!(wire.storage.contents(), before);

    let fixed = wire
        .exchange(with_key(
            call(BROWSER, ok, Some(&second_pin)),
            Some(corrected),
        ))
        .await;
    assert_eq!(fixed.header.ty, FrameType::Response, "{}", body(&fixed));
    assert_eq!(fixed.body, first.body);
    wire.assert_settled(corrected, "no_session", &fixed);
    wire.assert_settled(key, "no_session", &first);
    assert_eq!(wire.planes.browser.journal_export_for_test().await, journal);
}

#[tokio::test]
async fn ability_admission_checks_open_input_without_resolving_an_ability() {
    let wire = Wire::new(planes(false));
    bind(&wire.planes, CHANNEL, "prefrontal").await;
    let tool = wire.tool(ABILITY).await;
    let legacy = legacy_pin(&tool);
    assert_eq!(
        legacy,
        "tp1:ability_use:e6a408382d79f8b1bba8b6afeb45bb4682a90d31df31a21d1daf26b7d3555220:1"
    );
    let current = versioned_pin(&tool);
    let other = tp2(ABILITY, OTHER_DIGEST, 1);
    let foreign_legacy = SchemaPin::new(ABILITY, OTHER_DIGEST, 1).encode().unwrap();
    let valid = json!({"ability":"inactive-fixture","action":"noop","input":{"arbitrary":[true,{"anything":SENTINEL}]}});
    let invalid = json!({"ability":"inactive-fixture","action":"noop","input":SENTINEL});
    wire.assert_early_refusal(
        call(ABILITY, invalid.clone(), Some(&foreign_legacy)),
        "tool_schema_changed",
        pin_detail(&tool, OTHER_DIGEST, &tool.schema_digest),
    )
    .await;
    wire.assert_early_refusal(
        call(ABILITY, invalid, Some(&other)),
        "invalid_request",
        argument_detail("arguments.input", "wrong_type"),
    )
    .await;

    // The route has no authorized agent, so even well-formed calls stop
    // before resolving an ability or touching any of its operations.
    let native = wire.exchange(call(ABILITY, valid.clone(), None)).await;
    structured(&native, "ability_agent_required");
    for (index, pin) in [legacy, current, other].iter().enumerate() {
        let request = call(ABILITY, valid.clone(), Some(pin));
        let before = wire.storage.contents();
        let response = wire.exchange(request.clone()).await;
        assert_eq!(
            response.header.ty,
            FrameType::Response,
            "{}",
            body(&response)
        );
        assert_eq!(response.body, native.body);
        assert_eq!(wire.storage.contents(), before);
        let key = format!("version:ability:{index}");
        let response = wire.exchange(with_key(request, Some(&key))).await;
        structured(&response, "ability_agent_required");
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn computer_pins_follow_each_admitted_action_set_without_sending_input() {
    use cerebellum_computer::capability::ComputerCapability;
    use subc_protocol::call_mode::CallMode;

    for (kept, click, drag) in [
        (COMPUTER_HISTORY[0], false, true),
        (COMPUTER_HISTORY[1], true, true),
        (COMPUTER_HISTORY[2], false, false),
    ] {
        let mut isolated = planes(true);
        isolated.computer_admitted = Arc::new(
            ComputerCapability::ALL
                .into_iter()
                .map(|capability| capability.capability_id().to_string())
                .filter(|name| cerebellum::computer_capability::servable(name).is_some())
                .filter(|name| click || name != "computer.takeover_click")
                .filter(|name| drag || name != "computer.takeover_drag")
                .collect(),
        );
        let mut wire = Wire::new(isolated);
        wire.principal = "reserved:basal";
        // A flow route refuses takeover even when the action is admitted.
        let mode = CallMode::Flow;
        super::bind_with_scope_mode(
            &wire.planes,
            CHANNEL,
            "basal",
            super::mode_scope(&mode),
            Some(mode),
        )
        .await;
        let tool = wire.tool(COMPUTER).await;
        let actions = tool.input_schema["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(actions.contains(&json!("takeover_move")));
        assert!(actions.contains(&json!("takeover_scroll")));
        assert_eq!(actions.contains(&json!("takeover_click")), click);
        assert_eq!(actions.contains(&json!("takeover_drag")), drag);
        let legacy = legacy_pin(&tool);
        assert_eq!(legacy, kept);
        assert_noncurrent_history(&wire, &tool, &COMPUTER_HISTORY).await;

        let current = versioned_pin(&tool);
        assert_cross_set_computer_pins(&wire, &tool, &legacy, &current).await;
        let other = tp2(COMPUTER, OTHER_DIGEST, 1);
        let wrong_major = tp2(COMPUTER, OTHER_DIGEST, 2);
        let bad = json!({"action":SENTINEL});
        wire.assert_early_refusal(
            call(COMPUTER, bad.clone(), Some(&wrong_major)),
            "tool_major_changed",
            pin_detail(&tool, &wrong_major, &current),
        )
        .await;
        wire.assert_early_refusal(
            call(COMPUTER, bad.clone(), Some(&other)),
            "invalid_request",
            argument_detail("arguments.action", "unsupported_value"),
        )
        .await;

        let shared =
            json!({"action":"takeover_move","image_id":"fixture-image","to":{"x":1,"y":1}});
        let control = wire.exchange(call(COMPUTER, shared.clone(), None)).await;
        assert_eq!(
            structured(&control, "consent_unavailable")["detail"],
            json!({"reason":"takeover_not_for_flows"})
        );
        for (index, pin) in [None, Some(legacy.as_str()), Some(&current), Some(&other)]
            .into_iter()
            .enumerate()
        {
            let request = call(COMPUTER, shared.clone(), pin);
            let before = wire.storage.contents();
            let reply = wire.exchange(request.clone()).await;
            structured(&reply, "consent_unavailable");
            assert_eq!(reply.body, control.body);
            assert_eq!(wire.storage.contents(), before);
            let key = format!("version:computer:{index}");
            let keyed = wire.exchange(with_key(request, Some(&key))).await;
            structured(&keyed, "consent_unavailable");
            assert_eq!(keyed.body, control.body);
            wire.assert_settled(&key, "consent_unavailable", &keyed);
        }

        for (index, pin) in [None, Some(legacy.as_str()), Some(&current)]
            .into_iter()
            .enumerate()
        {
            let request = call(COMPUTER, bad.clone(), pin);
            let before = wire.storage.contents();
            let reply = wire.exchange(request.clone()).await;
            assert_native_invalid(&reply, "action", "unsupported_value");
            assert_eq!(wire.storage.contents(), before);
            let key = format!("version:computer-native:{index}");
            let keyed = wire.exchange(with_key(request, Some(&key))).await;
            assert_native_invalid(&keyed, "action", "unsupported_value");
            assert_eq!(keyed.body, reply.body);
            wire.assert_settled(&key, "invalid_request", &keyed);
        }
    }
}

#[cfg(target_os = "macos")]
async fn assert_cross_set_computer_pins(
    wire: &Wire,
    tool: &CatalogTool,
    current_legacy: &str,
    current: &str,
) {
    let actions = |schema: &Value| {
        schema["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .clone()
    };
    let live_actions = actions(&tool.input_schema);
    for (set, kept) in COMPUTER_HISTORY.into_iter().enumerate() {
        if kept == current_legacy {
            continue;
        }
        let legacy = SchemaPin::parse(kept).unwrap();
        let versioned = tp2(COMPUTER, &legacy.schema_digest, INITIAL.major);
        let request = ViewsRequest::new(vec![kept.into(), versioned.clone(), current.into()]);
        let response = wire
            .exchange(json!({"name":"tool.views","arguments":request}))
            .await;
        assert_eq!(response.header.ty, FrameType::Response);
        let reply: ViewsReply = serde_json::from_slice(&response.body).unwrap();
        reply.validate_for(&request).unwrap();
        let action_enum = |pin: &str| {
            let ViewEntry::Manifest(view) = &reply.views[pin] else {
                panic!("expected a kept view for {pin}");
            };
            actions(&view.tool.as_ref().unwrap().input_schema)
        };
        let kept_actions = action_enum(kept);
        assert_eq!(action_enum(&versioned), kept_actions);
        assert_eq!(action_enum(current), live_actions);

        let admits = |actions: &[Value], action| actions.contains(&json!(action));
        assert!(admits(&kept_actions, "takeover_move"));
        assert!(admits(&live_actions, "takeover_move"));
        let click = "takeover_click";
        let drag = "takeover_drag";
        assert_eq!(admits(&kept_actions, click), set == 1);
        assert_eq!(admits(&kept_actions, drag), set != 2);
        assert!(
            [click, drag]
                .into_iter()
                .any(|action| { admits(&kept_actions, action) != admits(&live_actions, action) }),
            "the two action sets must differ in click or drag"
        );

        for (scheme, pin) in [kept, versioned.as_str()].into_iter().enumerate() {
            let point = json!({"x":1,"y":1});
            for (action, args) in [
                ("takeover_move", json!({"to":point})),
                (click, json!({"x":1,"y":1})),
                (drag, json!({"from":point,"to":point})),
            ] {
                let mut args = args;
                args["action"] = json!(action);
                args["image_id"] = json!(SENTINEL);
                let request = call(COMPUTER, args.clone(), Some(pin));
                if !admits(&live_actions, action) {
                    if admits(&kept_actions, action) {
                        wire.assert_early_refusal(
                            request,
                            "invalid_request",
                            argument_detail("arguments.action", "unsupported_value"),
                        )
                        .await;
                    }
                    continue;
                }

                // A shared action and a live-only action reach the same flow
                // refusal as the exact pin, before any platform input handler.
                let control = wire.exchange(call(COMPUTER, args, Some(current))).await;
                assert_eq!(
                    structured(&control, "consent_unavailable")["detail"],
                    json!({"reason":"takeover_not_for_flows"})
                );
                let before = wire.storage.contents();
                let reply = wire.exchange(request.clone()).await;
                structured(&reply, "consent_unavailable");
                assert_eq!(reply.body, control.body);
                assert_eq!(wire.storage.contents(), before);
                let key = format!("version:cross-set:{set}:{scheme}:{action}");
                let reply = wire.exchange(with_key(request, Some(&key))).await;
                structured(&reply, "consent_unavailable");
                assert_eq!(reply.body, control.body);
                wire.assert_settled(&key, "consent_unavailable", &reply);
            }
        }
    }
}
