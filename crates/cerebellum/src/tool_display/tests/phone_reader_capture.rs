use super::*;
use crate::event_publish::{
    tests::{settle, Fake},
    Kind,
};
use crate::journal::call_records::{Begin, ConsentEnding, ScopeIdentity};
use cortexkit_role_tool_provider::{
    call::{SchemaPin, ToolMajorPin, VersionedSchemaPin},
    views::{ViewEntry, ViewsReply, ViewsRequest},
};
use std::path::{Path, PathBuf};

const PRIMARY_VIEW_LABEL: &str = "catalog-91c70fc8_template-revision-13";

fn served_pin(tool_name: &str) -> String {
    let tool = match tool_name {
        "browser_use" => {
            let names = tool_provider::browser_tools()
                .into_iter()
                .map(|tool| tool.name)
                .collect::<Vec<_>>();
            flat_tools::browser_tool(&names).unwrap()
        }
        "computer_use" => {
            let names = cerebellum_computer::capability::ComputerCapability::ALL
                .into_iter()
                .map(|capability| capability.capability_id().to_string())
                .filter(|name| crate::computer_capability::servable(name).is_some())
                .filter(|name| {
                    name != "computer.takeover_click" && name != "computer.takeover_drag"
                })
                .collect::<Vec<_>>();
            flat_tools::computer_tool(&names).unwrap()
        }
        _ => panic!("no display capture for {tool_name}"),
    };
    let digest = cortexkit_role_tool_provider::catalog::schema_digest(&tool.schema).unwrap();
    SchemaPin::new(tool.name, digest, 1).encode().unwrap()
}

fn capture_path(output: &Path, prefix: &str, suffix: &str) -> PathBuf {
    output.join(format!(
        "display_primary_{prefix}_{PRIMARY_VIEW_LABEL}_{suffix}.json"
    ))
}

fn provider_views() -> Vec<(VersionedSchemaPin, Vec<u8>)> {
    tool_provider::view_replies()
        .into_iter()
        .map(|(pin, bytes)| {
            let reply: ViewsReply = serde_json::from_slice(&bytes).unwrap();
            reply
                .validate_for(&ViewsRequest::new(vec![pin.clone()]))
                .unwrap();
            let ViewEntry::Manifest(view) = &reply.views[&pin] else {
                panic!("no view for {pin}");
            };
            let catalog = view.template["row"]["catalog"]["digest"]
                .as_str()
                .unwrap()
                .strip_prefix("sha256:")
                .unwrap();
            assert_eq!(
                view.template["page"]["catalog"]["digest"],
                format!("sha256:{catalog}")
            );
            assert_eq!(
                format!(
                    "catalog-{}_template-revision-{}",
                    &catalog[..8],
                    view.template_revision
                ),
                PRIMARY_VIEW_LABEL
            );
            (VersionedSchemaPin::parse(&pin).unwrap(), bytes)
        })
        .collect()
}

#[test]
fn phone_reader_capture_labels_match_served_views() {
    let pins: Vec<_> = provider_views()
        .into_iter()
        .map(|(pin, _)| pin.encode().unwrap())
        .collect();
    for tool in ["browser_use", "computer_use"] {
        let legacy = served_pin(tool);
        let digest = SchemaPin::parse(&legacy).unwrap().schema_digest;
        let versioned = ToolMajorPin::new(tool, digest, 1).encode().unwrap();
        for pin in [legacy, versioned] {
            assert!(pins.contains(&pin), "missing view for {pin}");
        }
    }
}

/// Capture the exact single-pin responses. Both sample labels now refer to
/// the same publication: the phone reader's primary views are the served views.
#[test]
#[ignore = "generator: explicit phone-reader sample generator"]
fn export_phone_reader_provider_views() {
    let output = std::env::var_os("CK_PHONE_READER_VIEW_OUTPUT")
        .map(PathBuf::from)
        .expect("set CK_PHONE_READER_VIEW_OUTPUT to an empty capture directory");
    std::fs::create_dir_all(&output).unwrap();
    for (pin, bytes) in provider_views() {
        // The existing sample filenames record a legacy pin's semantics revision.
        let VersionedSchemaPin::Tp1(pin) = pin else {
            continue;
        };
        for label in ["primary", "currently-served"] {
            let filename = format!(
                "tool-views_{label}_{PRIMARY_VIEW_LABEL}_{}_{}_semantics-{}.json",
                pin.tool, pin.schema_digest, pin.semantics
            );
            std::fs::write(output.join(filename), &bytes).unwrap();
        }
    }
}

