use super::test_fixture::{digest_reply, params, refusal, FakeDoor};
use super::*;
use crate::private_content::Retention;
use sha2::{Digest, Sha256};
use std::time::Duration;
use subc_protocol::FrameType;

mod archive;
mod carried_streams;
mod floor;
mod schema;
mod serve;
mod store_matrix;
mod versions;

struct Stores {
    agent_data: Arc<Participant>,
    private_content: Arc<PrivateContent>,
}

impl Stores {
    fn new() -> Self {
        Self {
            agent_data: Arc::new(Participant::in_memory()),
            private_content: Arc::new(PrivateContent::in_memory()),
        }
    }
}

async fn invoke(stores: &Stores, body: Value) -> (FrameType, Value) {
    let method = body["method"].as_str().expect("fixture method");
    let outcome = match Request::decode(method, &body["params"]) {
        Ok(request) => {
            stores
                .agent_data
                .handle(
                    &stores.private_content,
                    request,
                    WriteContext::capture(None),
                )
                .await
        }
        Err(error) => Err(Failure::Refusal(error)),
    };
    match outcome {
        Ok(reply) => (FrameType::Response, json!({"result":reply})),
        Err(Failure::Refusal(error)) => (FrameType::Error, serde_json::to_value(error).unwrap()),
        Err(Failure::Silent) => panic!("unexpected silent result from direct participant call"),
    }
}

async fn call(stores: &Stores, method: &str, params: Value) -> Value {
    let request = Request::decode(method, &params).unwrap();
    let result = stores
        .agent_data
        .handle(
            &stores.private_content,
            request,
            WriteContext::capture(None),
        )
        .await
        .unwrap_or_else(|e| panic!("{method}: {e:?}"));
    use cortexkit_role_agent_data as contract;
    macro_rules! check {
        ($ty:ty) => {
            serde_json::from_value::<$ty>(result.clone()).map(|_| ())
        };
    }
    match Op::from_method(method).unwrap() {
        Op::Describe => check!(contract::describe::DescribeReply),
        Op::Busy => check!(contract::busy::BusyReply),
        Op::Status => check!(contract::status::StatusReply),
        Op::Prepare => check!(contract::prepare::PrepareReply),
        Op::Export => check!(contract::export::ExportReply),
        Op::Diverged => check!(contract::diverged::DivergedReply),
        Op::Import => check!(contract::import::ImportReply),
        Op::Activate | Op::Abort => check!(contract::EmptyReply),
        Op::Release => check!(contract::release::ReleaseReply),
    }
    .unwrap_or_else(|e| panic!("{method} violated reply contract: {e}"));
    result
}

const CUT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const AGENT: &str = "agent-x";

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

fn planes(door: &Arc<FakeDoor>) -> Stores {
    let planes = Stores::new();
    planes.agent_data.set_door(door.clone());
    planes
}

fn durable_planes(scratch: &Scratch, door: &Arc<FakeDoor>) -> Stores {
    let mut planes = planes(door);
    let participant = Participant::with_data_home(Some(&scratch.0));
    *participant.waiting.lock().unwrap() = waiting::Source::Isolated;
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

fn pinned_release_vector_file(name: &str, sha256: &str) -> Value {
    let bytes = cortexkit_role_agent_data::vectors::file(name).unwrap();
    assert_eq!(
        door::hex(&Sha256::digest(bytes.as_bytes())),
        sha256,
        "{name}"
    );
    serde_json::from_str(bytes).unwrap()
}

/// The answer every query gets while it may not be cleared.
fn closed_answer() -> Value {
    json!({"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]})
}

/// What the label store answers now for a session of `agent` with no marks
/// of its own.
fn answer_for(planes: &Stores, agent: &str) -> Value {
    planes.private_content.answer_exact_at(
        &crate::for_tests::head_stamp("probe", agent),
        crate::wall_clock_ms(),
    )
}

#[test]
fn production_startup_creates_private_backup_directory_without_touching_existing_one() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new();
    let directory = scratch.0.join("cortexkit/cerebellum/agent-data");
    assert!(!directory.exists());

    Participant::with_data_home(Some(&scratch.0));
    assert!(directory.is_dir(), "startup did not create {directory:?}");
    assert!(directory.read_dir().unwrap().next().is_none());
    #[cfg(unix)]
    assert_eq!(
        directory.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );

    let existing_record = directory.join("existing-record");
    std::fs::write(&existing_record, b"keep").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o710)).unwrap();

    Participant::with_data_home(Some(&scratch.0));
    assert_eq!(std::fs::read(&existing_record).unwrap(), b"keep");
    #[cfg(unix)]
    assert_eq!(
        directory.metadata().unwrap().permissions().mode() & 0o777,
        0o710
    );
}

