//! The handle store `image.resolve` reads: what a capture mints, what resolves,
//! and what has to end before a handle stops resolving.
//!
//! The conversation-end drop and the shared authorization union are checked
//! where they live, on `Planes` and in `private_content`, because they need the
//! route table and the mark store.

use crate::image_handles::{
    mint_reply, Capture, ImageHandles, IMAGE_HANDLE_MAX_BYTES, LIFETIME, MAX_RESOLVE_BODY_BYTES,
    PER_SCOPE_LIMIT,
};
use crate::scope_watch::ScopeKey;
use crate::{wall_clock_ms, Planes};
use serde_json::{json, Value};
use std::sync::Arc;

fn png(seed: u8, length: usize) -> (Value, Vec<u8>) {
    let bytes: Vec<u8> = (0..length)
        .map(|index| seed.wrapping_add(index as u8))
        .collect();
    let reply = json!({"image": {"mime": "image/png", "data_b64": cerebellum_core::serde_base64::encode(&bytes)}});
    (reply, bytes)
}

fn capture(scope: &str, now_ms: u64) -> Capture {
    Capture {
        website: None,
        scope: ScopeKey {
            owner: subc_protocol::Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            scope_ref: scope.into(),
            scope_epoch: 1,
        },
        borrowed_head: None,
        agent_id: Some("image-agent".into()),
        conversation_key: "conversation".to_owned(),
        now_ms,
    }
}

#[tokio::test]
async fn the_broker_cannot_ask_by_reference_alone() {
    use subc_protocol::{BindIdentity, Frame, FrameType, Principal, RouteTarget};
    let planes = Planes::new(Arc::new(crate::HealthState::new()));
    let broker = crate::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "broker"),
        Some(Principal::Reserved {
            module_id: "broca".into(),
        }),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    planes.routes.insert(2, 1, broker);
    let (image, _) = png(17, 8);
    let handle = planes
        .image_handles
        .mint(&image, &capture("shared", wall_clock_ms()))
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    for (method, params) in [
        ("private_content.query", json!({"scope_ref":"shared"})),
        (
            "image.resolve",
            json!({"scope_ref":"shared","handle":handle}),
        ),
    ] {
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            2,
            1,
            1,
            serde_json::to_vec(&json!({"method":method,"params":params})).unwrap(),
        )
        .unwrap();
        crate::handle_route_request(frame, &tx, &planes)
            .await
            .unwrap();
        let response = rx.recv().await.unwrap();
        assert_eq!(response.header.ty, FrameType::Response);
        assert!(!response.header.flags.is_binary());
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            json!({
                "outcome":"invalid_request", "context":null, "session":null,
                "detail":{"field":"scope_ref","reason_code":"unknown_field"}
            }),
            "{method}"
        );
    }
}

