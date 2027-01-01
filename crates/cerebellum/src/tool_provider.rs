//! Provider operations use the tool route but are not model tools. Catalogs
//! share HELLO's flat definitions; pulls read only the verified custodian's log.

use crate::*;
use cortexkit_role_tool_provider::call::{SchemaPin, VersionedSchemaPin};
use cortexkit_role_tool_provider::catalog::{
    check_capability_guides, composition_digest, schema_digest, select_direct,
    select_tools_omitting, session_capabilities, CatalogAnswer, CatalogRequest, CatalogTool, Reply,
    ToolVersion,
};
use cortexkit_role_tool_provider::describe::{Major, RoleDescribe};
use cortexkit_role_tool_provider::late_results::{AckRequest, LateEntry, LateResultsRequest};
use cortexkit_role_tool_provider::ops;
use cortexkit_role_tool_provider::result::ResultFormat;
use cortexkit_role_tool_provider::{
    check_capability_tag, errors, CATALOG_DIRECT, CATALOG_TOOLS, CATALOG_TOOLS_OMIT, PROVIDES,
};
use serde_json::Map;
use std::sync::LazyLock;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use std::{collections::BTreeSet, sync::Mutex};
use subc_protocol::call_mode::CallMode;

pub(crate) use cerebellum_core::argument_check;
#[cfg(test)]
mod assigned_mail;
mod capability_guides;
mod views;

const INITIAL_TOOL_VERSION: ToolVersion = ToolVersion::new(1, 0, 0);
// Description edits raise the minor version even when the input schema and
// its identifier stay the same. Guides are outside the tool definition.
const BROWSER_TOOL_VERSION: ToolVersion = ToolVersion::new(1, 7, 0);