async fn op_refusal(planes: &Stores, op: Op) -> ErrorBody {
    let (ty, body) = invoke(planes, json!({"method":op.method(),"params":params()})).await;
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

mod session_door_refusals {
    use super::*;
    use RefusalCode::{CutNotReady, DigestMismatch, ParticipantFailed};

    async fn check(op: Op, door_error: ErrorBody, expected: Option<RefusalCode>) {
        let door = Arc::new(FakeDoor::default());
        let receiver = planes(&door);
        let code = door_error.code.clone();
        door.cut_pages.lock().unwrap().insert(0, Err(door_error));
        if op == Op::Diverged {
            assert!(
                receiver
                    .private_content
                    .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
                    .await
            );
        }

        if let Some(expected) = expected {
            let refusal = op_refusal(&receiver, op).await;
            assert_eq!(refusal.code, expected, "door refused with {code}");
            if matches!(expected, ParticipantFailed | DigestMismatch) {
                assert_eq!(
                    refusal.detail.unwrap()["reason"],
                    format!("session_door:{code}"),
                );
            }
        } else {
            let reply = call(&receiver, op.method(), params()).await;
            let expected_reply = if op == Op::Import {
                json!({"items":[]})
            } else {
                json!({"refs":[{"state":"at_cut"}]})
            };
            assert_eq!(reply, expected_reply);
        }
        let calls = door.calls.lock().unwrap();
        if op == Op::Diverged {
            assert!(calls.is_empty(), "diverged must not read the door: {code}");
            return;
        }
        assert_eq!(calls.len(), 1, "{}: {code}", op.method());
        assert_eq!(calls[0].0, "session.read", "{}: {code}", op.method());
        assert_eq!(calls[0].1["cutId"], CUT);
        assert_eq!(calls[0].1["fromOffset"], 0);
    }

    macro_rules! case {
        ($code:ident, $import:expr) => {
            mod $code {
                use super::*;

                #[tokio::test]
                async fn import() {
                    check(Op::Import, refusal(stringify!($code)), $import).await;
                }

                #[tokio::test]
                async fn diverged() {
                    check(Op::Diverged, refusal(stringify!($code)), None).await;
                }
            }
        };
    }

    case!(invalid_request, Some(ParticipantFailed));
    case!(caller_forbidden, Some(ParticipantFailed));
    case!(stream_label_too_long, Some(ParticipantFailed));
    case!(record_too_large, Some(ParticipantFailed));
    case!(response_too_large, Some(ParticipantFailed));
    case!(offset_out_of_range, Some(ParticipantFailed));
    case!(below_floor, Some(ParticipantFailed));
    case!(cut_takeover_closed, Some(ParticipantFailed));
    case!(cut_range_not_local, Some(ParticipantFailed));
    case!(verify_failed, Some(DigestMismatch));
    case!(cut_digest_mismatch, Some(DigestMismatch));
    case!(cut_item_missing, None);
    case!(unavailable, Some(CutNotReady));
    case!(lease_unavailable, Some(CutNotReady));
    case!(cut_import_pending, Some(CutNotReady));
    case!(cut_not_published, Some(CutNotReady));
    case!(not_found, Some(CutNotReady));
    case!(unexpected_door_code, Some(CutNotReady));

    #[tokio::test]
    async fn import_transport_failure() {
        check(
            Op::Import,
            unavailable("door connection closed"),
            Some(CutNotReady),
        )
        .await;
    }

    #[tokio::test]
    async fn diverged_transport_failure() {
        check(Op::Diverged, unavailable("door connection closed"), None).await;
    }
}

async fn prepare_paged_cut(door: &Arc<FakeDoor>) -> (String, usize, String) {
    let source = planes(door);
    assert!(
        source
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    let mut prepared = call(&source, Op::Prepare.method(), params()).await;
    let session = prepared["items"][0]["sessionRef"]
        .as_str()
        .unwrap()
        .to_owned();
    let stream_end = 32 * 1024 + 17;
    let digest = {
        let mut streams = door.streams.lock().unwrap();
        let bytes = streams.get_mut(&session).unwrap();
        // Trailing JSON whitespace forces a second page without changing the marks.
        bytes.resize(stream_end, b' ');
        door::hex(&Sha256::digest(bytes))
    };
    prepared["items"][0]["endOffset"] = json!(stream_end);
    prepared["items"][0]["digest"] = json!(digest);
    seal(door, CUT, &prepared);
    door.calls.lock().unwrap().clear();
    (session, stream_end, digest)
}

#[tokio::test]
async fn receivers_read_multipage_cut_only_through_session_door() {
    let door = Arc::new(FakeDoor::default());
    let (session, stream_end, digest) = prepare_paged_cut(&door).await;
    let receiver = planes(&door);
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    let (ty, reply) = invoke(
        &receiver,
        json!({"method":Op::Diverged.method(),"params":params()}),
    )
    .await;
    let calls = vec![
        (
            "session.read".into(),
            json!({"sessionRef":session,"fromOffset":0,"limit":32768,"cutId":CUT}),
        ),
        (
            "session.read".into(),
            json!({"sessionRef":session,"fromOffset":32768,"limit":17,"cutId":CUT}),
        ),
    ];
    assert!(door.calls.lock().unwrap().is_empty());
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply["result"], json!({"refs":[{"state":"at_cut"}]}));

    door.calls.lock().unwrap().clear();
    assert_eq!(
        call(&receiver, Op::Import.method(), params()).await,
        json!({"items":[{"sessionRef":session,"endOffset":stream_end,"digest":digest}]}),
    );
    assert_eq!(
        *door.calls.lock().unwrap(),
        calls,
        "unexpected import calls"
    );
}

#[tokio::test]
async fn late_missing_cut_item_is_not_an_empty_mark_set() {
    let door = Arc::new(FakeDoor::default());
    prepare_paged_cut(&door).await;
    door.cut_pages
        .lock()
        .unwrap()
        .insert(32 * 1024, Err(refusal("cut_item_missing")));
    let receiver = planes(&door);
    let refusal = op_refusal(&receiver, Op::Import).await;
    assert_eq!(refusal.code, RefusalCode::ParticipantFailed);
    assert_eq!(
        refusal.detail.unwrap()["reason"],
        "session_door:cut_item_missing"
    );
    assert!(receiver.private_content.export_agent(AGENT).is_empty());

    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    assert_eq!(
        call(&receiver, Op::Diverged.method(), params()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    let calls = door.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].1["fromOffset"], 32768);
}

#[tokio::test]
async fn receivers_refuse_invalid_cut_pages_without_accepting_marks() {
    let door = Arc::new(FakeDoor::default());
    let (session, stream_end, digest) = prepare_paged_cut(&door).await;
    let receiver = planes(&door);
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
            .await
    );
    let first_page_bytes = door::hex(&door.streams.lock().unwrap()[&session][..32768]);
    for invalid_page in [
        json!({"fromOffset":0,"endOffset":0,"streamEnd":0,
            "digest":door::hex(&Sha256::digest([])),"bytes":""}),
        json!({"fromOffset":0,"endOffset":32768,"streamEnd":256 * 1024 + 1,
            "digest":digest,"bytes":first_page_bytes}),
    ] {
        door.calls.lock().unwrap().clear();
        door.cut_pages.lock().unwrap().insert(0, Ok(invalid_page));
        assert_eq!(
            op_refusal(&receiver, Op::Import).await.code,
            RefusalCode::DigestMismatch
        );
        assert_eq!(
            call(&receiver, Op::Diverged.method(), params()).await,
            json!({"refs":[{"state":"at_cut"}]})
        );
        let calls = door.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls.iter().all(|(_, params)| params["fromOffset"] == 0));
    }
    let good_page = json!({
        "fromOffset":32768,"endOffset":stream_end,"streamEnd":stream_end,
        "digest":digest,"bytes":"20".repeat(17),
    });
    for (field, wrong) in [
        ("fromOffset", json!(32769)),
        ("endOffset", json!(stream_end - 1)),
        ("streamEnd", json!(stream_end + 1)),
        ("digest", json!("different")),
        ("bytes", json!("00".repeat(17))),
    ] {
        let mut page = good_page.clone();
        page[field] = wrong;
        {
            let mut pages = door.cut_pages.lock().unwrap();
            pages.clear();
            pages.insert(32 * 1024, Ok(page));
        }
        assert_eq!(
            op_refusal(&receiver, Op::Import).await.code,
            RefusalCode::DigestMismatch,
            "{field}"
        );
        assert_eq!(
            call(&receiver, Op::Diverged.method(), params()).await,
            json!({"refs":[{"state":"at_cut"}]}),
            "{field}"
        );
    }
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser])
    );
}

