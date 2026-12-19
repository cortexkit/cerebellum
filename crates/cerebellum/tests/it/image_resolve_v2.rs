//! Byte goldens for `image.resolve`: the request Broca sends for a program's
//! screenshot handle, and the reply cerebellum returns, captured at
//! the production `handle_frame` entry point rather than assembled from an
//! expected JSON object.
//!
//! The handle under test is minted the way production mints it, through the
//! same store and field a capture reply uses, from a fixed fixture image: a run
//! needs no Screen Recording permission, no installed application and no
//! window server.

use std::sync::Arc;

use cerebellum::{handle_frame_for_test, handle_tool_request_for_test_with_planes};
use cerebellum::{JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::session::ModuleControlRequest;
use subc_protocol::{BindIdentity, Flags, Frame, FrameType, Principal, Priority, RouteTarget};
use tokio::sync::mpsc;

/// The image bytes the fixture read returns.
const FIXTURE_BYTES: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R',
];
/// The scope the fixture capture is made under, and the conversation it
/// belongs to.
const CAPTURE_SCOPE: &str = "vector-head";
const CONVERSATION: &str = "test-session";

fn directory() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/image-resolve-v2")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The head scope stamp every capture fixture and the Broca query name.
fn head_stamp() -> ScopeStamp {
    ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        CAPTURE_SCOPE,
        1,
        ScopeKind::Head,
    )
    .with_owner_authorized(true)
    .with_attributes(ScopeAttributes::new().with_agent_id(Some("vector-head-agent".into())))
}

pub(super) fn scope_of(stamp: &ScopeStamp) -> ScopeParent {
    ScopeParent::new(stamp.owner.clone(), &stamp.scope_ref, stamp.scope_epoch)
}

pub(super) async fn receive(output: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(std::time::Duration::from_secs(5), output.recv())
        .await
        .expect("the expected wire frame did not arrive")
        .expect("the test wire closed")
}

pub(super) fn live_scope(stamp: &ScopeStamp) -> Value {
    json!({
        "op":"scope.describe", "status":"live", "scope_epoch":stamp.scope_epoch,
        "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
        "scope":stamp,
    })
}

pub(super) async fn answer_scope_describe(
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    output: &mut mpsc::Receiver<Frame>,
    asked: &ScopeParent,
    answer: Value,
) {
    let describe = receive(output).await;
    assert_eq!(
        (describe.header.ty, describe.header.channel),
        (FrameType::Request, 0),
        "expected scope.describe for {asked:?}, got {}",
        String::from_utf8_lossy(&describe.body)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&describe.body).unwrap(),
        json!({"op":"scope.describe", "owner":asked.owner, "ref":asked.scope_ref})
    );
    handle_frame_for_test(
        Frame::build(
            FrameType::Response,
            cerebellum::control_flags(),
            0,
            0,
            describe.header.corr,
            serde_json::to_vec(&answer).unwrap(),
        )
        .unwrap(),
        writer,
        planes,
    )
    .await
    .unwrap();
}

/// The reply a `computer_use` read returns with an image, carrying the handle
/// the production reply path would attach for a capture under `scope`.
fn held_reply(planes: &Planes, stamp: &ScopeStamp, fixture_bytes: &[u8]) -> Value {
    let facts = planes
        .routes
        .accepted_bind_for_test(7, 1)
        .expect("the fixture tool route is bound");
    let facts = facts.with_scope(Some(stamp.clone()));
    let bytes = cerebellum_core::serde_base64::encode(fixture_bytes);
    let reply = json!({
        "outcome": "completed",
        "image": {"image_id": "image-1", "mime": "image/png", "data_b64": bytes,
                  "width_px": 1, "height_px": 1},
    });
    cerebellum::mint_image_handle_for_test(planes, &facts, &stamp.scope_ref, reply)
}

/// A `browser_use` status call, which binds this fixture's tool route.
async fn bind_tool_route(planes: &Planes, writer: &tokio::sync::mpsc::Sender<Frame>) {
    handle_tool_request_for_test_with_planes(
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            7,
            1,
            1,
            serde_json::to_vec(&json!({"name":"browser_use","arguments":{"action":"status"}}))
                .unwrap(),
        )
        .unwrap(),
        writer,
        planes,
    )
    .await
    .unwrap();
}

