//! Byte goldens for `private_content.query`: the request Broca sends and the
//! reply cerebellum returns, captured at the production `handle_frame` entry
//! point rather than assembled from an expected JSON object.
//!
//! The marked case seeds its mark the way production does: an owned-browser
//! snapshot of a page read while the profile holds login evidence, which the
//! reply path records as `signed_in_site`. No screen text, image, or login
//! secret leaves the fixture: only the query request and its answer are
//! pinned.

#![cfg_attr(
    all(windows, not(windows_agent_browser_reviewed)),
    allow(
        dead_code,
        unused_imports,
        reason = "recording the browser mark on the wire needs the Windows release key"
    )
)]

use std::collections::HashMap;
use std::sync::Arc;

use cerebellum::browser::navigation::BrowserSnapshotObservation;
use cerebellum::browser_config::BrowserConfig;
use cerebellum::browser_session::*;
use cerebellum::handle_tool_request_for_test_with_planes;
use cerebellum::snapshot_store::{AxRecord, CommittedDocument, SnapshotKind};
use cerebellum::{handle_frame_for_test, handle_tool_request_for_test_with_existing_planes};
use cerebellum::{JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::session::ModuleControlRequest;
use subc_protocol::{BindIdentity, Flags, Frame, FrameType, Principal, Priority, RouteTarget};
use tokio::sync::mpsc;

use super::image_resolve_v2::{answer_scope_describe, live_scope, receive, scope_of};

fn directory() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors/private-content-query-v2")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn frame(frame: &Frame) -> Value {
    let mut bytes = frame.header.encode().to_vec();
    bytes.extend_from_slice(&frame.body);
    json!({
        "type": format!("{:?}", frame.header.ty),
        "channel": frame.header.channel, "epoch": frame.header.epoch,
        "corr": frame.header.corr, "body_length": frame.body.len(),
        "body_utf8": std::str::from_utf8(&frame.body).unwrap(),
        "wire_hex": hex(&bytes),
    })
}

/// Compare a captured exchange with its pinned file. With
/// `CEREBELLUM_WRITE_PRIVATE_CONTENT_QUERY_VECTORS` set, rewrite the file and
/// the checksums first, for a deliberate contract change.
fn check(case: &str, state: &str, request: &Frame, reply: &Frame) {
    assert_eq!(reply.header.ty, FrameType::Response);
    let value = json!({
        "contract": "private-content-query-v2", "case": case, "state": state,
        "principal": "reserved:broca",
        "request": frame(request), "reply": frame(reply),
    });
    assert_private_text_absent(&value);
    let bytes = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let dir = directory();
    let path = dir.join(format!("{case}.json"));
    // Parallel cases must not publish checksums describing a half-written
    // sibling.
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _write = WRITE.lock().unwrap();
    if std::env::var_os("CEREBELLUM_WRITE_PRIVATE_CONTENT_QUERY_VECTORS").is_some() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        std::fs::write(dir.join("SHA256SUMS"), sums()).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        bytes,
        "{case} wire bytes changed"
    );
}

fn sums() -> String {
    let mut files: Vec<_> = std::fs::read_dir(directory())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap() != "SHA256SUMS")
        .collect();
    files.sort();
    files
        .iter()
        .map(|path| {
            format!(
                "{}  {}\n",
                hex(&Sha256::digest(std::fs::read(path).unwrap())),
                path.file_name().unwrap().to_str().unwrap()
            )
        })
        .collect()
}