/// The head a resolve body starts with: its big-endian length, then the JSON.
/// Returns the head's parsed value and the image bytes after it.
fn split_resolve(body: &[u8]) -> (Value, &[u8]) {
    let length = u32::from_be_bytes(body[..4].try_into().expect("a four-byte head length"));
    let head: Value = serde_json::from_slice(&body[4..4 + length as usize]).expect("head JSON");
    (head, &body[4 + length as usize..])
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn a_minted_handle_is_ih_and_32_lowercase_hex() {
    let store = ImageHandles::default();
    let (reply, _) = png(1, 16);
    let mut handles = Vec::new();
    for _ in 0..4 {
        handles.push(store.mint(&reply, &capture("scope", 0)).unwrap());
    }
    for handle in &handles {
        assert_eq!(handle.len(), 34, "{handle}");
        assert!(handle.starts_with("ih"), "{handle}");
        assert!(
            handle[2..]
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "{handle}"
        );
    }
    let unique: std::collections::BTreeSet<_> = handles.iter().collect();
    assert_eq!(unique.len(), handles.len(), "two captures shared a handle");
}

#[test]
fn a_resolved_handle_returns_exactly_the_reply_bytes_and_their_digest() {
    let store = ImageHandles::default();
    let (reply, bytes) = png(9, 300);
    let handle = store.mint(&reply, &capture("scope", 1_000)).unwrap();
    let answer = store.resolve_for_test(&handle, &["scope"], 1_000).unwrap();
    let (head, image) = split_resolve(&answer.body);
    assert_eq!(
        head,
        json!({"content_type": "image/png", "sha256": sha256(&bytes), "length": bytes.len()})
    );
    assert_eq!(image, bytes.as_slice());
}

#[test]
fn a_handle_resolves_for_fifteen_minutes_and_not_a_millisecond_longer() {
    let store = ImageHandles::default();
    let (reply, _) = png(2, 8);
    let handle = store.mint(&reply, &capture("scope", 5_000)).unwrap();
    let lifetime = LIFETIME.as_millis() as u64;
    assert!(store
        .resolve_for_test(&handle, &["scope"], 5_000 + lifetime - 1)
        .is_some());
    assert!(store
        .resolve_for_test(&handle, &["scope"], 5_000 + lifetime)
        .is_none());
}

#[test]
fn resolving_never_extends_a_handle() {
    let store = ImageHandles::default();
    let (reply, _) = png(3, 8);
    // Captured at 1 ms: a capture stamped 0 would already be at its boundary
    // when asked at 0, and this test is about the far end of the 15 minutes.
    let handle = store.mint(&reply, &capture("scope", 1)).unwrap();
    let lifetime = LIFETIME.as_millis() as u64;
    for elapsed in [1 + lifetime / 4, 1 + lifetime / 2, lifetime] {
        assert!(
            store
                .resolve_for_test(&handle, &["scope"], elapsed)
                .is_some(),
            "at {elapsed}"
        );
    }
    assert!(store
        .resolve_for_test(&handle, &["scope"], lifetime + 1)
        .is_none());
}

#[test]
fn a_scope_keeps_its_eight_newest_handles() {
    let store = ImageHandles::default();
    let mut handles = Vec::new();
    for index in 0..(PER_SCOPE_LIMIT + 2) {
        let (reply, _) = png(index as u8, 8);
        handles.push(store.mint(&reply, &capture("scope", 0)).unwrap());
    }
    for (index, handle) in handles.iter().enumerate() {
        let resolved = store.resolve_for_test(handle, &["scope"], 0).is_some();
        assert_eq!(resolved, index >= 2, "handle {index}");
    }
    // The cap counts one scope's handles; other scopes keep their own.
    let (reply, _) = png(7, 8);
    store.mint(&reply, &capture("other-scope", 0));
    for handle in &handles[2..] {
        assert!(store.resolve_for_test(handle, &["scope"], 0).is_some());
    }
}

#[test]
fn the_oldest_handles_go_first_when_the_bytes_cap_is_reached() {
    let store = ImageHandles::default();
    // Each handle is just under the mint limit, so it mints; seventeen of them
    // cross the store's 64 MiB byte cap, and each scope's cap of eight is never
    // reached.
    let chunk = IMAGE_HANDLE_MAX_BYTES - 1;
    let mut handles = Vec::new();
    for index in 0..17 {
        let (reply, _) = png(index as u8, chunk);
        let scope = format!("scope-{index}");
        handles.push(
            store
                .mint(&reply, &capture(&scope, 0))
                .expect("an image under the mint limit has a handle"),
        );
    }
    // The store holds what 64 MiB allows, and the oldest are what went.
    let surviving = store.held();
    assert!(
        surviving < handles.len(),
        "the byte cap must have evicted some"
    );
    for (index, handle) in handles.iter().enumerate() {
        let scope = format!("scope-{index}");
        let resolved = store
            .resolve_for_test(handle, &[scope.as_str()], 0)
            .is_some();
        assert_eq!(
            resolved,
            index >= handles.len() - surviving,
            "handle {index} must survive exactly when it is among the newest"
        );
    }
    // The newest handle always survives, so eviction never empties the store.
    let newest = format!("scope-{}", handles.len() - 1);
    assert!(store
        .resolve_for_test(handles.last().unwrap(), &[newest.as_str()], 0)
        .is_some());
}

#[test]
fn unknown_expired_and_other_scope_handles_are_one_answer() {
    let store = ImageHandles::default();
    let (reply, _) = png(4, 8);
    let handle = store.mint(&reply, &capture("scope", 0)).unwrap();
    let lifetime = LIFETIME.as_millis() as u64;
    let other: String = format!("ih{}", "0".repeat(32));
    assert!(other != handle);
    for candidate in [
        // Never minted.
        store.resolve_for_test(&other, &["scope"], 0),
        // Minted, but this union does not name its scope.
        store.resolve_for_test(&handle, &["elsewhere"], 0),
        // Minted and in scope, but past its 15 minutes.
        store.resolve_for_test(&handle, &["scope"], lifetime),
        // Not a handle this module could have minted.
        store.resolve_for_test("ihnot-a-handle", &["scope"], 0),
        store.resolve_for_test("", &["scope"], 0),
    ] {
        assert!(candidate.is_none(), "a refusal must not resolve");
    }
}

#[test]
fn a_reply_without_usable_image_bytes_mints_nothing() {
    let store = ImageHandles::default();
    let scope = capture("scope", 0);
    for reply in [
        json!({"outcome": "completed"}),
        json!({"image": {"mime": "image/png"}}),
        json!({"image": {"mime": "image/png", "data_b64": ""}}),
        json!({"image": {"mime": "image/gif", "data_b64": "AAAA"}}),
        json!({"image": {"mime": "image/png", "data_b64": "%%%not base64%%%"}}),
        json!({"image": "not an object"}),
    ] {
        assert_eq!(store.mint(&reply, &scope), None, "{reply}");
    }
}

#[test]
fn a_handle_names_the_type_the_reply_gave() {
    for mime in ["image/jpeg", "image/webp"] {
        let store = ImageHandles::default();
        let reply = json!({"outcome": "completed", "image": {"image_id": "image-1", "mime": mime, "data_b64": "AAECAw=="}});
        let handle = store.mint(&reply, &capture("scope", 0)).unwrap();
        let answer = store.resolve_for_test(&handle, &["scope"], 0).unwrap();
        let (head, image) = split_resolve(&answer.body);
        assert_eq!(head["content_type"], mime);
        assert_eq!(image, [0u8, 1, 2, 3]);
    }
}

/// A capture made on a route with a scope stamp leaves the handle beside the
/// image. The store is the same one `image.resolve` reads.
#[test]
fn a_capture_reply_carries_a_handle_its_bytes_resolve_by() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(cerebellum_core::health::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    let facts = crate::AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "conversation".to_string()),
        Some(subc_protocol::Principal::Reserved {
            module_id: "cerebellum".to_owned(),
        }),
        None,
        None,
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".to_owned(),
        },
    )
    .with_scope(Some(
        subc_protocol::scope::ScopeStamp::new(
            subc_protocol::Principal::Reserved {
                module_id: "prefrontal".to_owned(),
            },
            "head-scope",
            1,
            subc_protocol::scope::ScopeKind::Head,
        )
        .with_owner_authorized(true),
    ));
    let (mut reply, bytes) = png(5, 32);
    mint_reply(&planes, &facts, super::ReplyPlane::OwnBrowser, &mut reply);
    let handle = reply["image_handle"].as_str().unwrap().to_owned();
    let answer = planes
        .image_handles
        .resolve_for_test(&handle, &["head-scope"], wall_clock_ms());
    let answer = answer.unwrap();
    let (_, image) = split_resolve(&answer.body);
    assert_eq!(image, bytes.as_slice());
}