fn contains(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

/// Register a synthetic call for display recording and deliver its final tool
/// reply through the real writer. Refused calls then record a synthetic consent
/// denial. Save the exact request, bus notice, stored value, display.read request
/// and response body rather than reconstructing them.
async fn capture_call(
    output: &Path,
    tool: &str,
    scenario: &str,
    arguments: Value,
    mut reply: Value,
    private_sentinels: &[&str],
) {
    let prefix = format!("{tool}_{scenario}");
    let pin = served_pin(tool);
    let local_key = format!("pf:synthetic-{tool}-{scenario}");
    let runner_key = format!("synthetic-runner:{tool}-{scenario}");
    let call = json!({
        "name":tool,
        "call_key":local_key.clone(),
        "schema_pin":pin.clone(),
        "origin":{
            "carrier":{"kind":"reserved","module_id":"synthetic-runner"},
            "call_key":runner_key,
            "schema_pin":pin,
        },
        "arguments":arguments,
    });
    let call_bytes = serde_json::to_vec(&call).unwrap();
    assert!(matches!(scenario, "finished" | "refused"));
    let ask = format!("synthetic-ask-{tool}-{scenario}");
    if scenario == "refused" {
        reply["ask_id"] = json!(ask.clone());
    }
    let reply_bytes = serde_json::to_vec(&reply).unwrap();
    for sentinel in private_sentinels {
        assert!(
            sentinel.starts_with("SYNTHETIC_PRIVATE_"),
            "capture markers must identify synthetic content"
        );
        assert!(
            contains(&call_bytes, sentinel) || contains(&reply_bytes, sentinel),
            "positive scanner control missing {sentinel}"
        );
    }
    std::fs::write(capture_path(output, &prefix, "call"), &call_bytes).unwrap();

    let planes = planes();
    let bus = Arc::new(Fake::default());
    planes.routes.display.events.connect(Arc::new(bus.clone()));
    planes
        .routes
        .display
        .connect(CatalogDouble::new(&["synthetic-reader"]));
    let facts = install(&planes);
    let timing = planes.routes.display.arm(&frame(call), &facts).unwrap();
    let principal = journal::call_records::principal_label(facts.principal.as_ref());
    if scenario == "refused" {
        let Begin::Execute(_) = planes.calls.begin_scoped(
            &principal,
            &local_key,
            "synthetic-display-capture",
            Some(ScopeIdentity {
                owner: "reserved:synthetic-owner".into(),
                reference: "synthetic-scope".into(),
                scope_epoch: 1,
            }),
            1,
        ) else {
            panic!("synthetic call was not admitted");
        };
        planes
            .calls
            .hold_consent(&principal, &local_key, &ask, 2)
            .unwrap();
    }

    let duration = if scenario == "finished" { 1250 } else { 20 };
    ACTIVE
        .scope(Some(timing), async {
            started();
            tokio::time::advance(Duration::from_millis(duration)).await;
            deliver(&planes, reply).await;
        })
        .await;
    if scenario == "refused" {
        tokio::time::advance(Duration::from_millis(480)).await;
        planes
            .calls
            .finish_consent(&ask, ConsentEnding::Denied, 3)
            .unwrap();
    }
    settle().await;

    let writes = planes.routes.display.recorded().clone();
    let announcements = bus
        .writes
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.kind == Kind::DisplayRecordReady)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(writes.len(), announcements.len());
    assert_eq!(writes.len(), if scenario == "refused" { 2 } else { 1 });

    for (write, announcement) in writes.iter().zip(&announcements) {
        assert_eq!(announcement.kind, Kind::DisplayRecordReady);
        let pointer: Value = serde_json::from_slice(&announcement.bytes).unwrap();
        assert_eq!(pointer["record_id"], announcement.id);
        let read_request = json!({
            "name":cortexkit_role_tool_display::DISPLAY_READ,
            "arguments":pointer,
        });
        let stored = planes
            .routes
            .display
            .events
            .display_read(&announcement.id)
            .await
            .unwrap()
            .expect("announced display value is readable");
        assert_eq!(stored, serde_json::to_vec(write).unwrap());
        let response = read_request_body(
            &planes,
            Principal::Reserved {
                module_id: "synthetic-reader".into(),
            },
            read_request.clone(),
        )
        .await;
        assert_eq!(response.header.ty, FrameType::Response);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            serde_json::from_slice::<Value>(&stored).unwrap()
        );
        for sentinel in private_sentinels {
            for bytes in [
                &response.body,
                &stored,
                &announcement.bytes,
                &serde_json::to_vec(&read_request).unwrap(),
            ] {
                assert!(
                    !contains(bytes, sentinel),
                    "private content leaked into display transport: {sentinel}"
                );
            }
        }
        let kind = match write.kind {
            DisplayKind::Record => "record",
            DisplayKind::Completion => "completion",
            _ => panic!("cerebellum produced an unexpected detail write"),
        };
        std::fs::write(
            capture_path(output, &prefix, &format!("{kind}.stored-display-write")),
            &stored,
        )
        .unwrap();
        std::fs::write(
            capture_path(output, &prefix, &format!("{kind}.display-read-response")),
            &response.body,
        )
        .unwrap();
        std::fs::write(
            capture_path(output, &prefix, &format!("{kind}.display-record-ready")),
            &announcement.bytes,
        )
        .unwrap();
        std::fs::write(
            capture_path(output, &prefix, &format!("{kind}.display-read-request")),
            serde_json::to_vec(&read_request).unwrap(),
        )
        .unwrap();
    }
    assert_eq!(writes[0].kind, DisplayKind::Record);
    if scenario == "finished" {
        assert_eq!(writes[0].body["outcome"], "success");
        assert_eq!(writes[0].body["durationMs"], 1250);
        assert_eq!(writes[0].body["queuedMs"], 0);
    } else {
        assert_eq!(writes[0].body["outcome"], "held");
        assert_eq!(writes[0].body["reason"], "consent");
        assert_eq!(writes[1].kind, DisplayKind::Completion);
        assert_eq!(writes[1].body["outcome"], "error");
        assert_eq!(writes[1].body["reason"], "consent_declined");
    }
}