#[tokio::test]
async fn receivers_refuse_unreadable_marks_with_incompatible_version() {
    let door = Arc::new(FakeDoor::default());
    let receiver = planes(&door);
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    let bytes = b"not json";
    door.cut_pages.lock().unwrap().insert(
        0,
        Ok(json!({
            "fromOffset":0,"endOffset":bytes.len(),"streamEnd":bytes.len(),
            "digest":door::hex(&Sha256::digest(bytes)),"bytes":door::hex(bytes),
        })),
    );
    assert_eq!(
        op_refusal(&receiver, Op::Import).await.code,
        RefusalCode::IncompatibleVersion
    );
    assert_eq!(
        call(&receiver, Op::Diverged.method(), params()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert_eq!(door.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn move_back_keeps_local_labels_and_the_prepared_snapshot() {
    use crate::for_tests::head_stamp;
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    let receiver = planes(&door);
    let at = crate::wall_clock_ms();
    let stamp = head_stamp("same", AGENT);
    source
        .private_content
        .mark_exact_at(&stamp, Retention::Head, Source::PersonBrowser, at)
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    call(&source, "agent_data.export", params()).await;
    seal(&door, CUT, &prepared);
    let mut next = stamp.clone();
    next.scope_epoch += 1;
    source
        .private_content
        .mark_exact_at(&next, Retention::Head, Source::PersonBrowser, at)
        .await;
    assert_eq!(
        call(&source, "agent_data.diverged", params()).await["refs"][0]["state"],
        "at_cut"
    );
    let expired = head_stamp("expired", AGENT);
    source
        .private_content
        .mark_exact_at(
            &expired,
            Retention::Run,
            Source::DesktopApp,
            at - 24 * 60 * 60 * 1000,
        )
        .await;
    assert_eq!(
        call(&source, "agent_data.diverged", params()).await["refs"][0]["state"],
        "at_cut"
    );
    source
        .private_content
        .mark_exact_at(&next, Retention::Run, Source::DesktopApp, at)
        .await;
    assert_eq!(
        call(&source, "agent_data.diverged", params()).await["refs"][0]["state"],
        "at_cut"
    );
    call(&receiver, "agent_data.import", params()).await;
    assert!(receiver.private_content.export_agent(AGENT).is_empty());
    call(&receiver, "agent_data.activate", params()).await;
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser])
    );
    assert_eq!(
        receiver
            .private_content
            .answer_exact_at(&head_stamp("replacement", AGENT), at)["sources"],
        json!(["person_browser"])
    );
}

#[tokio::test]
async fn unknown_agent_diverged_is_at_cut_without_any_outbound_call() {
    let door = Arc::new(FakeDoor::default());
    let planes = planes(&door);
    assert_eq!(
        call(&planes, "agent_data.diverged", params()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door.calls.lock().unwrap().is_empty());
    assert_eq!(
        call(&planes, "agent_data.busy", json!({"refs":params()["refs"]})).await,
        json!({"refs":[{"state":"idle"}]})
    );
}

#[tokio::test]
async fn unmarked_agent_exports_no_item_and_union_import_never_loses_local_marks() {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    let receiver = planes(&door);
    // No item and no admitted stream: the driver may then skip a receiver
    // without cerebellum, since nothing in the cut could be lost there.
    let prepared = call(&source, "agent_data.prepare", params()).await;
    assert_eq!(prepared["items"], json!([]));
    assert_eq!(
        call(&source, "agent_data.export", params()).await,
        json!({"items":[]})
    );
    assert!(door.streams.lock().unwrap().is_empty());
    seal(&door, CUT, &prepared);
    let fresh = planes(&door);
    assert_eq!(
        call(&fresh, "agent_data.import", params()).await,
        json!({"items":[]})
    );
    assert!(fresh.private_content.export_agent(AGENT).is_empty());
    receiver
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    assert_eq!(
        call(&receiver, "agent_data.diverged", params()).await["refs"][0]["state"],
        "at_cut"
    );
    call(&receiver, "agent_data.import", params()).await;
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp])
    );
    call(&receiver, "agent_data.activate", params()).await;
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp])
    );
}