fn assert_private_text_absent(value: &Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                assert!(
                    ![
                        "state_text",
                        "page_text",
                        "dom_text",
                        "html",
                        "text",
                        "title",
                        "label",
                        "value",
                        "records",
                        "png_base64"
                    ]
                    .contains(&key.as_str()),
                    "private screen/page content field: {key}"
                );
                if key == "body_utf8" {
                    let text = value.as_str().unwrap();
                    if !text.is_empty() {
                        assert_private_text_absent(&serde_json::from_str::<Value>(text).unwrap());
                    }
                } else {
                    assert_private_text_absent(value);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                assert_private_text_absent(value);
            }
        }
        Value::String(text) => {
            assert!(
                !["/Users/", "/private/", "/tmp/", "/.t/"]
                    .iter()
                    .any(|prefix| text.contains(prefix)),
                "vectors must not contain machine-local paths"
            );
            if let Ok(nested) = serde_json::from_str::<Value>(text) {
                if nested.is_object() || nested.is_array() {
                    assert_private_text_absent(&nested);
                }
            }
        }
        _ => {}
    }
}

struct Process;

impl OwnedBrowserProcess for Process {
    fn generation_matches(&self) -> bool {
        true
    }
    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
    fn wait_for_exit(&mut self, _: std::time::Duration) -> Result<bool, ProcessControlFailure> {
        Ok(true)
    }
    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
    fn committed_document(
        &mut self,
        _: &str,
        _: u64,
    ) -> Result<CommittedDocument, NavigationDriveError> {
        Ok(CommittedDocument::new(
            "https://example.com/",
            1,
            "vector-loader",
        ))
    }
    fn snapshot_classified(
        &mut self,
        _: &str,
        _: SnapshotKind,
        _: u64,
        _: &str,
        _: u64,
    ) -> Result<BrowserSnapshotObservation, NavigationDriveError> {
        Ok(BrowserSnapshotObservation {
            documents: None,
            records: vec![AxRecord {
                depth: 0,
                role: "StaticText".into(),
                name: "Vector seeding page".into(),
                value: None,
                reference: None,
            }],
            dom_text: None,
            refs: Vec::new(),
            ax_truncated: false,
            refs_truncated: false,
            facts: HashMap::new(),
        })
    }
}

struct Cleanup;

impl SessionCleanup for Cleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        Ok(SessionCleanupOutcome::Complete)
    }
}

async fn query_reply(
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    output: &mut mpsc::Receiver<Frame>,
    request: &Frame,
    describes: &[(ScopeParent, Value)],
) -> Frame {
    handle_frame_for_test(request.clone(), writer, planes)
        .await
        .unwrap();
    for (asked, answer) in describes {
        answer_scope_describe(planes, writer, output, asked, answer.clone()).await;
    }
    let reply = receive(output).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(reply.header.channel, request.header.channel);
    assert_eq!(reply.header.corr, request.header.corr);
    assert!(!reply.header.flags.is_binary());
    assert_eq!(planes.scopes.control.outstanding(), 0);
    reply
}