/// The handle every vector names, in place of the random one the fixture
/// minted. A handle is 16 random bytes by design, so a corpus that pinned a
/// real one could never be regenerated: this fixed value is the one shape a
/// handle may take, and both bodies' bytes and the whole wire frame are pinned
/// with it. The wire handler still receives the actual minted handle.
const RECORDED_HANDLE: &str = "ih0123456789abcdef0123456789abcdef";

/// `text` with the fixture's own handle replaced by `RECORDED_HANDLE`.
fn recorded(text: &str, handle: &str) -> String {
    text.replace(handle, RECORDED_HANDLE)
}

/// Compare a captured exchange with its pinned file. With
/// `CEREBELLUM_WRITE_IMAGE_RESOLVE_VECTORS` set, rewrite the files and the
/// checksums first, for a deliberate contract change.
///
/// A JSON reply is pinned in the case file itself. A binary reply — a
/// successful resolve — has no text body to pin there: its body goes to
/// `{case}.bin` byte for byte, and the case file names that file and its
/// digest, next to the frame's own fields.
fn check(case: &str, state: &str, handle: &str, request: &Frame, reply: &Frame) {
    assert_eq!(reply.header.ty, FrameType::Response);
    let reply_body_bytes = reply.body.clone();
    let request_body = recorded(std::str::from_utf8(&request.body).unwrap(), handle);
    let mut request_bytes = request.header.encode().to_vec();
    request_bytes.extend_from_slice(request_body.as_bytes());
    let request = json!({
        "type": format!("{:?}", request.header.ty),
        "channel": request.header.channel, "epoch": request.header.epoch,
        "corr": request.header.corr, "body_length": request_body.len(),
        "body_utf8": request_body, "wire_hex": hex(&request_bytes),
    });
    let mut reply_bytes = reply.header.encode().to_vec();
    let binary = reply.header.flags.is_binary();
    let reply_common = json!({
        "type": format!("{:?}", reply.header.ty),
        "flags": reply.header.flags.0,
        "channel": reply.header.channel, "epoch": reply.header.epoch,
        "corr": reply.header.corr, "body_length": reply_body_bytes.len(),
    });
    // Bodies are compared and written under one lock, so parallel cases never
    // publish checksums describing a half-written sibling.
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _write = WRITE.lock().unwrap();
    let dir = directory();
    let write = std::env::var_os("CEREBELLUM_WRITE_IMAGE_RESOLVE_VECTORS").is_some();
    let reply = if binary {
        reply_bytes.extend_from_slice(&reply_body_bytes);
        let body_path = dir.join(format!("{case}.bin"));
        if write {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&body_path, &reply_body_bytes).unwrap();
        }
        assert_eq!(
            std::fs::read(&body_path).unwrap(),
            reply_body_bytes,
            "{case} binary body changed"
        );
        let mut reply = reply_common;
        reply["binary"] = json!(true);
        reply["body_file"] = json!(format!("{case}.bin"));
        reply["body_sha256"] = json!(hex(&Sha256::digest(&reply_body_bytes)));
        reply["wire_hex"] = json!(hex(&reply_bytes));
        reply
    } else {
        let reply_body = recorded(std::str::from_utf8(&reply_body_bytes).unwrap(), handle);
        reply_bytes.extend_from_slice(reply_body.as_bytes());
        let mut reply = reply_common;
        reply["body_utf8"] = json!(reply_body);
        reply["wire_hex"] = json!(hex(&reply_bytes));
        reply
    };
    let value = json!({
        "contract": "image-resolve-v2", "case": case, "state": state,
        "principal": "reserved:broca",
        "handle": RECORDED_HANDLE,
        "request": request,
        "reply": reply,
    });
    assert!(
        !value.to_string().contains(handle),
        "{case} still names the fixture's random handle"
    );
    let bytes = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = dir.join(format!("{case}.json"));
    if write {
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

/// Whether `text` names a machine-local path, which no vector may carry.
fn suspicious_path(text: &str) -> bool {
    ["/Users/", "/private/", "/tmp/", "/.t/"]
        .iter()
        .any(|prefix| text.contains(prefix))
}

fn assert_image(reply: &Frame, expected_bytes: &[u8]) {
    assert_eq!(reply.header.ty, FrameType::Response);
    assert!(
        reply.header.flags.is_binary(),
        "a resolve success is binary"
    );
    // The body starts with a big-endian JSON header length, followed by the
    // header and the decoded image itself.
    let head_length = u32::from_be_bytes(reply.body[..4].try_into().unwrap()) as usize;
    let head = &reply.body[4..4 + head_length];
    assert_eq!(
        serde_json::from_slice::<Value>(head).unwrap(),
        json!({
            "content_type": "image/png",
            "sha256": hex(&Sha256::digest(expected_bytes)),
            "length": expected_bytes.len(),
        })
    );
    assert_eq!(&reply.body[4 + head_length..], expected_bytes);
    assert!(!suspicious_path(&String::from_utf8_lossy(head)));
}

fn assert_unavailable(reply: &Frame) {
    assert_eq!(reply.header.ty, FrameType::Response);
    assert!(!reply.header.flags.is_binary());
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({
            "outcome": "image_unavailable",
            "context": Value::Null,
            "session": Value::Null,
            "detail": {"field": "handle"},
        })
    );
}