#[cfg(test)]
thread_local! {
    static DEFINITION_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn view_replies() -> Vec<(String, Vec<u8>)> {
    views::published_replies()
}

pub(crate) fn is_discovery(name: &str) -> bool {
    matches!(
        name,
        ops::ROLE_DESCRIBE | ops::TOOL_CATALOG | ops::TOOL_VIEWS
    )
}

pub(crate) fn is_operation(name: &str) -> bool {
    is_discovery(name) || matches!(name, ops::LATE_RESULTS | ops::LATE_RESULTS_ACK)
}

pub fn browser_tools() -> Vec<subc_protocol::manifest::Tool> {
    manifest::browser_control_tools()
        .into_iter()
        .chain(manifest::browser_wire_tools())
        .filter(|tool| dispatchable_tool_with_browser(&tool.name, true).is_some())
        .collect()
}

fn catalog_tools(planes: &Planes) -> Vec<CatalogTool> {
    [
        computer_definition(planes),
        browser_definition(planes.browser_admitted()),
        Some(ability_definition()),
        #[cfg(mail_source_reviewed)]
        Some(assigned_mail_definition()),
    ]
    .into_iter()
    .flatten()
    .map(|tool| (*tool).clone())
    .collect()
}

fn browser_definition(admitted: bool) -> Option<Arc<CatalogTool>> {
    static DEFINITION: LazyLock<Option<Arc<CatalogTool>>> = LazyLock::new(|| {
        let names: Vec<_> = browser_tools().into_iter().map(|tool| tool.name).collect();
        build_browser_definition(&names).map(Arc::new)
    });
    if admitted {
        (*DEFINITION).clone()
    } else {
        None
    }
}

fn ability_definition() -> Arc<CatalogTool> {
    static DEFINITION: LazyLock<Arc<CatalogTool>> =
        LazyLock::new(|| Arc::new(build_ability_definition()));
    Arc::clone(&DEFINITION)
}
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
struct ComputerDefinition {
    admitted: Arc<BTreeSet<String>>,
    tool: Option<Arc<CatalogTool>>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn computer_definition(planes: &Planes) -> Option<Arc<CatalogTool>> {
    static SLOT: Mutex<Option<ComputerDefinition>> = Mutex::new(None);
    computer_definition_in(&SLOT, &planes.computer_admitted)
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn computer_definition_in(
    slot: &Mutex<Option<ComputerDefinition>>,
    admitted: &Arc<BTreeSet<String>>,
) -> Option<Arc<CatalogTool>> {
    if let Some(entry) = slot.lock().unwrap().as_ref() {
        if Arc::ptr_eq(&entry.admitted, admitted) || entry.admitted.as_ref() == admitted.as_ref() {
            return entry.tool.clone();
        }
    }

    // Keep an owned reference to the key so edits through Arc::make_mut cannot
    // change the set behind a cached definition. Build without holding the lock.
    let names: Vec<_> = admitted.iter().cloned().collect();
    let tool = build_computer_definition(&names).map(Arc::new);
    let previous = slot.lock().unwrap().replace(ComputerDefinition {
        admitted: Arc::clone(admitted),
        tool: tool.clone(),
    });
    drop(previous);
    // A competing miss may replace the slot, but this call owns its definition.
    tool
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn computer_definition(_: &Planes) -> Option<Arc<CatalogTool>> {
    None
}

fn definition_for_call(
    planes: &Planes,
    name: &str,
    browser_admitted: bool,
) -> Option<Arc<CatalogTool>> {
    match name {
        flat_tools::BROWSER_USE => browser_definition(browser_admitted),
        flat_tools::COMPUTER_USE => computer_definition(planes),
        flat_tools::ABILITY_USE => Some(ability_definition()),
        #[cfg(any(test, module_fixtures, mail_source_reviewed))]
        mail_address::assigned_tool::NAME
            if cfg!(mail_source_reviewed) || planes.assigned_mail.is_some() =>
        {
            Some(assigned_mail_definition())
        }
        _ => None,
    }
}

#[cfg(test)]
fn definitions(browser_names: &[String], computer_names: &[String]) -> Vec<CatalogTool> {
    [
        build_computer_definition(computer_names),
        build_browser_definition(browser_names),
        Some(build_ability_definition()),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(any(test, target_os = "macos", target_os = "windows", target_os = "linux"))]
fn build_computer_definition(names: &[String]) -> Option<CatalogTool> {
    Some(build_definition(
        flat_tools::computer_tool(names)?,
        capability_guides::COMPUTER_TAG,
        budgets::COMPUTER_REPLY_MAX_MS,
        INITIAL_TOOL_VERSION,
    ))
}

fn build_browser_definition(names: &[String]) -> Option<CatalogTool> {
    Some(build_definition(
        flat_tools::browser_tool(names)?,
        capability_guides::BROWSER_TAG,
        budgets::BROWSER_REPLY_MAX_MS,
        BROWSER_TOOL_VERSION,
    ))
}

fn build_ability_definition() -> CatalogTool {
    build_definition(
        flat_tools::ability_tool(),
        flat_tools::ABILITY_USE_CAPABILITY,
        budgets::BROWSER_REPLY_MAX_MS,
        INITIAL_TOOL_VERSION,
    )
}

#[cfg(any(test, module_fixtures, mail_source_reviewed))]
pub fn assigned_mail_definition() -> Arc<CatalogTool> {
    static DEFINITION: LazyLock<Arc<CatalogTool>> = LazyLock::new(|| {
        use mail_address::assigned_tool::{self, CAPABILITY};

        check_capability_tag(CAPABILITY).expect("provider capability tag is valid");
        Arc::new(
            new_definition(
                assigned_tool::definition(),
                budgets::BROWSER_REPLY_MAX_MS,
                INITIAL_TOOL_VERSION,
                vec![CallMode::Classic, CallMode::Codemode],
            )
            .with_capabilities(vec![CAPABILITY.into()])
            .with_emits_events(false),
        )
    });
    Arc::clone(&DEFINITION)
}

fn build_definition(
    tool: subc_protocol::manifest::Tool,
    tag: &str,
    max_ms: u64,
    version: ToolVersion,
) -> CatalogTool {
    let tags = if tag == flat_tools::ABILITY_USE_CAPABILITY {
        vec![tag.to_string()]
    } else {
        vec![tag.to_string(), format!("cerebellum:{tag}")]
    };
    for tag in &tags {
        check_capability_tag(tag).expect("provider capability tag is valid");
    }
    let definition = new_definition(
        tool,
        max_ms,
        version,
        vec![CallMode::Classic, CallMode::Codemode, CallMode::Flow],
    )
    .with_capabilities(tags);
    if tag == flat_tools::ABILITY_USE_CAPABILITY {
        definition.with_emits_events(false)
    } else {
        definition
    }
}

fn new_definition(
    tool: subc_protocol::manifest::Tool,
    max_ms: u64,
    version: ToolVersion,
    modes: Vec<CallMode>,
) -> CatalogTool {
    #[cfg(test)]
    DEFINITION_BUILDS.with(|builds| builds.set(builds.get() + 1));
    // The bound ends at terminal-frame delivery or connection failure,
    // not at enqueueing the reply on the connection's output channel.
    let mut definition = CatalogTool::new(
        tool.name,
        schema_digest(&tool.schema).expect("flat schema canonicalizes structurally"),
        1,
        tool.schema,
    )
    .with_version(version)
    .with_reply(Reply::new(max_ms));
    definition.modes = Some(modes);
    definition.result_format = Some(ResultFormat::ToolResultV1);
    cortexkit_role_tool_provider::catalog::check_modes(&definition)
        .expect("only known, unique call modes are declared");
    definition.description = tool.description;
    definition
}

pub(crate) fn check_call_mode(
    name: &str,
    mode: &CallMode,
    planes: &Planes,
) -> Result<(), ErrorBody> {
    if is_operation(name) || name == ops::TOOL_WITHDRAW {
        return Ok(());
    }
    #[cfg(any(test, module_fixtures, mail_source_reviewed))]
    if name == mail_address::assigned_tool::NAME
        && (cfg!(mail_source_reviewed) || planes.assigned_mail.is_some())
    {
        // The Mail reader checks the caller and mode together without telling
        // a caller why they cannot read an assignment.
        return Ok(());
    }
    // Legacy capability names use the same mode policy as the flat tools that
    // dispatch them. Keeping one policy prevents bypassing it through an alias.
    let tool = definition_for_call(planes, name, planes.browser_admitted());
    let mut fallback;
    let definition = if let Some(tool) = tool.as_deref() {
        tool
    } else {
        fallback = CatalogTool::new(name, "", 1, json!({}));
        fallback.modes = Some(vec![CallMode::Classic, CallMode::Codemode, CallMode::Flow]);
        &fallback
    };
    if !cortexkit_role_tool_provider::catalog::serves_call_mode(definition, mode) {
        return Err(ErrorBody::new(
            errors::CALL_MODE_UNSUPPORTED,
            "this tool does not serve the route's call mode",
        )
        .with_detail(json!({"tool": name, "mode": mode})));
    }
    Ok(())
}

pub(crate) fn no_catalog_variants(field: &str) -> ErrorBody {
    errors::invalid_request(field, "no variants or system text are served")
}

fn catalog(
    arguments: &Map<String, Value>,
    admitted_tools: impl FnOnce() -> Vec<CatalogTool>,
) -> Result<Value, ErrorBody> {
    for field in arguments.keys() {
        if !matches!(
            field.as_str(),
            "params" | "preset" | "composition" | "system_text" | "digest_only"
        ) {
            return Err(errors::invalid_request(field, "unknown catalog member"));
        }
    }
    // There are no variants or text-resolution axes. Refuse them rather than
    // silently offering a default configuration the caller did not request.
    for field in ["preset", "system_text"] {
        if arguments.contains_key(field) {
            return Err(no_catalog_variants(field));
        }
    }
    for (field, value) in arguments {
        let valid = match field.as_str() {
            "params" | "composition" => value.is_object(),
            "digest_only" => value.is_boolean(),
            _ => true,
        };
        if !valid {
            return Err(errors::invalid_request(field, "wrong catalog member type"));
        }
    }
    let request: CatalogRequest = serde_json::from_value(Value::Object(arguments.clone()))
        .map_err(|error| errors::invalid_request("arguments", error.to_string()))?;
    if request
        .params
        .keys()
        .any(|key| !matches!(key.as_str(), "tools" | "tools_missing" | "direct"))
    {
        return Err(errors::invalid_request(
            "params",
            "only tools, tools_missing and direct are supported catalog params",
        ));
    }
    let tools = admitted_tools();
    let mut omitted = None;
    let tools = if request.params.is_empty() {
        tools
    } else {
        // Check shape and admission together so the first unserved name is
        // refused even if a later entry is malformed.
        let selected = select_tools_omitting(&request.params, &tools)?;
        omitted = selected.omitted;
        select_direct(&request.params, &selected.tools)?
            .into_iter()
            .cloned()
            .collect()
    };
    let mut answer = CatalogAnswer::new("", "")
        .with_tools(tools)
        .with_capabilities(Map::from_iter([(
            session_capabilities::LATE_RESULTS.into(),
            json!(true),
        )]));
    // Agent Coordination discovers assigned Mail by capability before it
    // knows which tool name to select. Other guides still require a selection.
    let selected = request.params.contains_key("tools");
    let mut guides = if selected {
        capability_guides::for_tools(&answer.tools)
    } else {
        Default::default()
    };
    capability_guides::add_assigned_mail(&answer.tools, &mut guides);
    if selected || !guides.is_empty() {
        answer = answer.with_capability_guides(guides);
        check_capability_guides(&answer).expect("shipped capability guides match the catalog");
    }
    if let Some(composition) = request.composition {
        answer.composition_digest = Some(
            composition_digest(&Value::Object(composition))
                .map_err(|error| errors::invalid_request("composition", error.to_string()))?,
        );
    }
    // CatalogAnswer::new above leaves generation and catalog_digest empty;
    // hash that content before filling them to avoid hashing a digest into
    // itself. Content-addressed generation needs no mutable counter.
    let digest = manifest::sha256_hex(&manifest::canonical_json_bytes(
        &serde_json::to_value(&answer).expect("catalog serializes"),
    ));
    answer.generation = digest.clone();
    answer.catalog_digest = digest;
    let mut reply = if request.digest_only == Some(true) {
        json!({"generation":answer.generation,"catalog_digest":answer.catalog_digest})
    } else {
        serde_json::to_value(answer).expect("catalog serializes")
    };
    // Added after the digest, which covers only the served tools.
    if let Some(omitted) = omitted {
        reply["omitted"] = json!(omitted);
    }
    Ok(reply)
}

#[cfg(all(test, windows, not(windows_agent_browser_reviewed)))]
#[test]
fn windows_browser_unbound_catalog_pin() {
    let config = browser_config::parse_browser_config(
        r#"{"browser":{
            "executable_path":"C:\\browser-fixture\\chrome.exe",
            "expected_identity":"previous-string-pin",
            "launch_handshake_deadline_ms":1000,
            "termination_grace_period_ms":1000,
            "browser_idle_timeout_ms":30000,
            "browser_exit_observation_deadline_ms":1000,
            "navigation_settle_deadline_ms":1000
        }}"#,
    )
    .expect("string-valued Windows config must still parse")
    .expect("the fixture must have a browser block");
    assert_eq!(
        config.expected_identity.as_deref(),
        Some("previous-string-pin")
    );
    let mut planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        Some(config.clone()),
        JournalPersistence::Isolated,
    );
    // Only the browser is asked about here, whatever desktop keys this build has.
    planes.computer_admitted = Arc::default();
    assert!(planes.runtime_browser.is_none());
    assert!(planes.launch_service.is_none());
    let actual = catalog(&Map::new(), || catalog_tools(&planes)).unwrap();
    assert_eq!(
        catalog(&Map::new(), || catalog_tools(
            &planes.clone().with_synthetic_browser_dispatch()
        ))
        .unwrap(),
        actual
    );
    let expected = include_str!("../tests/fixtures/windows-browser-unbound-catalog.json");
    let tool_names = actual["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(tool_names, [flat_tools::ABILITY_USE]);
    let legacy = catalog(&Map::new(), || {
        catalog_tools(&planes)
            .into_iter()
            .filter(|tool| tool.name != flat_tools::ABILITY_USE)
            .collect()
    })
    .unwrap();
    assert_eq!(
        format!("{}\n", serde_json::to_string_pretty(&legacy).unwrap()),
        expected
    );
    let configured = serialize_manifest_with_browser_configuration(
        "cerebellum",
        &BrowserSurface::Available(config),
    );
    let unconfigured =
        serialize_manifest_with_browser_configuration("cerebellum", &BrowserSurface::NotConfigured);
    assert_eq!(
        configured, unconfigured,
        "unbound Windows HELLO must not advertise browser tools"
    );
}

pub(crate) fn check_tool_call(
    object: &Map<String, Value>,
    planes: &Planes,
) -> Result<(), ErrorBody> {
    let Some(name) = object.get("name").and_then(Value::as_str) else {
        return Ok(());
    };
    if is_operation(name) || name == ops::TOOL_WITHDRAW {
        return Ok(());
    }
    let pin = match object.get("schema_pin") {
        None => None,
        Some(Value::String(value)) => Some(
            VersionedSchemaPin::parse(value)
                .map_err(|error| errors::invalid_request("schema_pin", error.to_string()))?,
        ),
        Some(_) => {
            return Err(errors::invalid_request(
                "schema_pin",
                "expected a canonical pin string",
            ))
        }
    };
    if pin.as_ref().is_some_and(|pin| pin.tool() != name) {
        return Err(errors::invalid_request(
            "schema_pin",
            "pin names another tool",
        ));
    }
    if pin.is_none() && !matches!(name, flat_tools::BROWSER_USE | flat_tools::COMPUTER_USE) {
        return Ok(());
    }
    let tool = definition_for_call(planes, name, planes.browser_dispatch_admitted());
    let Some(tool) = tool else {
        return Err(
            if matches!(name, flat_tools::BROWSER_USE | flat_tools::COMPUTER_USE) {
                errors::tool_disabled(name)
            } else {
                errors::unknown_tool(name)
            },
        );
    };
    if let Some(pin) = pin {
        check_admitted_pin(&tool, &pin, object.get("arguments"))?;
    }
    Ok(())
}

fn check_admitted_pin(
    tool: &CatalogTool,
    pin: &VersionedSchemaPin,
    arguments: Option<&Value>,
) -> Result<(), ErrorBody> {
    let digest_changed = match pin {
        VersionedSchemaPin::Tp2(pin) => {
            let VersionedSchemaPin::Tp2(current) = tool.schema_pin() else {
                unreachable!("served catalog tools declare a version");
            };
            if pin.major != current.major {
                let expected = pin.encode().expect("the request pin has been parsed");
                let current = current.encode().expect("the current pin is valid");
                return Err(errors::tool_major_changed(&tool.name, &expected, &current));
            }
            pin.schema_digest != current.schema_digest
        }
        VersionedSchemaPin::Tp1(pin) => {
            let current = legacy_pin(tool);
            let digest_changed = pin.schema_digest != current.schema_digest;
            if pin != &current && !views::shipped_legacy_pins().contains(pin) {
                let (code, expected, current) = if digest_changed {
                    (
                        errors::TOOL_SCHEMA_CHANGED,
                        json!(pin.schema_digest),
                        json!(current.schema_digest),
                    )
                } else {
                    (
                        errors::TOOL_SEMANTICS_CHANGED,
                        json!(pin.semantics),
                        json!(current.semantics),
                    )
                };
                return Err(
                    ErrorBody::new(code, "the tool no longer honors this schema pin").with_detail(
                        json!({"tool":tool.name,"expected":expected,"current":current}),
                    ),
                );
            }
            digest_changed
        }
        _ => {
            return Err(errors::invalid_request(
                "schema_pin",
                "unsupported pin scheme",
            ))
        }
    };
    if digest_changed {
        argument_check::check_arguments(arguments, &tool.input_schema)
            .map_err(|error| malformed(&error.field, error.reason_code))?;
    }
    Ok(())
}

fn legacy_pin(tool: &CatalogTool) -> SchemaPin {
    SchemaPin::new(&tool.name, &tool.schema_digest, tool.semantics)
}

/// A role op's refusal of a malformed request, sent as an `ERROR` frame as the
/// tool-provider contract requires of every refusal. A caller decodes a
/// `RESPONSE` body as the op's answer, so a refusal sent that way reads as a
/// broken answer.
fn malformed(field: &str, reason_code: &str) -> ErrorBody {
    errors::invalid_request(field, format!("{field}: {reason_code}"))
        .with_detail(json!({"field": field, "reason_code": reason_code}))
}

pub(crate) async fn send_error(
    error: ErrorBody,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    writer: &mpsc::Sender<Frame>,
) -> Result<(), ModuleError> {
    let out = Frame::build_with_version(
        ver,
        FrameType::Error,
        control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&error).map_err(ModuleError::Json)?,
    )
    .map_err(|error| ModuleError::Message(error.to_string()))?;
    send(writer, out).await
}

pub(crate) async fn serve(
    object: &Map<String, Value>,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    let Some(facts) = planes.routes.get(channel, epoch) else {
        return send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "route_not_bound",
            "provider operations require an accepted tool route",
        )
        .await;
    };
    // Reading a late result is not acting in a conversation. Requiring current
    // session authority here would strand results after a scope ends.
    if !matches!(
        facts.principal,
        Some(subc_protocol::Principal::Direct | subc_protocol::Principal::Reserved { .. })
    ) {
        return send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "principal_denied",
            "provider operations require a verified principal",
        )
        .await;
    }
    if let Some(field) = object.keys().find(|field| {
        !matches!(
            field.as_str(),
            "name" | "arguments" | "preset" | "progress_token" | "tool_call_id"
        )
    }) {
        return send_error(
            malformed(field, "unknown_field"),
            (ver, channel, epoch, corr),
            writer,
        )
        .await;
    }
    // This provider serves no presets. A non-null preset is refused by name,
    // as on tool calls, rather than served as if it were absent.
    if let Some(preset) = object.get("preset").filter(|value| !value.is_null()) {
        return send_error(
            errors::invalid_request("preset", "this provider serves no presets").with_detail(
                json!({"field": "preset", "reason_code": "unsupported_value", "value": preset}),
            ),
            (ver, channel, epoch, corr),
            writer,
        )
        .await;
    }
    let Some(Value::Object(arguments)) = object.get("arguments") else {
        return send_error(
            malformed("arguments", "wrong_type"),
            (ver, channel, epoch, corr),
            writer,
        )
        .await;
    };
    let name = object["name"]
        .as_str()
        .expect("operation name checked by dispatcher");
    let principal = journal::call_records::principal_label(facts.principal.as_ref());
    let result: Result<Value, ErrorBody> = match name {
        ops::ROLE_DESCRIBE => {
            if let Some(field) = arguments.keys().next() {
                Err(errors::invalid_request(
                    field,
                    "role.describe takes no arguments",
                ))
            } else {
                Ok(serde_json::to_value(
                    RoleDescribe::new(
                        vec![Major {
                            version: PROVIDES.into(),
                            ops: vec![
                                ops::ROLE_DESCRIBE.into(),
                                ops::TOOL_CATALOG.into(),
                                ops::TOOL_VIEWS.into(),
                                ops::TOOL_WITHDRAW.into(),
                                ops::LATE_RESULTS.into(),
                                ops::LATE_RESULTS_ACK.into(),
                            ],
                            stability: "alpha".into(),
                        }],
                        env!("CARGO_PKG_VERSION"),
                    )
                    .with_capabilities(vec![
                        cortexkit_role_tool_provider::TOOL_VIEWS_CAPABILITY.into(),
                        CATALOG_TOOLS.into(),
                        // A computer without a browser, and every system whose
                        // computer_use isn't released yet, lacks a tool that
                        // Prefrontal asks for in the same request as the others.
                        CATALOG_TOOLS_OMIT.into(),
                        CATALOG_DIRECT.into(),
                    ]),
                )
                .expect("role description serializes"))
            }
        }
        ops::TOOL_CATALOG => catalog(arguments, || catalog_tools(planes)),
        ops::TOOL_VIEWS => views::answer(arguments),
        ops::LATE_RESULTS | ops::LATE_RESULTS_ACK => {
            let allowed = if name == ops::LATE_RESULTS {
                &["since", "limit"][..]
            } else {
                &["through"][..]
            };
            if let Some(field) = arguments
                .keys()
                .find(|field| !allowed.contains(&field.as_str()))
            {
                return send_error(
                    malformed(&format!("arguments.{field}"), "unknown_field"),
                    (ver, channel, epoch, corr),
                    writer,
                )
                .await;
            }
            let calls = Arc::clone(&planes.calls);
            if name == ops::LATE_RESULTS {
                let reads_content = cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                    facts.consumer_capabilities(),
                );
                let request = match serde_json::from_value::<LateResultsRequest>(Value::Object(
                    arguments.clone(),
                )) {
                    Ok(request) if arguments.contains_key("since") => request,
                    _ => {
                        return send_error(
                            malformed("arguments", "wrong_type"),
                            (ver, channel, epoch, corr),
                            writer,
                        )
                        .await
                    }
                };
                let reply = tokio::task::spawn_blocking(move || {
                    calls.late_results_with_proof(&principal, &request, wall_clock_ms())
                })
                .await
                .map_err(|error| ModuleError::Message(error.to_string()))?;
                match reply {
                    Ok((mut reply, overlays)) => {
                        for entry in &mut reply.entries {
                            render_late_entry(entry, reads_content)?;
                        }
                        if !overlays.is_empty() {
                            let mut page = crate::egress::LatePage::new(reply.cursor, reply.more)?;
                            let mut overlays = overlays.into_iter().peekable();
                            for (index, entry) in reply.entries.into_iter().enumerate() {
                                let body = serde_json::to_vec(&entry).map_err(ModuleError::Json)?;
                                if overlays
                                    .peek()
                                    .is_some_and(|overlay| overlay.index == index)
                                {
                                    let mut overlay = overlays.next().unwrap();
                                    render_late_entry(&mut overlay.durable, reads_content)?;
                                    let fallback = serde_json::to_vec(&overlay.durable)
                                        .map_err(ModuleError::Json)?;
                                    page.push(fallback, Some((overlay.proof, body)));
                                } else {
                                    page.push(body, None);
                                }
                            }
                            let template =
                                tool_response_frame(ver, channel, epoch, corr, json!({}))?;
                            return page.prepare(template)?.send(writer, planes).await;
                        }
                        Ok(serde_json::to_value(reply).expect("published reply serializes"))
                    }
                    Err(error) => Err(error),
                }
            } else {
                let request =
                    match serde_json::from_value::<AckRequest>(Value::Object(arguments.clone())) {
                        Ok(request) => request,
                        Err(_) => {
                            return send_error(
                                malformed("arguments.through", "wrong_type"),
                                (ver, channel, epoch, corr),
                                writer,
                            )
                            .await
                        }
                    };
                tokio::task::spawn_blocking(move || {
                    calls
                        .ack_late_results(&principal, &request, wall_clock_ms())
                        .map(|()| json!({}))
                })
                .await
                .map_err(|error| ModuleError::Message(error.to_string()))?
            }
        }
        _ => unreachable!("provider operation checked"),
    };
    match result {
        Ok(result) => {
            // A resumed browser reply stays in the bounded memory cache until
            // late_results.ack names it: the consumer may lose this response
            // and pull the same cursor again.
            send_tool_response(writer, ver, channel, epoch, corr, result).await?;
            Ok(())
        }
        Err(error) => {
            let out = Frame::build_with_version(
                ver,
                FrameType::Error,
                control_flags(),
                channel,
                epoch,
                corr,
                serde_json::to_vec(&error).map_err(ModuleError::Json)?,
            )
            .map_err(|error| ModuleError::Message(error.to_string()))?;
            send(writer, out).await
        }
    }
}