/// Without a scope stamp nothing could ever resolve the bytes, so the reply
/// omits the field and the store holds nothing.
#[test]
fn a_capture_on_an_unstamped_route_mints_no_handle() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(cerebellum_core::health::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    let facts = crate::AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "conversation".to_string()),
        Some(subc_protocol::Principal::Reserved {
            module_id: "cerebellum".to_owned(),
        }),
        None,
        None,
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".to_owned(),
        },
    );
    let mut reply = json!({"image": {"mime": "image/png", "data_b64": "AAECAw=="}});
    let before = reply.clone();
    mint_reply(&planes, &facts, super::ReplyPlane::OwnBrowser, &mut reply);
    assert_eq!(reply, before);
    assert_eq!(planes.image_handles.held(), 0);
}

/// A conversation's handles go when its last route closes, however long their
/// 15 minutes would have lasted: the bytes were for that conversation's work.
#[test]
fn ending_a_conversation_drops_its_handles() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(cerebellum_core::health::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    let (reply, _) = png(6, 8);
    let kept = planes
        .image_handles
        .mint(
            &reply,
            &Capture {
                conversation_key: "another-conversation".to_owned(),
                ..capture("scope", wall_clock_ms())
            },
        )
        .unwrap();
    let dropped = planes
        .image_handles
        .mint(
            &reply,
            &Capture {
                conversation_key: "conversation".to_owned(),
                ..capture("scope", wall_clock_ms())
            },
        )
        .unwrap();
    planes.image_handles.end_conversation("conversation");
    assert!(planes
        .image_handles
        .resolve_for_test(&dropped, &["scope"], wall_clock_ms())
        .is_none());
    assert!(planes
        .image_handles
        .resolve_for_test(&kept, &["scope"], wall_clock_ms())
        .is_some());
    assert_eq!(planes.image_handles.held(), 1);
}