/// Drives the real management handler for the three pinned cases and compares
/// the exact request and reply bytes.
#[tokio::test]
async fn image_resolve_wire_shapes_match_their_goldens() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let (writer, mut output) = tokio::sync::mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    // A status call binds the fixture's tool route.
    handle_tool_request_for_test_with_planes(
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            7,
            1,
            1,
            serde_json::to_vec(&json!({"name":"browser_use","arguments":{"action":"status"}}))
                .unwrap(),
        )
        .unwrap(),
        &writer,
        &planes,
    )
    .await
    .unwrap();
    output.recv().await.unwrap();
    assert_eq!(
        planes
            .routes
            .accepted_bind_for_test(7, 1)
            .unwrap()
            .identity
            .conversation_key,
        CONVERSATION
    );
    let stamp = head_stamp();
    let scope = scope_of(&stamp);
    let held = held_reply(&planes, &stamp, FIXTURE_BYTES);
    assert_eq!(held["outcome"], "completed");
    let handle = held["image_handle"].as_str().unwrap().to_owned();

    // Bind Broca's management route through the production control path.
    let bind = ModuleControlRequest::RouteBind {
        route_channel: 9,
        epoch: 1,
        principal: Some(Principal::Reserved {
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

    let resolve = |corr, params: Value| {
        frame(
            9,
            corr,
            json!({"method": "image.resolve", "params": params}),
        )
    };

    let request = resolve(11, json!({"handle": handle, "scope": scope}));
    handle_frame_for_test(request.clone(), &writer, &planes)
        .await
        .unwrap();
    answer_scope_describe(&planes, &writer, &mut output, &scope, live_scope(&stamp)).await;
    let reply = receive(&mut output).await;
    assert_image(&reply, FIXTURE_BYTES);
    check(
        "success",
        "a screenshot handle resolves to exactly the bytes the reply carried",
        &handle,
        &request,
        &reply,
    );

    let request = resolve(
        12,
        json!({"handle": handle, "scope": scope, "owner": "reserved:broca"}),
    );
    handle_frame_for_test(request.clone(), &writer, &planes)
        .await
        .unwrap();
    let reply = receive(&mut output).await;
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
        "an unexpected parameter is refused, naming it",
        &handle,
        &request,
        &reply,
    );

    // A held handle outside the requested scope and an unknown handle are
    // indistinguishable, even to the supervisor: neither triggers a describe.
    let other = ScopeParent::new(
        stamp.owner.clone(),
        "another-conversation",
        stamp.scope_epoch,
    );
    let request = resolve(13, json!({"handle": handle, "scope": other}));
    handle_frame_for_test(request.clone(), &writer, &planes)
        .await
        .unwrap();
    let reply = receive(&mut output).await;
    assert_unavailable(&reply);
    check(
        "image-unavailable",
        "a handle outside the caller's scope is refused as if it did not exist",
        &handle,
        &request,
        &reply,
    );

    let never_minted = format!("ih{}", "0".repeat(32));
    let request = resolve(14, json!({"handle": never_minted, "scope": scope}));
    handle_frame_for_test(request, &writer, &planes)
        .await
        .unwrap();
    let unknown = receive(&mut output).await;
    assert_unavailable(&unknown);
    assert_eq!(
        reply.body, unknown.body,
        "a refusal must not say which it is"
    );
    assert_eq!(planes.scopes.control.outstanding(), 0);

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
            "image-unavailable.json",
            "success.bin",
            "success.json",
            "unknown-field.json"
        ]
    );
}