/// Generate four deterministic call captures with only reserved `.test` sites,
/// example app IDs and explicitly synthetic private-content sentinels.
#[tokio::test(start_paused = true)]
#[ignore = "generator: explicit phone-reader sample generator"]
async fn export_phone_reader_provider_calls() {
    let output = std::env::var_os("CK_PHONE_READER_VIEW_OUTPUT")
        .map(PathBuf::from)
        .expect("set CK_PHONE_READER_VIEW_OUTPUT to an empty capture directory");
    std::fs::create_dir_all(&output).unwrap();

    capture_call(
        &output,
        "browser_use",
        "finished",
        json!({
            "action":"navigate",
            "url":"https://SYNTHETIC_PRIVATE_USER:SYNTHETIC_PRIVATE_PASSWORD@finished.example.test:8443/SYNTHETIC_PRIVATE_PATH?SYNTHETIC_PRIVATE_QUERY=SYNTHETIC_PRIVATE_VALUE#SYNTHETIC_PRIVATE_FRAGMENT",
            "intent":"SYNTHETIC_PRIVATE_INTENT",
        }),
        json!({
            "outcome":"completed",
            "url":"https://finished.example.test:8443/SYNTHETIC_PRIVATE_PATH",
            "page_text":"SYNTHETIC_PRIVATE_PAGE_TEXT",
        }),
        &[
            "SYNTHETIC_PRIVATE_USER",
            "SYNTHETIC_PRIVATE_PASSWORD",
            "SYNTHETIC_PRIVATE_PATH",
            "SYNTHETIC_PRIVATE_QUERY",
            "SYNTHETIC_PRIVATE_VALUE",
            "SYNTHETIC_PRIVATE_FRAGMENT",
            "SYNTHETIC_PRIVATE_INTENT",
            "SYNTHETIC_PRIVATE_PAGE_TEXT",
        ],
    )
    .await;
    capture_call(
        &output,
        "browser_use",
        "refused",
        json!({
            "action":"navigate",
            "url":"https://refused.example.test/SYNTHETIC_PRIVATE_REFUSED_PATH",
            "intent":"SYNTHETIC_PRIVATE_REFUSED_INTENT",
        }),
        json!({
            "outcome":"consent_pending",
            "page_text":"SYNTHETIC_PRIVATE_REFUSED_PAGE_TEXT",
        }),
        &[
            "SYNTHETIC_PRIVATE_REFUSED_PATH",
            "SYNTHETIC_PRIVATE_REFUSED_INTENT",
            "SYNTHETIC_PRIVATE_REFUSED_PAGE_TEXT",
        ],
    )
    .await;
    capture_call(
        &output,
        "computer_use",
        "finished",
        json!({
            "action":"write_text",
            "app":"com.example.syntheticnotes",
            "element_id":"SYNTHETIC_PRIVATE_ELEMENT_ID",
            "text":"SYNTHETIC_PRIVATE_TYPED_TEXT",
            "write_mode":"replace_value",
        }),
        json!({
            "outcome":"completed",
            "posts_returned":1,
            "screen_text":"SYNTHETIC_PRIVATE_SCREEN_TEXT",
        }),
        &[
            "SYNTHETIC_PRIVATE_ELEMENT_ID",
            "SYNTHETIC_PRIVATE_TYPED_TEXT",
            "SYNTHETIC_PRIVATE_SCREEN_TEXT",
        ],
    )
    .await;
    capture_call(
        &output,
        "computer_use",
        "refused",
        json!({
            "action":"press_element",
            "app":"com.example.syntheticnotes",
            "element_id":"SYNTHETIC_PRIVATE_REFUSED_ELEMENT_ID",
        }),
        json!({
            "outcome":"consent_pending",
            "screen_text":"SYNTHETIC_PRIVATE_REFUSED_SCREEN_TEXT",
        }),
        &[
            "SYNTHETIC_PRIVATE_REFUSED_ELEMENT_ID",
            "SYNTHETIC_PRIVATE_REFUSED_SCREEN_TEXT",
        ],
    )
    .await;
}