fn linked_capture() -> (
    Planes,
    crate::AcceptedBindFacts,
    subc_protocol::scope::ScopeStamp,
) {
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    use subc_protocol::{BindIdentity, Principal, RouteTarget};

    let planes = Planes::with_browser_config_journaling(
        Arc::new(cerebellum_core::health::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    let reserved = |module_id: &str| Principal::Reserved {
        module_id: module_id.into(),
    };
    let head_stamp = ScopeStamp::new(reserved("prefrontal"), "image-head", 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some("image-agent".into())));
    let tool_facts = |module| {
        crate::AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "image-session"),
            Some(reserved(module)),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
    };
    let head = tool_facts("thalamus-harness").with_scope(Some(head_stamp.clone()));
    planes
        .scopes
        .note_bind(&head_stamp, Some(&head.identity.conversation_key));
    let run = tool_facts("basal")
        .with_scope(Some(ScopeStamp::new(
            reserved("prefrontal"),
            "image-run",
            1,
            ScopeKind::Ephemeral,
        )))
        .with_codemode_head(&head);
    (planes, run, head_stamp)
}

#[tokio::test]
async fn a_person_browser_capture_without_site_proof_cannot_issue_a_handle() {
    let (planes, run, _) = linked_capture();
    let (mut reply, _) = png(5, 32);
    mint_reply(&planes, &run, super::ReplyPlane::PersonBrowser, &mut reply);
    assert!(reply.get("image_handle").is_none());
    assert_eq!(planes.image_handles.held(), 0);
    mint_reply(&planes, &run, super::ReplyPlane::OwnBrowser, &mut reply);
    assert!(reply["image_handle"].is_string());
    assert_eq!(planes.image_handles.held(), 1);
}

#[tokio::test]
async fn capture_minted_after_ended_head_cannot_resolve_without_purge() {
    let (planes, run, head) = linked_capture();
    planes
        .scopes
        .record_capture_end(&ScopeKey::from_stamp(&head));
    let (mut reply, _) = png(5, 32);
    mint_reply(&planes, &run, super::ReplyPlane::OwnBrowser, &mut reply);
    let handle = reply["image_handle"].as_str().unwrap();
    let (writer, mut outgoing) = tokio::sync::mpsc::channel(8);
    assert!(planes.scopes.control.connect(&writer));
    assert!(planes
        .image_handles
        .resolve_live(
            handle,
            &crate::broker_scopes::Requested {
                scope: ScopeKey::from_stamp(run.scope.as_ref().unwrap()),
                parent: Some(ScopeKey::from_stamp(&head)),
            },
            &planes.scopes,
            None
        )
        .await
        .is_none());
    assert!(
        outgoing.try_recv().is_err(),
        "a known dead head must not trigger a describe"
    );
    assert_eq!(
        planes.image_handles.held(),
        1,
        "refusal must not rely on freeing memory"
    );
}

/// The published limit: 4 MiB minus a 64 KiB allowance, which is the model-call broker's
/// `MAX_REFERENCE_IMAGE_BYTES`. A change here changes what the broker's guard
/// accepts, so it is pinned to the number, not to the arithmetic.
#[test]
fn the_mint_limit_is_the_published_number() {
    assert_eq!(IMAGE_HANDLE_MAX_BYTES, 4_128_768);
    assert_eq!(IMAGE_HANDLE_MAX_BYTES, 4 * 1024 * 1024 - 64 * 1024);
}