#[tokio::test]
async fn legacy_scope_marks_ship_only_unattributed_not_scope_refs_or_times() {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    let receiver = planes(&door);
    source
        .private_content
        .mark("legacy-scope", Retention::Head, Source::PersonBrowser)
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);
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
        r#"{"v":1,"agent_id":"agent-x","sources":["unattributed"]}"#
    );
    call(&receiver, "agent_data.import", params()).await;
    assert!(receiver.private_content.export_agent(AGENT).is_empty());
    call(&receiver, "agent_data.activate", params()).await;
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::Unattributed])
    );
}

#[tokio::test]
async fn cut_steps_and_replays_survive_restart_and_checkpoint_failure_is_retryable() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    let door = Arc::new(FakeDoor::default());
    let mut source = planes(&door);
    source.agent_data = Arc::new(Participant {
        path: Some(path.clone()),
        ..Participant::in_memory()
    });
    source.agent_data.set_door(door.clone());
    assert!(!path.exists());
    let prepared = call(&source, "agent_data.prepare", params()).await;
    call(&source, "agent_data.export", params()).await;
    source.agent_data = Arc::new(Participant {
        path: Some(path.clone()),
        ..Participant::in_memory()
    });
    source.agent_data.set_door(door.clone());
    assert_eq!(
        call(&source, "agent_data.prepare", params()).await,
        prepared
    );
    assert_eq!(
        call(&source, "agent_data.status", params()).await,
        json!({"step":"exported"})
    );
    let (ty, e) = invoke(
        &source,
        json!({"method":"agent_data.activate","params":params()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "invalid_state");
    assert_eq!(e["detail"]["step"], "exported");
    std::fs::write(&path, b"unreadable").unwrap();
    let (ty, e) = invoke(&source, json!({"method":"agent_data.describe","params":{}})).await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "unavailable");
    // The checkpoint holds labels that activated moves made effective, so
    // while it can't be read no query is cleared, until a request reads it.
    let unmarked = |planes: &Stores| {
        !planes
            .private_content
            .answer(&["public"], crate::wall_clock_ms())["private_content"]
            .as_bool()
            .unwrap()
    };
    assert!(!unmarked(&source));
    std::fs::remove_file(&path).unwrap();
    call(&source, "agent_data.describe", json!({})).await;
    assert!(unmarked(&source));
}