// Render only for readers that declared tool-result/v1, and leave the stored
// result unchanged for legacy pulls and keyed replays.
pub(super) fn render_late_entry(
    entry: &mut LateEntry,
    reads_content: bool,
) -> Result<(), ModuleError> {
    if reads_content {
        if let Some(result) = entry.result.take() {
            entry.result = Some(
                serde_json::from_slice(&crate::tool_result::encode(result)?)
                    .map_err(ModuleError::Json)?,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_catalog_and_call_check_follow_the_reviewed_manifest() {
        let mut context = default_computer_context();
        context.inputs.release_signing_topology_revision = Some("fixture-signing-topology".into());
        context.inputs.linux = computer::platform::LinuxReleaseInputs {
            app_identity: Some("fixture-identity".into()),
            semantic: Some("fixture-semantic".into()),
            ..Default::default()
        };
        let mut planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::new()),
            None,
            JournalPersistence::Isolated,
        );
        let mut call = json!({"name":"computer_use", "arguments":{"action":"list_apps"}});
        let mut versioned = call.clone();
        for reviewed in [true, false] {
            if !reviewed {
                context.inputs.linux.semantic = None;
            }
            planes.computer_admitted = Arc::new(
                computer_release_evidence(&context)
                    .advertised_capabilities
                    .into_iter()
                    .collect(),
            );
            let manifest = build_manifest_with_computer_plane("cerebellum", &context);
            let subc_protocol::manifest::ProviderRole::ToolProvider { tools, .. } =
                &manifest.provides[0]
            else {
                panic!("missing tool provider");
            };
            let declared = tools.iter().find(|tool| tool.name == "computer_use");
            let reply = catalog(&Map::new(), || catalog_tools(&planes)).unwrap();
            let listed = reply["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == "computer_use");
            if reviewed {
                let schema = &declared
                    .expect("semantic review admits computer_use")
                    .schema;
                let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
                assert!(actions.contains(&json!("list_apps")));
                assert!(actions.contains(&json!("read_state")));
                assert!(!actions.contains(&json!("type")));
                let listed = listed.expect("missing from tool.catalog");
                assert_eq!(&listed["input_schema"], schema);
                let tool: CatalogTool = serde_json::from_value(listed.clone()).unwrap();
                assert_eq!(tool.version, Some(ToolVersion::new(1, 0, 0)));
                let pin = tool.schema_pin();
                assert!(matches!(pin, VersionedSchemaPin::Tp2(_)));
                versioned["schema_pin"] = json!(pin.encode().unwrap());
                check_tool_call(versioned.as_object().unwrap(), &planes).unwrap();
                check_tool_call(call.as_object().unwrap(), &planes).unwrap();
                call["schema_pin"] =
                    json!(
                        SchemaPin::new("computer_use", schema_digest(schema).unwrap(), 1)
                            .encode()
                            .unwrap()
                    );
                check_tool_call(call.as_object().unwrap(), &planes).unwrap();
            } else {
                assert!(declared.is_none() && listed.is_none());
                assert!(planes.computer_admitted.is_empty());
                // The old pin cannot re-enable a tool omitted by the new build.
                let error = check_tool_call(call.as_object().unwrap(), &planes).unwrap_err();
                assert_eq!(error.code, errors::TOOL_DISABLED);
                let error = check_tool_call(versioned.as_object().unwrap(), &planes).unwrap_err();
                assert_eq!(error.code, errors::TOOL_DISABLED);
            }
        }
    }

    // SHA-256 of each approved Markdown part: main, codemode, then classify.
    const APPROVED_GUIDE_HASHES: [(&str, [&str; 3]); 2] = [
        (
            "browser.use/v1",
            [
                "cf158d6db017e41f61c03181e7ccff5374ebe4db161637470b9d1a474713604e",
                "2b99ba0d36d62bd99574f18b8e9e09de76829904b2bfa1bac0727919d31fe84d",
                "678b40e2d9f5090d02d2919925c9fbacaa5194d7a1a376bc762acf4133656b3d",
            ],
        ),
        (
            "computer.use/v1",
            [
                "aa74078e543028c14c4b5745ecb8f47c8fe3ae249709e1b19979140f13697342",
                "5df33beda63017c072c4b3fbae7c58fcea285e5f08ae3d5e59289a0015a057b9",
                "0ededd64bf00f229ea8f5814df87d10fbc0a62f7c291aae0d9e80e1c859bff68",
            ],
        ),
    ];

    #[test]
    fn catalog_ships_approved_capability_guide_parts() {
        let arguments = json!({"params":{"tools":["browser_use","computer_use"]}});
        let answer = catalog(arguments.as_object().unwrap(), || {
            definitions(
                &[crate::browser::NAVIGATE.to_owned()],
                &["computer.wait".to_owned()],
            )
        })
        .unwrap();
        let answer: CatalogAnswer = serde_json::from_value(answer).unwrap();
        check_capability_guides(&answer).unwrap();
        assert_eq!(answer.capability_guides.len(), APPROVED_GUIDE_HASHES.len());
        for (tag, hashes) in APPROVED_GUIDE_HASHES {
            let entry = &answer.capability_guides[tag];
            let [codemode, classify] = entry.sections.as_slice() else {
                panic!("{tag}: expected exactly two sections");
            };
            assert_eq!(codemode.requires, ["basal:codemode/v1"]);
            assert_eq!(classify.requires, ["basal:codemode/v1", "llm.classify/v1"]);
            let parts = [&entry.guide, &codemode.text, &classify.text];
            let bytes: usize = parts.iter().map(|part| part.len()).sum();
            assert!(bytes <= 16_384, "{tag}: {bytes} bytes exceeds 16 KiB");
            if tag == "browser.use/v1" {
                // Check the assembled guide, not just the individual files: all
                // three sections can occupy the same model context.
                assert!(bytes <= 6_300, "{tag}: {bytes} bytes exceeds 6300");
                assert!(entry
                    .guide
                    .contains("A held program call can run on approval"));
                assert!(entry.guide.contains("Never retry a decline"));
                assert!(!entry.guide.contains("call again with the same arguments"));
                assert!(codemode.text.contains("person_not_answered"));
                assert!(codemode.text.contains(r#"e.code === "not_started""#));
                assert!(codemode
                    .text
                    .contains(r#"e.detail?.consent === "approved""#));
            }
            for ((part, hash), name) in parts
                .into_iter()
                .zip(hashes)
                .zip(["main", "codemode", "classify"])
            {
                assert_eq!(manifest::sha256_hex(part.as_bytes()), hash, "{tag}/{name}");
            }
        }
    }

    #[test]
    fn catalog_tools_and_direct_match_shared_vectors() {
        use cortexkit_role_tool_provider::vectors::{CATALOG_DIRECT_JSON, CATALOG_TOOLS_JSON};

        for vectors in [CATALOG_TOOLS_JSON, CATALOG_DIRECT_JSON] {
            let vectors: Value = serde_json::from_str(vectors).unwrap();
            let schema = json!({"type":"object"});
            let tools: Vec<_> = vectors["served"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| {
                    let name = name.as_str().unwrap();
                    let mut tool =
                        CatalogTool::new(name, schema_digest(&schema).unwrap(), 1, schema.clone());
                    tool.description = Some(format!("Description for {name}"));
                    tool
                })
                .collect();

            for case in vectors["accept"]
                .as_array()
                .unwrap()
                .iter()
                .chain(vectors["omit"]["accept"].as_array().into_iter().flatten())
            {
                let arguments = json!({"params":case["params"]});
                let answer = catalog(arguments.as_object().unwrap(), || tools.clone())
                    .unwrap_or_else(|error| panic!("{}: {error:?}", case["name"]));
                let expected: Vec<_> = case["selected"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|name| {
                        tools
                            .iter()
                            .find(|tool| name.as_str() == Some(tool.name.as_str()))
                            .unwrap()
                    })
                    .collect();
                assert_eq!(answer["tools"], json!(expected), "{}", case["name"]);
                assert_eq!(
                    answer.get("omitted"),
                    case.get("omitted"),
                    "{}",
                    case["name"]
                );
            }
            for case in vectors["refuse"]
                .as_array()
                .unwrap()
                .iter()
                .chain(vectors.get("unserved"))
                .chain(vectors["omit"]["refuse"].as_array().into_iter().flatten())
            {
                let arguments = json!({"params":case["params"]});
                let error = catalog(arguments.as_object().unwrap(), || tools.clone()).unwrap_err();
                assert_eq!(json!(error.code), case["error"]["code"], "{}", case["name"]);
                assert_eq!(
                    json!(error.detail),
                    case["error"]["detail"],
                    "{}",
                    case["name"]
                );
            }
        }
    }

    #[test]
    fn an_omitted_tool_changes_neither_digest_nor_generation() {
        let served = || definitions(&[crate::browser::NAVIGATE.to_owned()], &[]);
        let answer = |params: Value, digest_only: bool| {
            let arguments = json!({"params":params,"digest_only":digest_only});
            catalog(arguments.as_object().unwrap(), served).unwrap()
        };
        let plain = json!({"tools":["browser_use","ability_use"]});
        let omitting = json!({
            "tools":["browser_use","computer_use","ability_use"],"tools_missing":"omit"
        });
        for digest_only in [false, true] {
            let mut with_omitted = answer(omitting.clone(), digest_only);
            let omitted = with_omitted.as_object_mut().unwrap().remove("omitted");
            assert_eq!(omitted, Some(json!(["computer_use"])));
            assert_eq!(with_omitted, answer(plain.clone(), digest_only));
        }
    }

    #[test]
    fn catalog_declares_each_tools_formula_derived_reply_bound() {
        let definitions = definitions(
            &[crate::browser::NAVIGATE.to_owned()],
            &["computer.wait".to_owned()],
        );
        assert_eq!(definitions.len(), 3);
        for tool in definitions {
            cortexkit_role_tool_provider::catalog::check_reply(&tool).unwrap();
            let max_ms = match tool.name.as_str() {
                "computer_use" => budgets::COMPUTER_REPLY_MAX_MS,
                "browser_use" | "ability_use" => budgets::BROWSER_REPLY_MAX_MS,
                _ => panic!("unexpected tool: {}", tool.name),
            };
            let mut serialized = serde_json::to_value(&tool).unwrap();
            assert_eq!(serialized["reply"], json!({"max_ms": max_ms}));
            let with_bound = manifest::sha256_hex(&manifest::canonical_json_bytes(&serialized));
            serialized.as_object_mut().unwrap().remove("reply");
            assert_ne!(
                with_bound,
                manifest::sha256_hex(&manifest::canonical_json_bytes(&serialized))
            );
        }
    }

    #[test]
    fn catalog_preserves_flat_definition_bytes() {
        let browser_names = browser_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        for pointer_fronting in [false, true] {
            let computer_names = cerebellum_computer::capability::ComputerCapability::ALL
                .into_iter()
                .map(|capability| capability.capability_id().to_string())
                .filter(|name| crate::computer_capability::servable(name).is_some())
                .filter(|name| pointer_fronting || name != "computer.takeover_click")
                .filter(|name| {
                    !pointer_fronting
                        || (name != "computer.takeover_click" && name != "computer.takeover_drag")
                })
                .collect::<Vec<_>>();
            let pointer_fronting = flat_tools::pointer_fronting_definition(&computer_names);
            let flat = [
                flat_tools::computer_tool(&computer_names).unwrap(),
                flat_tools::browser_tool(&browser_names).unwrap(),
            ];
            for (definition, flat) in definitions(&browser_names, &computer_names)
                .iter()
                .zip(flat)
            {
                assert_eq!(definition.name.as_bytes(), flat.name.as_bytes());
                assert_eq!(
                    definition.description.as_ref().unwrap().as_bytes(),
                    flat.description.as_ref().unwrap().as_bytes()
                );
                assert_eq!(
                    serde_json::to_vec(&definition.input_schema).unwrap(),
                    serde_json::to_vec(&flat.schema).unwrap()
                );
                // Freeze the entire model-visible definition separately from the
                // shared builder, so editing both advertisement paths cannot hide drift.
                let bytes = serde_json::to_vec(&json!({"name":definition.name,"description":definition.description,"input_schema":definition.input_schema})).unwrap();
                let frozen = match definition.name.as_str() {
                    "browser_use" => crate::flat_tools::REVIEWED_BROWSER_DEFINITION_SHA256,
                    // Windows words its input differently. The definition it
                    // serves is pinned beside those words in `flat_tools`.
                    "computer_use" if cfg!(windows) => continue,
                    "computer_use" if !pointer_fronting => {
                        "76491f4fde457660f1697f85a3eddc3df244b6008c3ed0751afb2dad8da28b11"
                    }
                    "computer_use" => {
                        "47f88551fdc964b610ed6f2d197ac454381d2df0dcae57ff343818765c906e70"
                    }
                    _ => unreachable!("only the two flat model tools are served"),
                };
                assert_eq!(
                    manifest::sha256_hex(&bytes),
                    frozen,
                    "{} model-visible bytes changed",
                    definition.name
                );

                let pin = SchemaPin::new(
                    &definition.name,
                    &definition.schema_digest,
                    definition.semantics,
                )
                .encode()
                .unwrap();
                let view =
                    views::answer(json!({"pins":[pin.clone()]}).as_object().unwrap()).unwrap();
                assert_ne!(
                    view["views"][&pin], "unknown",
                    "the frozen definition must have a published view"
                );
            }
        }
    }

    #[test]
    fn computer_catalog_carries_exact_capability_tags() {
        let names = vec!["computer.wait".to_string()];
        let tools = definitions(&[], &names);
        assert_eq!(tools.len(), 2);
        assert_eq!(
            tools[0].capabilities,
            ["computer.use/v1", "cerebellum:computer.use/v1"]
        );
    }

    #[test]
    fn ability_catalog_is_fixed_without_browser_or_computer_tools() {
        let reply = catalog(&Map::new(), || definitions(&[], &[])).unwrap();
        let tools = reply["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        let tool = &tools[0];
        assert_eq!(tool["name"], "ability_use");
        assert_eq!(tool["capabilities"], json!(["ability.use/v1"]));
        assert_eq!(tool["emits_events"], false);
        assert_eq!(tool["modes"], json!(["classic", "codemode", "flow"]));
        assert_eq!(tool["description"], "Run an operation of an ability the person turned on for you. Each ability does a multi-step job in one call. Name the ability, the action and its input.");
        assert_eq!(
            tool["input_schema"],
            json!({"type":"object", "properties":{
            "ability":{"type":"string"}, "action":{"type":"string"}, "input":{"type":"object"}},
            "required":["ability", "action", "input"], "additionalProperties":false})
        );
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use cortexkit_role_tool_provider::call::ToolMajorPin;
    use std::collections::BTreeSet;

    const OTHER_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SENTINEL: &str = "reject-without-echoing-this-argument";

    fn major_pin(name: &str, digest: &str, major: u64) -> String {
        ToolMajorPin::new(name, digest, major).encode().unwrap()
    }

    fn call(name: &str, pin: Option<&str>, arguments: Option<&Value>) -> Map<String, Value> {
        let mut call = Map::from_iter([("name".to_owned(), json!(name))]);
        if let Some(pin) = pin {
            call.insert("schema_pin".to_owned(), json!(pin));
        }
        if let Some(arguments) = arguments {
            call.insert("arguments".to_owned(), arguments.clone());
        }
        call
    }

    fn planes(browser_enabled: bool) -> Planes {
        let health = Arc::new(HealthState::new());
        if browser_enabled {
            Planes::new(health).with_synthetic_browser_dispatch()
        } else {
            Planes::with_browser_config_journaling(health, None, JournalPersistence::Isolated)
        }
    }

    fn assert_error(error: &ErrorBody, code: &str, detail: Value) {
        assert_eq!(error.code, code);
        assert_eq!(error.detail.as_ref(), Some(&detail));
        assert!(!serde_json::to_string(error).unwrap().contains(SENTINEL));
    }

    fn assert_argument_error(error: &ErrorBody, field: &str, reason_code: &str) {
        assert_error(
            error,
            errors::INVALID_REQUEST,
            json!({"field":field,"reason_code":reason_code}),
        );
    }

    #[test]
    fn pinned_browser_status_checks_reuse_definitions() {
        let planes = planes(true);
        if !planes.browser_admitted() {
            // This build cannot issue the catalog pin used by the status call.
            return;
        }
        let tools = catalog_tools(&planes);
        let browser = tools
            .iter()
            .find(|tool| tool.name == flat_tools::BROWSER_USE)
            .unwrap();
        let pin = legacy_pin(browser).encode().unwrap();
        let versioned = browser.schema_pin().encode().unwrap();
        let arguments = json!({"action":"status"});
        let legacy_request = call(&browser.name, Some(&pin), Some(&arguments));
        let versioned_request = call(&browser.name, Some(&versioned), Some(&arguments));
        let checks = |request: &Map<_, _>| {
            // The keyed status call checks mode at ingress and in keyed dispatch,
            // then checks the pin before opening the record and at admission.
            check_call_mode(&browser.name, &CallMode::Classic, &planes).unwrap();
            check_call_mode(&browser.name, &CallMode::Classic, &planes).unwrap();
            check_tool_call(request, &planes).unwrap();
            check_tool_call(request, &planes).unwrap();
        };

        const CALLS: usize = 256;
        DEFINITION_BUILDS.set(0);
        let start = std::time::Instant::now();
        for _ in 0..CALLS {
            checks(&legacy_request);
        }
        let elapsed = start.elapsed();
        let builds = DEFINITION_BUILDS.get();
        eprintln!("{CALLS} legacy-pinned browser status check sequences: {elapsed:?}, {builds} definition builds");
        assert_eq!(builds, 0, "legacy-pinned checks rebuilt definitions");

        for _ in 0..CALLS {
            checks(&versioned_request);
        }
        assert_eq!(DEFINITION_BUILDS.get(), 0, "tp2 checks rebuilt definitions");
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn computer_slot_reuses_equal_admitted_sets() {
        let slot = Mutex::new(None);
        let admitted = Arc::new(BTreeSet::from(["computer.wait".to_owned()]));
        let equal = Arc::new(admitted.as_ref().clone());
        let first = computer_definition_in(&slot, &admitted).unwrap();
        assert!(!Arc::ptr_eq(&admitted, &equal));
        for key in [&admitted, &equal] {
            let again = computer_definition_in(&slot, key).unwrap();
            assert!(Arc::ptr_eq(&first, &again));
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn computer_catalog_and_pins_follow_same_size_edits_to_admission() {
        let name = flat_tools::COMPUTER_USE;
        let mut edited = planes(false);
        edited.computer_admitted = Arc::new(BTreeSet::from(["computer.list_apps".to_owned()]));
        let catalog_pin = |planes: &Planes, action: &str| {
            let tools = catalog_tools(planes);
            assert_eq!(tools.len(), 2 + usize::from(cfg!(mail_source_reviewed)));
            assert_eq!(tools[0].name, name);
            assert_eq!(tools[1].name, flat_tools::ABILITY_USE);
            assert_eq!(
                tools[0].input_schema["properties"]["action"]["enum"],
                json!([action])
            );
            tools[0].schema_pin().encode().unwrap()
        };

        let original_pin = catalog_pin(&edited, "list_apps");
        let old_request = call(
            name,
            Some(&original_pin),
            Some(&json!({"action":"list_apps"})),
        );
        check_tool_call(&old_request, &edited).unwrap();

        // Edit the already-used admission through the same Planes instance.
        // The set keeps its cardinality but no longer admits the old action.
        let admitted = Arc::make_mut(&mut edited.computer_admitted);
        assert!(admitted.remove("computer.list_apps"));
        assert!(admitted.insert("computer.wait".to_owned()));
        let error = check_tool_call(&old_request, &edited).unwrap_err();
        assert_argument_error(&error, "arguments.action", "unsupported_value");
        let new_pin = catalog_pin(&edited, "wait");
        assert_ne!(original_pin, new_pin);
        let wait_request = call(
            name,
            Some(&new_pin),
            Some(&json!({"action":"wait","timeout_ms":100})),
        );
        check_tool_call(&wait_request, &edited).unwrap();

        let mut original = planes(false);
        original.computer_admitted = Arc::new(BTreeSet::from(["computer.list_apps".to_owned()]));
        assert_eq!(catalog_pin(&original, "list_apps"), original_pin);
        check_tool_call(&old_request, &original).unwrap();
        assert_eq!(catalog_pin(&edited, "wait"), new_pin);
        check_tool_call(&wait_request, &edited).unwrap();

        Arc::make_mut(&mut edited.computer_admitted).clear();
        let error = check_tool_call(&wait_request, &edited).unwrap_err();
        assert_error(&error, errors::TOOL_DISABLED, json!({"tool":name}));
        assert!(catalog_tools(&edited).iter().all(|tool| tool.name != name));
    }

    #[test]
    fn pin_shape_and_name_precede_tool_availability_and_major() {
        let mut planes = planes(false);
        // Whatever the keys of this build serve.
        planes.computer_admitted = Arc::default();
        let invalid = json!({"action":SENTINEL});
        for pin in [
            json!("tp2:browser_use:bad-digest:1"),
            json!(major_pin("computer_use", OTHER_DIGEST, 2)),
            json!(SchemaPin::new("computer_use", OTHER_DIGEST, 1)
                .encode()
                .unwrap()),
            json!(42),
        ] {
            let mut request = call("browser_use", None, Some(&invalid));
            request.insert("schema_pin".to_owned(), pin);
            let error = check_tool_call(&request, &planes).unwrap_err();
            assert_eq!(error.code, errors::INVALID_REQUEST);
            assert_eq!(error.detail.unwrap()["field"], "schema_pin");
        }
        for (name, code) in [
            ("browser_use", errors::TOOL_DISABLED),
            ("computer_use", errors::TOOL_DISABLED),
            ("absent_tool", errors::UNKNOWN_TOOL),
        ] {
            // A well-formed pin cannot turn an unserved tool into a served one.
            let pin = major_pin(name, OTHER_DIGEST, 2);
            let error =
                check_tool_call(&call(name, Some(&pin), Some(&invalid)), &planes).unwrap_err();
            assert_error(&error, code, json!({"tool":name}));
        }
    }

    #[test]
    fn ability_keeps_legacy_refusals_and_accepts_compatible_versioned_input() {
        let planes = planes(false);
        let tool = definitions(&[], &[]).pop().unwrap();
        let exact_legacy = legacy_pin(&tool).encode().unwrap();
        assert_eq!(
            exact_legacy,
            "tp1:ability_use:e6a408382d79f8b1bba8b6afeb45bb4682a90d31df31a21d1daf26b7d3555220:1"
        );
        let name = &tool.name;
        let invalid = json!({"ability":"a","action":"b","input":SENTINEL});
        for (digest, code, expected, current) in [
            (
                OTHER_DIGEST,
                errors::TOOL_SCHEMA_CHANGED,
                json!(OTHER_DIGEST),
                json!(tool.schema_digest),
            ),
            (
                &tool.schema_digest,
                errors::TOOL_SEMANTICS_CHANGED,
                json!(2),
                json!(1),
            ),
        ] {
            let pin = SchemaPin::new(name, digest, 2).encode().unwrap();
            let error =
                check_tool_call(&call(name, Some(&pin), Some(&invalid)), &planes).unwrap_err();
            assert_error(
                &error,
                code,
                json!({"tool":name,"expected":expected,"current":current}),
            );
        }

        let current = major_pin(name, &tool.schema_digest, 1);
        for pin in [None, Some(exact_legacy.as_str()), Some(current.as_str())] {
            check_tool_call(&call(name, pin, Some(&invalid)), &planes).unwrap();
        }

        let compatible = major_pin(name, OTHER_DIGEST, 1);
        let valid = json!({"ability":"a","action":"b","input":{"any":[null, true, {"depth":1}]}});
        check_tool_call(&call(name, Some(&compatible), Some(&valid)), &planes).unwrap();
        let error =
            check_tool_call(&call(name, Some(&compatible), Some(&invalid)), &planes).unwrap_err();
        assert_argument_error(&error, "arguments.input", "wrong_type");

        let incompatible = major_pin(name, OTHER_DIGEST, 2);
        let error =
            check_tool_call(&call(name, Some(&incompatible), Some(&invalid)), &planes).unwrap_err();
        assert_error(
            &error,
            errors::TOOL_MAJOR_CHANGED,
            json!({"tool":name,"expected":incompatible,"current":current}),
        );
    }

    fn browser_names() -> Vec<String> {
        browser_tools().into_iter().map(|tool| tool.name).collect()
    }

    fn computer_names(click: bool, drag: bool) -> Vec<String> {
        cerebellum_computer::capability::ComputerCapability::ALL
            .into_iter()
            .map(|capability| capability.capability_id().to_owned())
            .filter(|name| crate::computer_capability::servable(name).is_some())
            .filter(|name| click || name != "computer.takeover_click")
            .filter(|name| drag || name != "computer.takeover_drag")
            .collect()
    }

    #[test]
    fn live_admission_and_current_computer_schema_do_not_depend_on_warm_up() {
        let enabled = planes(true);
        let disabled = planes(false);
        let name = "browser_use";
        let compatible = major_pin(name, OTHER_DIGEST, 1);
        let bad_browser = call(name, Some(&compatible), Some(&json!({"action":SENTINEL})));
        let cold_enabled = check_tool_call(&bad_browser, &enabled).unwrap_err();
        let cold_disabled = check_tool_call(&bad_browser, &disabled).unwrap_err();
        assert_argument_error(&cold_enabled, "arguments.action", "unsupported_value");
        assert_error(&cold_disabled, errors::TOOL_DISABLED, json!({"tool":name}));
        assert!(catalog_tools(&disabled)
            .iter()
            .all(|tool| tool.name != name));
        assert_eq!(
            catalog_tools(&enabled).iter().any(|tool| tool.name == name),
            enabled.browser_admitted(),
            "synthetic dispatch does not change catalog admission"
        );

        let name = "computer_use";
        let compatible = VersionedSchemaPin::Tp2(ToolMajorPin::new(name, OTHER_DIGEST, 1));
        let incompatible = VersionedSchemaPin::Tp2(ToolMajorPin::new(name, OTHER_DIGEST, 2));
        let click_args = json!({"action":"takeover_click"});
        let shared = json!({"action":"wait","timeout_ms":100});
        let invalid = json!({"action":42});
        let cold_tool = definitions(&[], &computer_names(false, true)).remove(0);
        let cold_major = check_admitted_pin(&cold_tool, &incompatible, Some(&invalid)).unwrap_err();
        let cold_click =
            check_admitted_pin(&cold_tool, &compatible, Some(&click_args)).unwrap_err();

        // Use the common definitions on Linux, where no desktop is admitted.
        for (click, drag) in [(false, true), (true, true), (false, false), (false, true)] {
            let tool = definitions(&[], &computer_names(click, drag)).remove(0);
            assert_eq!(tool.name, name);
            let current = major_pin(name, &tool.schema_digest, 1);
            let error = check_admitted_pin(&tool, &incompatible, Some(&invalid)).unwrap_err();
            assert_error(
                &error,
                errors::TOOL_MAJOR_CHANGED,
                json!({"tool":name,"expected":incompatible.encode().unwrap(),"current":current}),
            );
            if !click && drag {
                assert_error(&error, &cold_major.code, cold_major.detail.clone().unwrap());
            } else {
                assert_ne!(error.detail, cold_major.detail);
            }
            check_admitted_pin(&tool, &compatible, Some(&shared)).unwrap();
            let error = check_admitted_pin(&tool, &compatible, Some(&invalid)).unwrap_err();
            assert_argument_error(&error, "arguments.action", "wrong_type");
            for (allowed, arguments) in [
                (click, click_args.clone()),
                (drag, json!({"action":"takeover_drag"})),
            ] {
                let result = check_admitted_pin(&tool, &compatible, Some(&arguments));
                if allowed {
                    result.unwrap();
                } else {
                    assert_argument_error(
                        &result.unwrap_err(),
                        "arguments.action",
                        "unsupported_value",
                    );
                }
            }
            let error = check_tool_call(&bad_browser, &disabled).unwrap_err();
            assert_error(
                &error,
                &cold_disabled.code,
                cold_disabled.detail.clone().unwrap(),
            );
            let error = check_tool_call(&bad_browser, &enabled).unwrap_err();
            assert_error(
                &error,
                &cold_enabled.code,
                cold_enabled.detail.clone().unwrap(),
            );
        }
        let error = check_admitted_pin(&cold_tool, &compatible, Some(&click_args)).unwrap_err();
        assert_error(&error, &cold_click.code, cold_click.detail.unwrap());
    }

    #[test]
    fn browser_precheck_reports_exact_path_and_reason_only_for_a_different_digest() {
        let planes = planes(true);
        let name = "browser_use";
        let tool = definitions(&browser_names(), &[]).remove(0);
        let compatible = major_pin(name, OTHER_DIGEST, 1);
        let current = major_pin(name, &tool.schema_digest, 1);
        let legacy = legacy_pin(&tool).encode().unwrap();
        let invalid = json!({"action":SENTINEL});
        for pin in [None, Some(current.as_str()), Some(legacy.as_str())] {
            check_tool_call(&call(name, pin, Some(&invalid)), &planes).unwrap();
        }
        let valid = json!({
            "action":"snapshot", "role_filter":["button"], "wait_for_ms":1,
            "point":{"x":0,"y":1}, "clear_first":false
        });
        check_tool_call(&call(name, Some(&compatible), Some(&valid)), &planes).unwrap();

        let arguments = [
            (None, "arguments.action", "missing_field"),
            (Some(json!(SENTINEL)), "arguments", "wrong_type"),
            (
                Some(json!({"aaa":SENTINEL})),
                "arguments.action",
                "missing_field",
            ),
            (
                Some(json!({"zzz":SENTINEL,"action":"status","aaa":SENTINEL})),
                "arguments.aaa",
                "unknown_field",
            ),
            (Some(invalid), "arguments.action", "unsupported_value"),
            (
                Some(json!({"action":"status","point":{"y":false,"x":0.5}})),
                "arguments.point.x",
                "wrong_type",
            ),
            (
                Some(json!({"action":"status","point":{"aaa":SENTINEL}})),
                "arguments.point.x",
                "missing_field",
            ),
            (
                Some(json!({"action":"status","tab":""})),
                "arguments.tab",
                "out_of_range",
            ),
            (
                Some(json!({"action":"status","role_filter":["a".repeat(129)]})),
                "arguments.role_filter.0",
                "out_of_range",
            ),
            (
                Some(json!({"action":"status","severity_tier":0})),
                "arguments.severity_tier",
                "out_of_range",
            ),
            (
                Some(json!({"action":"status","severity_tier":5})),
                "arguments.severity_tier",
                "out_of_range",
            ),
            (
                Some(json!({"action":"status","origins":[]})),
                "arguments.origins",
                "out_of_range",
            ),
            (
                Some(json!({"action":"status","origins":vec![false; 257]})),
                "arguments.origins",
                "out_of_range",
            ),
            (
                Some(
                    json!({"action":"status","hazards":["credential_form_submit","credential_form_submit",SENTINEL]}),
                ),
                "arguments.hazards.2",
                "unsupported_value",
            ),
        ];
        for (arguments, field, reason) in arguments {
            let error =
                check_tool_call(&call(name, Some(&compatible), arguments.as_ref()), &planes)
                    .unwrap_err();
            assert_argument_error(&error, field, reason);
        }

        let duplicate = json!({"action":"status","hazards":["credential_form_submit","credential_form_submit"]});
        assert!(argument_check::matches_schema(
            &duplicate,
            &tool.input_schema
        ));
        let error =
            check_tool_call(&call(name, Some(&compatible), Some(&duplicate)), &planes).unwrap_err();
        assert_argument_error(&error, "arguments.hazards.1", "unsupported_value");
    }

    #[test]
    fn union_precheck_reports_the_first_type_matching_branch_failure() {
        let schema = json!({"type":"object","properties":{"target":{"oneOf":[
            {"type":"boolean"},
            {"anyOf":[
                {"type":"string","enum":["first"]},
                {"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}
            ]},
            {"type":"string","maxLength":8}
        ]}}});
        let tool = CatalogTool::new("example", schema_digest(&schema).unwrap(), 1, schema)
            .with_version(INITIAL_TOOL_VERSION);
        let pin = VersionedSchemaPin::Tp2(ToolMajorPin::new(&tool.name, OTHER_DIGEST, 1));
        for value in [json!(false), json!("second"), json!({"id":1})] {
            let arguments = json!({"target":value});
            check_admitted_pin(&tool, &pin, Some(&arguments)).unwrap();
            assert!(argument_check::matches_schema(
                &arguments,
                &tool.input_schema
            ));
        }
        for (value, field, reason) in [
            (json!(SENTINEL), "arguments.target", "unsupported_value"),
            (json!(42), "arguments.target", "wrong_type"),
            (json!({"id":SENTINEL}), "arguments.target.id", "wrong_type"),
        ] {
            let error =
                check_admitted_pin(&tool, &pin, Some(&json!({"target":value}))).unwrap_err();
            assert_argument_error(&error, field, reason);
        }
    }

    // Unlike the matcher, this rejects schema shapes rather than just values.
    // A new validation keyword must not silently become an ignored annotation.
    fn assert_supported_schema(schema: &Value) -> BTreeSet<&str> {
        let object = schema.as_object().unwrap();
        for union in ["anyOf", "oneOf"] {
            if let Some(branches) = object.get(union) {
                assert_eq!(object.len(), 1, "union has sibling rules: {schema}");
                let branches = branches.as_array().unwrap();
                assert!(!branches.is_empty(), "empty union: {schema}");
                let mut types = BTreeSet::new();
                for branch in branches {
                    for kind in assert_supported_schema(branch) {
                        assert!(
                            types.insert(kind) || union == "anyOf",
                            "overlapping oneOf types: {schema}"
                        );
                    }
                }
                return types;
            }
        }

        let kind = schema["type"].as_str().unwrap();
        let rules: &[&str] = match kind {
            "string" => &["minLength", "maxLength"],
            "integer" | "number" => &["minimum", "maximum"],
            "array" => &["items", "minItems", "maxItems", "uniqueItems"],
            "object" => &["properties", "required", "additionalProperties"],
            "boolean" | "null" => &[],
            _ => panic!("unsupported schema type: {schema}"),
        };
        for (key, value) in object {
            assert!(
                matches!(key.as_str(), "type" | "enum" | "default")
                    || rules.contains(&key.as_str()),
                "unsupported schema rule {key}: {schema}"
            );
            match key.as_str() {
                "enum" => assert!(!value.as_array().unwrap().is_empty()),
                "minLength" | "maxLength" | "minItems" | "maxItems" => assert!(value.is_u64()),
                "minimum" | "maximum" => assert!(value.is_number()),
                "uniqueItems" | "additionalProperties" => assert!(value.is_boolean()),
                "properties" => {
                    for property in value.as_object().unwrap().values() {
                        assert_supported_schema(property);
                    }
                }
                "required" => {
                    for member in value.as_array().unwrap() {
                        assert!(schema["properties"].get(member.as_str().unwrap()).is_some());
                    }
                }
                _ => {}
            }
        }
        if kind == "array" {
            assert_supported_schema(&schema["items"]);
        }
        if kind == "number" {
            BTreeSet::from(["number", "integer"])
        } else {
            BTreeSet::from([kind])
        }
    }

    #[test]
    fn current_flat_declarations_stay_within_the_supported_schema_grammar() {
        use cortexkit_role_tool_provider::catalog::structural_schema;

        let browser = browser_names();
        for (click, drag) in [(false, true), (true, true), (false, false)] {
            let tools = definitions(&browser, &computer_names(click, drag));
            assert_eq!(tools.len(), 3);
            for tool in tools {
                let schema = structural_schema(&tool.input_schema);
                assert_eq!(schema["type"], "object", "{} root", tool.name);
                assert_supported_schema(&schema);
            }
        }
    }
}
