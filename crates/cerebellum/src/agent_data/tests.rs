use super::*;
use crate::{
    private_content::{ReplyPlane, Retention},
    HealthState,
};
use sha2::{Digest, Sha256};
use std::time::Duration;
use subc_protocol::{FrameType, Principal, RouteTarget};

mod archive;
mod archive_recorder;
mod carried_streams;
mod fixture_replay;
mod floor;
mod image_handles;
mod released;
pub(crate) mod released_admission;
mod released_withdrawal;
mod route_matrix;
mod schema;
mod serve;
mod store_matrix;
mod versions;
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

#[derive(Default)]
struct FakeDoor {
    streams: Mutex<BTreeMap<String, Vec<u8>>>,
    sealed: Mutex<BTreeMap<String, Value>>,
    calls: Mutex<Vec<(String, Value)>>,
    cut_pages: Mutex<BTreeMap<usize, Result<Value, ErrorBody>>>,
    /// Replaces the reply to a plain `session.read` (no `cutId`) at an offset.
    plain_pages: Mutex<BTreeMap<usize, Result<Value, ErrorBody>>>,
    /// Overrides the digest index independently of the bytes served to reads.
    digest_reply: Mutex<Option<Result<Value, ErrorBody>>>,
    /// Untyped response bodies to exercise the session door's wire decoder.
    raw_replies: Mutex<BTreeMap<&'static str, Vec<u8>>>,
    read_delay: Mutex<Duration>,
    /// The next `session.admit` stores its bytes, but its reply is lost.
    lose_admit_reply: std::sync::atomic::AtomicBool,
}

fn digest_reply(bytes: &[u8]) -> Value {
    json!({
        "end":bytes.len(),"digest":door::hex(&Sha256::digest(bytes)),"floor":0,
        // The carried reader compares at end and does not use this state.
        "midstate":{
            "chaining":"6a09e667bb67ae853c6ef372a54ff53a510e527f9b05688c1f83d9ab5be0cd19",
            "tail":"",
        },
    })
}

impl door::Door for FakeDoor {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> crate::login_capture::vault::BoxFuture<'a, Result<Value, ErrorBody>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((method.into(), params.clone()));
            if method.starts_with("cut.") {
                return Err(error(
                    RefusalCode::CallerForbidden,
                    "only entorhinal may call cut.*",
                ));
            }
            let session = params["sessionRef"].as_str().unwrap();
            if matches!(method, "session.digest" | "session.read") {
                let delay = *self.read_delay.lock().unwrap();
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
            }
            if let Some(raw) = self.raw_replies.lock().unwrap().get(method) {
                return door::decode_result(method, &params, raw);
            }
            let mut streams = self.streams.lock().unwrap();
            if method == "session.digest" {
                if let Some(reply) = self.digest_reply.lock().unwrap().as_ref() {
                    return reply.clone();
                }
                let end = usize::try_from(params["end"].as_u64().unwrap()).unwrap();
                let bytes = streams
                    .get(session)
                    .and_then(|bytes| bytes.get(..end))
                    .ok_or_else(|| refusal("offset_out_of_range"))?;
                return Ok(digest_reply(bytes));
            }
            let bytes = streams.entry(session.into()).or_default();
            match method {
                "session.admit" => {
                    let offset = params["fromOffset"].as_u64().unwrap() as usize;
                    if offset != bytes.len() {
                        return Err(detailed(
                            RefusalCode::Unknown("offset_mismatch".into()),
                            "offset differs",
                            json!({"expectedOffset":bytes.len()}),
                        ));
                    }
                    bytes.extend(door::unhex(params["bytes"].as_str().unwrap()).unwrap());
                    if self
                        .lose_admit_reply
                        .swap(false, std::sync::atomic::Ordering::Relaxed)
                    {
                        return Err(unavailable("the connection ended"));
                    }
                    Ok(json!({"durableOffset":bytes.len()}))
                }
                // Backup and Restore answers so when nobody has cloud backup.
                "session.cover" => Ok(json!({
                    "durableOffset":bytes.len(),"cloudOffset":0,"cloudBackup":false,
                })),
                "session.read" => {
                    let offset = params["fromOffset"].as_u64().unwrap() as usize;
                    let limit = params["limit"].as_u64().unwrap() as usize;
                    let (stream_end, digest) = if let Some(cut) = params["cutId"].as_str() {
                        if let Some(page) = self.cut_pages.lock().unwrap().get(&offset) {
                            return page.clone();
                        }
                        let sealed = self.sealed.lock().unwrap();
                        let items = sealed
                            .get(cut)
                            .ok_or_else(|| refusal("cut_not_published"))?;
                        let item = items
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|item| item["sessionRef"] == session && item["stream"] == STREAM)
                            .ok_or_else(|| refusal("cut_item_missing"))?;
                        (
                            item["endOffset"].as_u64().unwrap() as usize,
                            item["digest"].clone(),
                        )
                    } else {
                        if let Some(page) = self.plain_pages.lock().unwrap().get(&offset) {
                            return page.clone();
                        }
                        (bytes.len(), json!(door::hex(&Sha256::digest(&*bytes))))
                    };
                    let end = (offset + limit).min(stream_end);
                    Ok(json!({
                        "fromOffset": offset, "endOffset": end, "streamEnd": stream_end,
                        "digest": digest, "bytes": door::hex(&bytes[offset..end]),
                    }))
                }
                _ => panic!("unexpected door operation {method}"),
            }
        })
    }
}