#[tokio::test]
async fn abort_unknown_cut_prevents_delayed_prepare_and_status_names_aborted() {
    let door = Arc::new(FakeDoor::default());
    let planes = planes(&door);
    call(&planes, "agent_data.abort", params()).await;
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"aborted"})
    );
    let (ty, e) = invoke(
        &planes,
        json!({"method":"agent_data.prepare","params":params()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "invalid_state");
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn failed_prepare_retries_its_original_snapshot_and_checks_admitted_prefix() {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    // A marked agent, so the snapshot has an item to upload and retry.
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    door.lose_admit_reply
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (ty, e) = invoke(
        &source,
        json!({"method":"agent_data.prepare","params":params()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "unavailable");
    source
        .private_content
        .mark("arrived-after-cut", Retention::Head, Source::DesktopApp)
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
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
    assert_eq!(
        prepared["items"][0]["digest"],
        door::hex(&Sha256::digest(
            br#"{"v":1,"agent_id":"agent-x","sources":["person_browser"]}"#
        ))
    );
    assert!(door
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|(m, p)| m == "session.read" && p.get("cutId").is_none()));
    door.streams.lock().unwrap().values_mut().next().unwrap()[0] = b'!';
    let (ty, refusal) = invoke(
        &source,
        json!({"method":"agent_data.export","params":params()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(refusal["code"], "invalid_state");
    assert_eq!(refusal["detail"]["step"], "prepared");
}

#[tokio::test]
async fn import_refuses_corrupt_cut_and_can_stage_with_an_unreadable_local_store() {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    let mut receiver = planes(&door);
    source
        .private_content
        .mark("legacy", Retention::Head, Source::DesktopApp)
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);
    let session = prepared["items"][0]["sessionRef"].as_str().unwrap();
    let original = door.streams.lock().unwrap()[session].clone();
    door.streams.lock().unwrap().get_mut(session).unwrap()[0] = b'!';
    let (ty, e) = invoke(
        &receiver,
        json!({"method":"agent_data.import","params":params()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "digest_mismatch");
    assert!(receiver.private_content.export_agent(AGENT).is_empty());
    *door.streams.lock().unwrap().get_mut(session).unwrap() = original;
    let scratch = Scratch::new();
    let path = scratch.0.join("marks.json");
    std::fs::create_dir(&path).unwrap();
    receiver.private_content = Arc::new(PrivateContent::open_at(path, crate::wall_clock_ms()));
    receiver
        .private_content
        .set_write_deadline(crate::test_support::HANG_GUARD);
    call(&receiver, "agent_data.import", params()).await;
    assert_eq!(
        call(&receiver, "agent_data.status", params()).await,
        json!({"step":"imported"})
    );
    assert_eq!(
        op_refusal(&receiver, Op::Activate).await.code,
        RefusalCode::Unavailable
    );
    assert_eq!(
        call(&receiver, "agent_data.status", params()).await,
        json!({"step":"imported"})
    );
}

#[tokio::test]
async fn pinned_entorhinal_requests_decode_and_agent_ref_adaptations_are_answered() {
    let sums = include_str!("../../../cerebellum/tests/vectors/agent-data-requests-v1/SHA256SUMS");
    for (name, bytes) in [
        (
            "new-format.json",
            include_str!(
                "../../../cerebellum/tests/vectors/agent-data-requests-v1/new-format.json"
            ),
        ),
        (
            "old-format.json",
            include_str!(
                "../../../cerebellum/tests/vectors/agent-data-requests-v1/old-format.json"
            ),
        ),
    ] {
        let expected = sums
            .lines()
            .find_map(|line| {
                let (digest, file) = line.split_once("  ")?;
                (file == name).then_some(digest)
            })
            .unwrap();
        assert_eq!(door::hex(&Sha256::digest(bytes.as_bytes())), expected);
        replay_samples(bytes).await;
    }
}

async fn replay_samples(bytes: &str) {
    let samples: Vec<Value> = serde_json::from_str(bytes).unwrap();
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    let receiver = planes(&door);
    let aborted = planes(&door);
    let mut count = 0;
    for sample in samples {
        let mut request = sample["request"].clone();
        let method = request["method"].as_str().unwrap().to_owned();
        if !method.starts_with("agent_data.") {
            continue;
        }
        Request::decode(&method, &request["params"]).unwrap();
        if let Some(refs) = request
            .get_mut("params")
            .and_then(|p| p.get_mut("refs"))
            .and_then(Value::as_array_mut)
        {
            for r in refs {
                *r = json!({"ref_kind":"agent","ref":AGENT});
            }
        }
        let planes = match sample["side"].as_str().unwrap() {
            "source" => &source,
            "receiver" => &receiver,
            "source-abort" => &aborted,
            _ => unreachable!(),
        };
        let result = call(planes, &method, request["params"].clone()).await;
        if method == "agent_data.prepare" {
            seal(&door, request["params"]["cutId"].as_str().unwrap(), &result);
        }
        count += 1;
    }
    assert_eq!(count, 14);
}