/// A conversation's handles go with the conversation, however young they are:
/// otherwise a closed run's screenshots would stay fetchable for their full
/// fifteen minutes.
#[tokio::test]
async fn closing_the_conversations_last_route_drops_its_handles() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let (writer, mut output) = tokio::sync::mpsc::channel(8);
    handle_tool_request_for_test_with_planes(
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            7,
            1,
            1,
            serde_json::to_vec(&json!({"name":"browser_use","arguments":{"action":"status"}}))
                .unwrap(),
        )
        .unwrap(),
        &writer,
        &planes,
    )
    .await
    .unwrap();
    output.recv().await.unwrap();
    let handle = held_reply(&planes, &head_stamp(), FIXTURE_BYTES)["image_handle"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(planes.image_handle_store().held(), 1);

    let (closed, _closed_output) = tokio::sync::mpsc::channel(4);
    handle_frame_for_test(
        Frame::build(
            FrameType::Goodbye,
            Flags::new(false, Priority::Interactive, false),
            7,
            1,
            2,
            Vec::new(),
        )
        .unwrap(),
        &closed,
        &planes,
    )
    .await
    .unwrap();
    assert_eq!(
        planes.image_handle_store().held(),
        0,
        "the conversation's handle outlived its conversation"
    );
    assert!(planes
        .image_handle_store()
        .resolve_for_test(
            &handle,
            &[CAPTURE_SCOPE],
            cerebellum::wall_clock_ms_for_test()
        )
        .is_none());
}

/// A route bound through the production control path, on management channel
/// 10, with `scope` as its stamp and `principal` as its caller.
async fn bind_management(
    planes: &Planes,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    principal: Principal,
    conversation: &str,
    scope: Option<ScopeStamp>,
) {
    let bind = ModuleControlRequest::RouteBind {
        route_channel: 10,
        epoch: 1,
        principal: Some(principal),
        identity: BindIdentity::new("fixture", conversation.to_string()),
        admission_facts: None,
        consumer_capabilities: None,
        target: RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
        scope,
        role_versions: None,
        call_mode: None,
    };
    handle_frame_for_test(
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            0,
            0,
            20,
            serde_json::to_vec(&json!(bind)).unwrap(),
        )
        .unwrap(),
        writer,
        planes,
    )
    .await
    .unwrap();
}

