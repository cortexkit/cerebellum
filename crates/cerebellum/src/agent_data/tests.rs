use super::write_context::{Failure, WriteContext};
use super::*;
use crate::{
    private_content::{PrivateContent, ReplyPlane, Retention, Source},
    AcceptedBindFacts, Frame, HealthState, ModuleError, Planes,
};
use cortexkit_role_agent_data::{
    errors::{ErrorBody, RefusalCode},
    request::Request,
    Op,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use subc_protocol::{FrameType, Principal, RouteTarget};

mod archive_recorder;
mod carried_streams;
mod fixture_replay;
mod image_handles;
mod released;
pub(crate) mod released_admission;
mod released_withdrawal;
mod route_matrix;
mod serve;
mod store_matrix;
mod writer;
mod writer_goldens;

const CUT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const AGENT: &str = "agent-x";

/// Remove precisely the participant's role and capability for historical HELLO
/// comparisons. The current HELLO keeps separate full-byte pins.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn without_agent_data(current: &Value) -> Value {
    let mut previous = current.clone();
    let roles = previous["provides"].as_array_mut().unwrap();
    let index = roles
        .iter()
        .position(|role| role["service_id"] == "agent-data")
        .unwrap();
    let removed = roles.remove(index);
    assert_eq!(
        removed,
        json!({"role":"internal_service","service_id":"agent-data","transport":"bulk","agent_facing":false,"operations":Op::ALL.into_iter().map(|op|op.method()).collect::<Vec<_>>()})
    );
    let provides = previous["capabilities"]["provides"].as_array_mut().unwrap();
    let index = provides
        .iter()
        .position(|cap| cap == "agent-data/v1")
        .unwrap();
    provides.remove(index);
    assert!(!provides.iter().any(|cap| cap == "agent-data/v1"));
    previous
}

pub(super) struct Scratch(pub(super) cortexkit_test_support::ScratchDir);
impl Scratch {
    pub(super) fn new() -> Self {
        // The build cache can be a Windows junction. Keep test data outside
        // it and apply the same private-directory checks as a real move.
        let home = cortexkit_test_support::ScratchDir::new("agent-data");
        cerebellum_core::private_fs::create_dir_all(home.path()).unwrap();
        Self(home)
    }
}

use super::test_fixture::{call, facts, params, wire, FakeDoor};

fn planes(door: &Arc<FakeDoor>) -> Planes {
    let planes = Planes::new(Arc::new(HealthState::new()));
    planes.agent_data.set_door(door.clone());
    planes
}

fn durable_planes(scratch: &Scratch, door: &Arc<FakeDoor>) -> Planes {
    let mut planes = planes(door);
    let participant = Participant::at(&scratch.0);
    participant.use_isolated_waiting_for_test();
    participant.set_door(door.clone());
    participant.publish_view_at_start(&planes.private_content);
    planes.agent_data = Arc::new(participant);
    planes
}

fn seal(door: &FakeDoor, id: &str, prepared: &Value) {
    door.sealed
        .lock()
        .unwrap()
        .insert(id.into(), prepared["items"].clone());
}

async fn op_refusal(planes: &Planes, op: Op) -> ErrorBody {
    let (ty, body) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":op.method(),"params":params()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{}: {body}", op.method());
    let refusal: ErrorBody = serde_json::from_value(body).unwrap();
    assert!(
        cortexkit_role_agent_data::errors::allowed_refusals(op).contains(&refusal.code),
        "{} cannot refuse with {}",
        op.method(),
        refusal.code,
    );
    refusal
}

/// The answer every query gets while it may not be cleared.
fn closed_answer() -> Value {
    json!({"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]})
}

/// What the label store answers now for a session of `agent` with no marks
/// of its own.
fn answer_for(planes: &Planes, agent: &str) -> Value {
    planes.private_content.answer_exact_at(
        &crate::private_content_marks_tests::head_stamp("probe", agent),
        crate::wall_clock_ms(),
    )
}

#[tokio::test]
async fn round_trip_through_engram_preserves_marks_and_release_keeps_source_copy() {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    let receiver = planes(&door);
    let stamp = subc_protocol::scope::ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        "old-scope",
        1,
        subc_protocol::scope::ScopeKind::Head,
    )
    .with_attributes(
        subc_protocol::scope::ScopeAttributes::new().with_agent_id(Some(AGENT.into())),
    );
    let marked = facts("prefrontal").with_scope(Some(stamp));
    crate::private_content::mark_delivered(
        &source,
        &marked,
        ReplyPlane::PersonBrowser,
        &json!({"state_text":"private text never exported"}),
    )
    .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    assert_eq!(prepared["items"][0]["ref_kind"], "agent");
    assert_eq!(prepared["items"][0]["frozen"], false);
    let bytes = door
        .streams
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        r#"{"v":1,"agent_id":"agent-x","sources":["person_browser"]}"#
    );
    call(&source, "agent_data.export", params()).await;
    seal(&door, CUT, &prepared);
    let imported = call(&receiver, "agent_data.import", params()).await;
    assert_eq!(
        imported["items"][0]["digest"],
        prepared["items"][0]["digest"]
    );
    assert!(receiver.private_content.export_agent(AGENT).is_empty());
    let before = door.calls.lock().unwrap().len();
    assert_eq!(
        call(&receiver, "agent_data.activate", params()).await,
        json!({})
    );
    assert_eq!(
        door.calls.lock().unwrap().len(),
        before,
        "activation does not read the stream again"
    );
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser])
    );
    let mut release = params();
    release["holder"] = json!("02020202020202020202020202020202");
    release["holderBox"] = json!("0123456789abcdef0123456789abcdef");
    assert_eq!(
        call(&source, "agent_data.release", release.clone()).await,
        json!({"enforced":true})
    );
    assert_eq!(
        source.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser])
    );
    assert_eq!(
        call(&source, "agent_data.release", release.clone()).await,
        json!({"enforced":true})
    );
    release["holder"] = json!("03030303030303030303030303030303");
    let (ty, e) = wire(
        &source,
        facts("entorhinal"),
        json!({"method":"agent_data.release","params":release}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "id_reused");
    // A finished cut keeps only its step and saved replies: no later op reads
    // its snapshot or ref set, and repeats still get their first replies.
    for participant in [&source, &receiver] {
        assert!(participant.agent_data.cut_is_compact_for_test(CUT).await);
    }
    assert_eq!(
        call(&source, "agent_data.prepare", params()).await,
        prepared
    );
    assert_eq!(
        call(&receiver, "agent_data.import", params()).await,
        imported
    );
}