/// Drives the real management handler for the pinned cases and compares
/// the exact request and reply bytes.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn private_content_query_wire_shapes_match_their_goldens() {
    let config = BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 1000,
        termination_grace_period_ms: 1000,
        browser_idle_timeout_ms: 60_000,
        browser_exit_observation_deadline_ms: 1000,
        navigation_settle_deadline_ms: 1000,
    };
    let signed_in = Arc::new(cerebellum::browser_signed_in::SignedInDomains::default());
    let mut planes = Planes::with_browser_state(
        Arc::new(HealthState::new()),
        Some(config.clone()),
        JournalPersistence::Isolated,
        None,
        Some(Arc::clone(&signed_in)),
    );
    let (writer, mut output) = tokio::sync::mpsc::channel(8);
    let tool = |args: Value, corr| {
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            7,
            1,
            corr,
            serde_json::to_vec(&json!({"name":"browser_use","arguments":args})).unwrap(),
        )
        .unwrap()
    };
    // A status call binds the tool route, so the fixture can read whose
    // conversation is about to hold login evidence.
    handle_tool_request_for_test_with_planes(tool(json!({"action":"status"}), 1), &writer, &planes)
        .await
        .unwrap();
    output.recv().await.unwrap();
    let mut facts = planes.routes.accepted_bind_for_test(7, 1).unwrap();
    let head = ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        "test-session",
        1,
        ScopeKind::Head,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some(facts.identity.agent_project_id.clone()))
            .with_delegates(true),
    );
    let marked_scope = scope_of(&head);
    // Keep the synthetic browser route's profile and conversation; the stamp
    // is the authority for attributing the content delivered on that route.
    facts.scope = Some(head.clone());
    planes.routes.insert_for_test(7, 1, facts.clone());
    signed_in
        .record(
            &facts.identity.agent_project_id,
            &cerebellum::browser_signed_in::SignedInDomains::profile_name(&facts.identity),
            "https://accounts.example.net",
        )
        .unwrap();
    assert!(matches!(
        planes
            .sessions
            .acquire_launch_slot(&facts.identity.conversation_key),
        LaunchSlot::Acquired { .. }
    ));
    planes
        .sessions
        .establish_ready(
            &facts.identity.conversation_key,
            facts.identity.profile_disposition,
            &config,
            planes.lease_clock().as_ref(),
            Box::new(Process),
            Box::new(Cleanup),
        )
        .unwrap();
    planes.browser = Arc::new(
        cerebellum::browser::BrowserPlane::with_session_gate(
            planes.sessions.clone(),
            planes.lease_clock().clone(),
            1000,
        )
        .with_grants_installed(cerebellum::authorization::GrantStore::new([
            cerebellum::authorization::ActionGrant::for_conversation(
                "vector",
                1,
                facts.identity.conversation_key.clone(),
                cerebellum::authorization::Severity::new(1, false, false),
                ["https://example.com"],
            ),
        ]))
        .with_in_memory_journal(cerebellum::journal::JournalConfig {
            journal_retention_bytes: 1_000_000,
            journal_max_entry_bytes: 64_000,
        }),
    );
    planes
        .browser
        .open_context(facts.identity.clone())
        .await
        .unwrap();
    // The snapshot carries page text while the profile holds login evidence,
    // so the reply path records a `signed_in_site` mark for this scope.
    handle_tool_request_for_test_with_existing_planes(
        tool(json!({"action":"snapshot"}), 2),
        &writer,
        &planes,
    )
    .await
    .unwrap();
    let snapshot: Value = serde_json::from_slice(&output.recv().await.unwrap().body).unwrap();
    assert_eq!(snapshot["outcome"], "ok");
    assert!(snapshot["state_text"]
        .as_str()
        .is_some_and(|text| !text.is_empty()));

    // Bind Broca's management route through the production control path.
    assert!(planes.scopes.control.connect(&writer));
    let bind = ModuleControlRequest::RouteBind {
        route_channel: 9,
        epoch: 1,
        principal: Some(subc_protocol::Principal::Reserved {
            module_id: "broca".into(),
        }),
        identity: BindIdentity::new("fixture", "session"),
        admission_facts: None,
        consumer_capabilities: None,
        target: RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
        scope: None,
        role_versions: None,
        call_mode: None,
    };
    let frame = |channel, corr, body: Value| {
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            channel,
            if channel == 0 { 0 } else { 1 },
            corr,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap()
    };
    handle_frame_for_test(
        frame(0, 3, serde_json::to_value(bind).unwrap()),
        &writer,
        &planes,
    )
    .await
    .unwrap();
    let bound = output.recv().await.unwrap();
    assert_eq!(bound.header.ty, FrameType::Response);

    let query = |corr, params: Value| {
        frame(
            9,
            corr,
            json!({"method": "private_content.query", "params": params}),
        )
    };

    let marked_proof = [(marked_scope.clone(), live_scope(&head))];
    let request = query(11, json!({"scope": marked_scope}));
    let reply = query_reply(&planes, &writer, &mut output, &request, &marked_proof).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"private_content": true, "sources": ["signed_in_site"]})
    );
    check(
        "success-marked",
        "the snapshotted scope read a signed-in page",
        &request,
        &reply,
    );

    let flow = ScopeStamp::new(
        Principal::Reserved {
            module_id: "basal".into(),
        },
        "flow/installation/first",
        1,
        ScopeKind::Ephemeral,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some("unmarked-flow-agent".into()))
            .with_flow_id(Some("first".into())),
    );
    let flow_scope = scope_of(&flow);
    let request = query(12, json!({"scope": flow_scope}));
    let reply = query_reply(
        &planes,
        &writer,
        &mut output,
        &request,
        &[(flow_scope, live_scope(&flow))],
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"private_content": false, "sources": []})
    );
    check(
        "success-unmarked",
        "no scope read private content",
        &request,
        &reply,
    );

    // The tuple owns the owner field; an owner beside it is still an unknown
    // parameter and must be rejected before the supervisor sees a lookup.
    let request = query(
        13,
        json!({"scope": marked_scope, "owner": "reserved:broca"}),
    );
    let reply = query_reply(&planes, &writer, &mut output, &request, &[]).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({
            "outcome": "invalid_request",
            "context": Value::Null,
            "session": Value::Null,
            "detail": {"field": "owner", "reason_code": "unknown_field"},
        })
    );
    check(
        "unknown-field",
        "the live call's extra owner parameter is refused",
        &request,
        &reply,
    );

    // The local route carries a real mark at this ref and epoch. The other
    // owner's unknown scope must not inherit that route's specific sources.
    let conflicting_scope = ScopeParent::new(flow.owner, &head.scope_ref, head.scope_epoch);
    let request = query(14, json!({"scope": conflicting_scope}));
    let reply = query_reply(
        &planes,
        &writer,
        &mut output,
        &request,
        &[(
            conflicting_scope,
            json!({
                "op":"scope.describe", "status":"not_live",
                "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
            }),
        )],
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]})
    );
    check(
        "unknown-owner",
        "the supervisor does not know this owner at the marked scope ref and epoch",
        &request,
        &reply,
    );

    let run = ScopeStamp::new(
        head.owner.clone(),
        "linked-program",
        3,
        ScopeKind::Ephemeral,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(head.attributes.agent_id.clone())
            .with_run_id(Some("linked-program".into())),
    )
    .with_parent(Some(marked_scope.clone()))
    .with_parent_state(Some(ParentState::Linked));
    let run_scope = scope_of(&run);
    let request = query(15, json!({"scope":run_scope,"parent_scope":marked_scope}));
    let reply = query_reply(
        &planes,
        &writer,
        &mut output,
        &request,
        &[(run_scope, live_scope(&run)), marked_proof[0].clone()],
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"private_content": true, "sources": ["signed_in_site"]})
    );

    let request = query(16, json!({"scope":marked_scope}));
    let reply = query_reply(&planes, &writer, &mut output, &request, &marked_proof).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"private_content": true, "sources": ["signed_in_site"]}),
        "the unknown owner cannot clear or broaden the head's actual mark"
    );

    for (params, field) in [
        (json!({}), "scope"),
        (json!({"scope_ref": "test-session"}), "scope_ref"),
        (
            json!({"scope": marked_scope, "scope_ref": "test-session"}),
            "scope_ref",
        ),
        (
            json!({"scope": marked_scope, "parent_scope": null}),
            "parent_scope",
        ),
    ] {
        let request = query(17, params);
        let reply = query_reply(&planes, &writer, &mut output, &request, &[]).await;
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["outcome"], "invalid_request", "{body}");
        assert_eq!(body["detail"]["field"], field, "{body}");
    }

    let pinned = std::fs::read_to_string(directory().join("SHA256SUMS")).unwrap();
    assert_eq!(pinned, sums());
    let names: Vec<&str> = pinned
        .lines()
        .map(|line| line.split_once("  ").unwrap().1)
        .collect();
    assert_eq!(
        names,
        [
            "README.md",
            "success-marked.json",
            "success-unmarked.json",
            "unknown-field.json",
            "unknown-owner.json",
        ]
    );
}