/// One request on management channel 10, returning the frame type and body.
async fn management(planes: &Planes, corr: u64, body: Value) -> (FrameType, Value) {
    let (writer, mut output) = tokio::sync::mpsc::channel(4);
    handle_frame_for_test(
        Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            10,
            1,
            corr,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap(),
        &writer,
        planes,
    )
    .await
    .unwrap();
    let frame = output.recv().await.unwrap();
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

/// A caller that is not `reserved:broca` never reaches `image.resolve`: its
/// management bind is refused, so a handle it guessed is never even looked at.
#[tokio::test]
async fn a_non_broca_caller_cannot_resolve_a_handle() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let (fixture, mut fixture_output) = tokio::sync::mpsc::channel(4);
    bind_tool_route(&planes, &fixture).await;
    fixture_output.recv().await.unwrap();
    let handle = held_reply(&planes, &head_stamp(), FIXTURE_BYTES)["image_handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let (writer, mut output) = tokio::sync::mpsc::channel(4);
    bind_management(
        &planes,
        &writer,
        Principal::Reserved {
            module_id: "basal".into(),
        },
        "basal-conversation",
        Some(head_stamp()),
    )
    .await;
    // Basal has no authority here, so the bind was refused and channel 10
    // serves nothing at all.
    let refused = output.recv().await.unwrap();
    assert_eq!(refused.header.ty, FrameType::Error);
    assert!(planes.routes.accepted_bind_for_test(10, 1).is_none());
    let (ty, body) = management(
        &planes,
        21,
        json!({
            "method": "image.resolve",
            "params": {"handle": handle, "scope": scope_of(&head_stamp())},
        }),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{body}");
    assert_eq!(body["code"], "route_not_bound", "{body}");
    assert!(
        !body.to_string().contains(&handle),
        "the refusal names the handle it refused: {body}"
    );
}

/// A first-party caller other than `reserved:broca` can bind a management
/// route, but `image.resolve` refuses it before looking at the handle, as
/// `private_content.query` does.
#[tokio::test]
async fn a_first_party_management_caller_other_than_broca_cannot_resolve() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let (fixture, mut fixture_output) = tokio::sync::mpsc::channel(4);
    bind_tool_route(&planes, &fixture).await;
    fixture_output.recv().await.unwrap();
    let handle = held_reply(&planes, &head_stamp(), FIXTURE_BYTES)["image_handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let (writer, mut output) = tokio::sync::mpsc::channel(4);
    assert!(planes.scopes.control.connect(&writer));
    bind_management(
        &planes,
        &writer,
        Principal::Direct,
        "direct-conversation",
        Some(head_stamp()),
    )
    .await;
    let bound = output.recv().await.unwrap();
    assert_eq!(bound.header.ty, FrameType::Response, "the direct bind");
    assert!(planes.routes.accepted_bind_for_test(10, 1).is_some());
    let (ty, body) = management(
        &planes,
        22,
        json!({
            "method": "image.resolve",
            "params": {"handle": handle, "scope": scope_of(&head_stamp())},
        }),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{body}");
    assert_eq!(body["code"], "principal_denied", "{body}");
    assert!(
        output.try_recv().is_err(),
        "a refused caller still made the module ask the daemon about the scope"
    );
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

/// The orchestrator's worker-stamped management route is refused before the
/// worker preflight would ask the daemon about the worker's parent head.
#[tokio::test]
async fn a_worker_stamped_management_route_is_refused_before_any_describe() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let (writer, mut output) = tokio::sync::mpsc::channel(4);
    assert!(planes.scopes.control.connect(&writer));
    let prefrontal = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let worker = ScopeStamp::new(prefrontal.clone(), "worker-scope", 1, ScopeKind::Worker)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some("worker-agent".into())))
        .with_parent(Some(ScopeParent::new(prefrontal.clone(), CAPTURE_SCOPE, 1)));
    let worker_scope = scope_of(&worker);
    bind_management(
        &planes,
        &writer,
        prefrontal,
        "worker-conversation",
        Some(worker),
    )
    .await;
    let bound = output.recv().await.unwrap();
    assert_eq!(bound.header.ty, FrameType::Response, "the worker bind");
    let (ty, body) = management(
        &planes,
        23,
        json!({
            "method": "image.resolve",
            "params": {"handle": RECORDED_HANDLE, "scope": worker_scope},
        }),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{body}");
    assert_eq!(body["code"], "principal_denied", "{body}");
    assert!(
        output.try_recv().is_err(),
        "the refused resolve still asked the daemon about the worker's parent"
    );
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

/// A non-Broca caller's `image.resolve` is refused for its caller even when
/// the request would also fail validation, so the refusal never depends on
/// how the request was written.
#[tokio::test]
async fn a_non_broca_resolve_with_an_extra_field_is_refused_for_its_caller() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let (writer, mut output) = tokio::sync::mpsc::channel(4);
    bind_management(
        &planes,
        &writer,
        Principal::Direct,
        "direct-conversation",
        Some(head_stamp()),
    )
    .await;
    assert_eq!(output.recv().await.unwrap().header.ty, FrameType::Response);
    let (ty, body) = management(
        &planes,
        24,
        json!({
            "method": "image.resolve",
            "params": {"handle": RECORDED_HANDLE, "scope": scope_of(&head_stamp())},
            "extra": true,
        }),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{body}");
    assert_eq!(body["code"], "principal_denied", "{body}");
}

/// `reserved:broca` on its management route may call the two operations it
/// serves and nothing else.
#[tokio::test]
async fn broca_management_route_serves_only_its_two_operations() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let (writer, mut output) = tokio::sync::mpsc::channel(4);
    bind_management(
        &planes,
        &writer,
        Principal::Reserved {
            module_id: "broca".into(),
        },
        "broca-conversation",
        None,
    )
    .await;
    let bound = output.recv().await.unwrap();
    assert_eq!(bound.header.ty, FrameType::Response);
    let (ty, body) = management(
        &planes,
        22,
        json!({"method": "permissions.list", "params": {}}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{body}");
    assert_eq!(body["code"], "principal_denied", "{body}");
}

struct BrokerWire {
    planes: Planes,
    writer: mpsc::Sender<Frame>,
    output: mpsc::Receiver<Frame>,
}

impl BrokerWire {
    async fn bind() -> Self {
        let planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::new()),
            None,
            JournalPersistence::Isolated,
        );
        let (writer, mut output) = mpsc::channel(8);
        bind_tool_route(&planes, &writer).await;
        receive(&mut output).await;
        assert!(planes.scopes.control.connect(&writer));
        bind_management(
            &planes,
            &writer,
            Principal::Reserved {
                module_id: "broca".into(),
            },
            "broca-conversation",
            None,
        )
        .await;
        assert_eq!(receive(&mut output).await.header.ty, FrameType::Response);
        Self {
            planes,
            writer,
            output,
        }
    }

    fn capture(&self, stamp: &ScopeStamp, bytes: &[u8]) -> String {
        held_reply(&self.planes, stamp, bytes)["image_handle"]
            .as_str()
            .expect("the capture minted a handle")
            .to_owned()
    }

    async fn resolve(
        &mut self,
        corr: u64,
        params: Value,
        describes: &[(ScopeParent, Value)],
    ) -> Frame {
        let request = Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            10,
            1,
            corr,
            serde_json::to_vec(&json!({"method":"image.resolve", "params":params})).unwrap(),
        )
        .unwrap();
        handle_frame_for_test(request, &self.writer, &self.planes)
            .await
            .unwrap();
        for (asked, answer) in describes {
            answer_scope_describe(
                &self.planes,
                &self.writer,
                &mut self.output,
                asked,
                answer.clone(),
            )
            .await;
        }
        let reply = receive(&mut self.output).await;
        assert_eq!((reply.header.channel, reply.header.corr), (10, corr));
        assert_eq!(self.planes.scopes.control.outstanding(), 0);
        reply
    }
}

#[tokio::test]
async fn a_linked_run_can_resolve_its_heads_capture_but_not_the_reverse() {
    let mut wire = BrokerWire::bind().await;
    let head = head_stamp();
    let head_scope = scope_of(&head);
    let run = ScopeStamp::new(head.owner.clone(), "vector-run", 3, ScopeKind::Ephemeral)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(head.attributes.agent_id.clone())
                .with_run_id(Some("vector-run".into())),
        )
        .with_parent(Some(head_scope.clone()))
        .with_parent_state(Some(ParentState::Linked));
    let run_scope = scope_of(&run);
    let head_handle = wire.capture(&head, FIXTURE_BYTES);
    let run_handle = wire.capture(&run, FIXTURE_BYTES);
    let proofs = [
        (run_scope.clone(), live_scope(&run)),
        (head_scope.clone(), live_scope(&head)),
    ];
    let linked =
        |handle: &str| json!({"handle":handle,"scope":run_scope,"parent_scope":head_scope});

    assert_image(
        &wire.resolve(30, linked(&head_handle), &proofs).await,
        FIXTURE_BYTES,
    );
    assert_unavailable(
        &wire
            .resolve(31, json!({"handle":run_handle,"scope":head_scope}), &[])
            .await,
    );

    // The run's own capture gets past the initial handle match; the run's
    // daemon stamp, not the supplied parent epoch, decides the association.
    let wrong_parent = ScopeParent::new(head.owner.clone(), &head.scope_ref, head.scope_epoch + 1);
    assert_unavailable(
        &wire
            .resolve(
                32,
                json!({"handle":run_handle,"scope":run_scope,"parent_scope":wrong_parent}),
                &proofs[..1],
            )
            .await,
    );
    let unsynced_head = json!({
        "op":"scope.describe", "status":"not_live",
        "daemon_incarnation":"test", "owner_synced":false, "owner_configured":true,
    });
    // A configured owner that has not synced yet is asked about again; an
    // owner reported as not configured is not, and its absence refuses this
    // read without retiring the head's epoch, so the next resolve still
    // succeeds.
    let unconfigured_head = json!({
        "op":"scope.describe", "status":"not_live",
        "daemon_incarnation":"test", "owner_synced":false, "owner_configured":false,
    });
    assert_unavailable(
        &wire
            .resolve(
                33,
                linked(&head_handle),
                &[
                    proofs[0].clone(),
                    (head_scope.clone(), unsynced_head),
                    (head_scope.clone(), unconfigured_head),
                ],
            )
            .await,
    );
    assert_image(
        &wire.resolve(34, linked(&run_handle), &proofs).await,
        FIXTURE_BYTES,
    );
    assert_image(
        &wire.resolve(35, linked(&head_handle), &proofs).await,
        FIXTURE_BYTES,
    );
}