/// The largest image a handle is minted for resolves in a reply the daemon
/// will carry, head and frame header included; one byte more mints nothing.
#[test]
fn the_largest_resolvable_image_fits_one_reply_frame() {
    let store = ImageHandles::default();
    let (reply, bytes) = png(1, IMAGE_HANDLE_MAX_BYTES);
    assert_eq!(bytes.len(), IMAGE_HANDLE_MAX_BYTES);
    let handle = store
        .mint(&reply, &capture("scope", 100))
        .expect("the largest allowed image mints");
    let answer = store.resolve_for_test(&handle, &["scope"], 100).unwrap();
    assert!(
        answer.body.len() <= MAX_RESOLVE_BODY_BYTES,
        "a resolve body of {} bytes leaves no room for the frame header",
        answer.body.len()
    );
    // The whole delivered frame, header included, is what the daemon counts.
    let frame = subc_protocol::Frame::build(
        subc_protocol::FrameType::Response,
        subc_protocol::Flags::new(true, subc_protocol::Priority::Interactive, false),
        9,
        1,
        11,
        answer.body,
    )
    .unwrap();
    let mut wire = frame.header.encode().to_vec();
    wire.extend_from_slice(&frame.body);
    assert!(
        wire.len() <= 4 * 1024 * 1024,
        "a {}-byte frame exceeds the daemon's 4 MiB cap",
        wire.len()
    );
    let body = frame.body.clone();
    let (_, image) = split_resolve(&body);
    assert_eq!(image.len(), IMAGE_HANDLE_MAX_BYTES);
}

#[test]
fn an_image_one_byte_over_the_limit_gets_no_handle() {
    let store = ImageHandles::default();
    let (reply, _) = png(1, IMAGE_HANDLE_MAX_BYTES + 1);
    assert_eq!(store.mint(&reply, &capture("scope", 0)), None);
    assert_eq!(store.held(), 0);
}

/// The contract document quotes the mint limit, and the broker's guard is built on
/// the same number, so the doc's number and the code's must not drift apart.
#[test]
fn the_contract_document_quotes_the_mint_limit() {
    let doc = include_str!("../../../../docs/contracts/image-resolve-v2.md");
    // The document bolds the limit as `**4,128,768 bytes**`; every bolded
    // pass that ends in "bytes" must name the constant.
    let quoted: Vec<usize> = doc
        .split("**")
        .filter(|part| part.trim_end().ends_with(" bytes"))
        .map(|part| {
            part.chars()
                .filter(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .expect("a bolded byte count is a number")
        })
        .collect();
    assert!(
        quoted.contains(&IMAGE_HANDLE_MAX_BYTES),
        "the document must quote {IMAGE_HANDLE_MAX_BYTES} bytes: {quoted:?}"
    );
    // The derivation it spells out must also hold, and it must name the value
    // the broker keeps so a reader can see the two agree.
    assert!(doc.contains("4,194,304") && doc.contains("65,536"));
    assert!(doc.contains("MAX_REFERENCE_IMAGE_BYTES"));
}

/// The bytes are released only if the entry still names exactly the scope the
/// daemon confirmed. An entry whose owner is now spelled the retired way is a
/// different scope, even though lifecycle matching reads the two as one.
#[tokio::test]
async fn the_final_read_compares_the_owner_as_spelled() {
    let store = ImageHandles::default();
    let scopes = crate::scope_watch::ScopeRevocation::default();
    let (reply, _) = png(9, 16);
    let handle = store
        .mint(&reply, &capture("exact-scope", wall_clock_ms()))
        .unwrap();
    let (writer, mut sent) = tokio::sync::mpsc::channel(4);
    assert!(scopes.control.connect(&writer));
    let respond = async {
        let frame = sent.recv().await.unwrap();
        // While the describe is outstanding, the held entry changes owner
        // spelling; only a handle collision could do this in production.
        store.lock().entries.get_mut(&handle).unwrap().scope.owner =
            subc_protocol::Principal::Reserved {
                module_id: "prefrontal-core".into(),
            };
        let stamp = subc_protocol::scope::ScopeStamp::new(
            subc_protocol::Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "exact-scope",
            1,
            subc_protocol::scope::ScopeKind::Head,
        )
        .with_owner_authorized(true)
        .with_attributes(
            subc_protocol::scope::ScopeAttributes::new().with_agent_id(Some("image-agent".into())),
        );
        assert!(scopes.control.deliver(
            frame.header.corr,
            crate::scope_watch::ControlAnswer::Response(json!({
                "op":"scope.describe", "status":"live", "scope_epoch":1,
                "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
                "scope": stamp,
            }))
        ));
    };
    let request = crate::broker_scopes::Requested {
        scope: capture("exact-scope", 0).scope,
        parent: None,
    };
    let (resolved, ()) = tokio::join!(
        store.resolve_live(&handle, &request, &scopes, None),
        respond
    );
    assert!(
        resolved.is_none(),
        "the bytes of a differently spelled owner's scope were released"
    );
    assert_eq!(store.held(), 1);
}