#[tokio::test]
async fn admission_and_strict_envelope_precede_any_state_or_door_access() {
    let door = Arc::new(FakeDoor::default());
    let planes = planes(&door);
    for module in ["prefrontal", "broca", "cingulate", "callosum", "cerebellum"] {
        // Call the internal handler directly to verify its own admission even
        // when a caller bypasses the daemon's earlier bind rejection.
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            10,
            1,
            1,
            b"not-json".to_vec(),
        )
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        handle(&frame, &tx, &facts(module), &planes).await.unwrap();
        let frame = rx.recv().await.unwrap();
        assert_eq!(frame.header.ty, FrameType::Error);
        assert_eq!(
            serde_json::from_slice::<Value>(&frame.body).unwrap()["code"],
            "caller_forbidden"
        );
    }
    let (ty, e) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.describe","params":{},"extra":true}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "invalid_request");
    let (ty, e) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.prepare","params":{"refs":params()["refs"],"cutId":"BAD"}}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "invalid_request");
    assert!(door.calls.lock().unwrap().is_empty());
}

fn pinned_release_vector_file(name: &str, sha256: &str) -> Value {
    let bytes = cortexkit_role_agent_data::vectors::file(name).unwrap();
    assert_eq!(
        door::hex(&Sha256::digest(bytes.as_bytes())),
        sha256,
        "{name}"
    );
    serde_json::from_str(bytes).unwrap()
}

#[tokio::test]
async fn release_vectors_validate_before_save_and_compare_holder_box_after_restart() {
    let requests = pinned_release_vector_file(
        "requests.json",
        "a791ae30a9cf2d1957758cef2b507791a491bf3f3873c4bce15cbde4b3a54086",
    );
    let replies = pinned_release_vector_file(
        "replies.json",
        "674456a4bdcdc7fa7022366bb72fc7ac2dae57b0df6e324996e8aa10d932aa74",
    );
    let method = "agent_data.release";
    let adapt = |section: &str, name: &str| {
        let mut sample = requests[section]
            .as_array()
            .unwrap()
            .iter()
            .find(|sample| sample["name"] == name)
            .unwrap()
            .clone();
        assert_eq!(sample["method"], method);
        // The published samples use other participants' ref kinds.
        sample["params"]["refs"] = params()["refs"].clone();
        sample
    };
    let legacy = adapt("requests", "release names the new holder");
    let boxed = adapt("requests", "release names the new holder with a box id");
    let malformed = adapt("refused", "release with malformed holderBox");
    let expected = &replies["replies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|sample| sample["method"] == method && sample["reply"]["enforced"] == true)
        .unwrap()["reply"];
    let mut changed = boxed["params"].clone();
    changed["holderBox"] = json!("fedcba9876543210fedcba9876543210");
    let cut_id = legacy["params"]["cutId"].as_str().unwrap();
    let cut = json!({"cutId":cut_id,"refs":params()["refs"]});

    for (release, conflicts) in [
        (&legacy["params"], &[&boxed["params"]][..]),
        (&boxed["params"], &[&legacy["params"], &changed][..]),
    ] {
        let scratch = Scratch::new();
        let path = scratch.0.join("cuts.json");
        let open = || Arc::new(Participant::at_checkpoint_for_test(path.clone(), false));
        let mut source = Planes::new(Arc::new(HealthState::new()));
        source.agent_data = open();
        call(&source, "agent_data.prepare", cut.clone()).await;
        call(&source, "agent_data.export", cut.clone()).await;
        let before = std::fs::read(&path).unwrap();
        let (ty, refusal) = wire(
            &source,
            facts("entorhinal"),
            json!({"method":method,"params":malformed["params"]}),
        )
        .await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(refusal["code"], malformed["code"]);
        assert!(refusal["message"].as_str().unwrap().contains("holderBox"));
        assert_eq!(std::fs::read(&path).unwrap(), before);

        assert_eq!(&call(&source, method, release.clone()).await, expected);
        let saved = std::fs::read(&path).unwrap();
        let checkpoint: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(checkpoint["format_version"], 2);
        // A request without holderBox must keep the old v1 shape, with no null field.
        assert_eq!(
            checkpoint["cuts"][cut_id]["replies"][method],
            json!({"request":release,"reply":expected})
        );

        source.agent_data = open();
        assert_eq!(&call(&source, method, release.clone()).await, expected);
        for repeat in conflicts {
            let (ty, refusal) = wire(
                &source,
                facts("entorhinal"),
                json!({"method":method,"params":repeat}),
            )
            .await;
            assert_eq!(ty, FrameType::Error, "{release} repeated as {repeat}");
            assert_eq!(refusal["code"], "id_reused");
        }
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
}