#[tokio::test]
async fn a_held_image_does_not_follow_the_short_ref_across_owners_or_epochs() {
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let bytes = cerebellum_core::serde_base64::decode(PNG_B64).unwrap();
    let mut wire = BrokerWire::bind().await;
    let stamp = head_stamp();
    let scope = scope_of(&stamp);
    let handle = wire.capture(&stamp, &bytes);
    let params = json!({"handle": handle, "scope": scope});
    let live = [(scope, live_scope(&stamp))];
    assert_image(&wire.resolve(40, params.clone(), &live).await, &bytes);

    // Lifecycle checks treat the old module name as equivalent; capture checks
    // require the exact owner even when ref and epoch match.
    let another_owner = ScopeParent::new(
        Principal::Reserved {
            module_id: "prefrontal-core".into(),
        },
        CAPTURE_SCOPE,
        stamp.scope_epoch,
    );
    let wrong_owner = wire
        .resolve(41, json!({"handle":handle,"scope":another_owner}), &[])
        .await;
    assert_unavailable(&wrong_owner);
    assert_image(&wire.resolve(42, params.clone(), &live).await, &bytes);

    let flow = ScopeParent::new(
        Principal::Reserved {
            module_id: "basal".into(),
        },
        CAPTURE_SCOPE,
        stamp.scope_epoch,
    );
    let unrelated = wire
        .resolve(46, json!({"handle":handle,"scope":flow}), &[])
        .await;
    assert_unavailable(&unrelated);
    assert_eq!(unrelated.body, wrong_owner.body);

    let another_epoch = ScopeParent::new(stamp.owner, CAPTURE_SCOPE, stamp.scope_epoch + 1);
    let wrong_epoch = wire
        .resolve(43, json!({"handle":handle,"scope":another_epoch}), &[])
        .await;
    assert_unavailable(&wrong_epoch);
    assert_eq!(wrong_owner.body, wrong_epoch.body);
    assert_image(&wire.resolve(44, params, &live).await, &bytes);

    for (scope, field) in [
        (
            json!({"owner":false,"ref":CAPTURE_SCOPE,"scope_epoch":1}),
            "scope.owner",
        ),
        (
            json!({"owner":live[0].0.owner,"ref":"","scope_epoch":1}),
            "scope.ref",
        ),
        (
            json!({"owner":live[0].0.owner,"ref":CAPTURE_SCOPE}),
            "scope.scope_epoch",
        ),
        (
            json!({"owner":live[0].0.owner,"ref":CAPTURE_SCOPE,"scope_epoch":-1}),
            "scope.scope_epoch",
        ),
    ] {
        let reply = wire
            .resolve(45, json!({"handle":handle,"scope":scope}), &[])
            .await;
        assert_eq!(reply.header.ty, FrameType::Response);
        assert!(!reply.header.flags.is_binary());
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["outcome"], "invalid_request", "{body}");
        assert_eq!(body["detail"]["field"], field, "{body}");
    }
    assert_eq!(wire.planes.image_handle_store().held(), 1);
}