fn planes(door: &Arc<FakeDoor>) -> Planes {
    let planes = Planes::new(Arc::new(HealthState::new()));
    planes.agent_data.set_door(door.clone());
    planes
}

fn durable_planes(scratch: &Scratch, door: &Arc<FakeDoor>) -> Planes {
    let mut planes = planes(door);
    let participant = Participant::with_data_home(Some(&scratch.0));
    *participant.waiting.lock().unwrap() = waiting::Source::Isolated;
    participant.set_door(door.clone());
    participant.publish_view_at_start(&planes.private_content);
    planes.agent_data = Arc::new(participant);
    planes
}

fn params() -> Value {
    json!({"refs":[{"ref_kind":"agent","ref":AGENT}],"cutId":CUT})
}

fn facts(module: &str) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "agent-data"),
        Some(Principal::Reserved {
            module_id: module.into(),
        }),
        None,
        None,
        &RouteTarget::InternalService {
            module_id: "cerebellum".into(),
            service_id: "agent-data".into(),
        },
    )
}

async fn wire(planes: &Planes, caller: AcceptedBindFacts, body: Value) -> (FrameType, Value) {
    planes.routes.insert(10, 1, caller);
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        10,
        1,
        1,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    crate::handle_route_request(frame, &tx, planes)
        .await
        .unwrap();
    let frame = rx.recv().await.unwrap();
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

async fn call(planes: &Planes, method: &str, params: Value) -> Value {
    let (ty, reply) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":method,"params":params}),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{method}: {reply}");
    let result = reply
        .get("result")
        .expect("success must be wrapped")
        .clone();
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

fn seal(door: &FakeDoor, id: &str, prepared: &Value) {
    door.sealed
        .lock()
        .unwrap()
        .insert(id.into(), prepared["items"].clone());
}

fn refusal(code: &str) -> ErrorBody {
    serde_json::from_value(json!({"code":code,"message":"test door refusal"})).unwrap()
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
    let (ty, reply) = wire(
        &receiver,
        facts("entorhinal"),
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
        let state = participant.agent_data.state.lock().await;
        let cut = &state.document.cuts[CUT];
        assert!(cut.payloads.is_empty() && cut.refs.is_none());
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
async fn move_back_keeps_local_labels_and_the_prepared_snapshot() {
    use crate::private_content_marks_tests::head_stamp;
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
    let (ty, e) = wire(
        &source,
        facts("entorhinal"),
        json!({"method":"agent_data.activate","params":params()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "invalid_state");
    assert_eq!(e["detail"]["step"], "exported");
    std::fs::write(&path, b"unreadable").unwrap();
    let (ty, e) = wire(
        &source,
        facts("entorhinal"),
        json!({"method":"agent_data.describe","params":{}}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "unavailable");
    // The checkpoint holds labels that activated moves made effective, so
    // while it can't be read no query is cleared, until a request reads it.
    let unmarked = |planes: &Planes| {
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
        let open = || {
            Arc::new(Participant {
                path: Some(path.clone()),
                ..Participant::in_memory()
            })
        };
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

#[tokio::test]
async fn abort_unknown_cut_prevents_delayed_prepare_and_status_names_aborted() {
    let door = Arc::new(FakeDoor::default());
    let planes = planes(&door);
    call(&planes, "agent_data.abort", params()).await;
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"aborted"})
    );
    let (ty, e) = wire(
        &planes,
        facts("entorhinal"),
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
    let (ty, e) = wire(
        &source,
        facts("entorhinal"),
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
    let (ty, refusal) = wire(
        &source,
        facts("entorhinal"),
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
    let (ty, e) = wire(
        &receiver,
        facts("entorhinal"),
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
    let sums = include_str!("../../tests/vectors/agent-data-requests-v1/SHA256SUMS");
    for (name, bytes) in [
        (
            "new-format.json",
            include_str!("../../tests/vectors/agent-data-requests-v1/new-format.json"),
        ),
        (
            "old-format.json",
            include_str!("../../tests/vectors/agent-data-requests-v1/old-format.json"),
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
