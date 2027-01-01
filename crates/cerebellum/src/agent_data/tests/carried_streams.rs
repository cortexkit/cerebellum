//! Carried streams (contract §7.11): the driver names this participant's
//! stream exactly, as an earlier computer wrote it, instead of this move's cut
//! carrying it. A source participant writes the stream under `FIRST_CUT`; the
//! receivers below import it under other cut ids, through the wire handler.
//!
//! Late imports and source exports ask a synthetic Entorhinal route whether
//! the agent is waiting. Durable receivers get an explicit `waiting: false`
//! route rather than the isolated participant's local-only answer.

use super::*;
use crate::ability_catalog::{
    reader::{CallError, CatalogReadReply, CatalogReadRoute},
    route::{CatalogOpener, OpenedRoute},
};
use cortexkit_role_agent_data::errors::allowed_refusals;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const FIRST_CUT: &str = "dddddddddddddddddddddddddddddddd";
const LATE_CUT: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const MOVE_CUT: &str = "ffffffffffffffffffffffffffffffff";
const OTHER_AGENT: &str = "agent-y";

/// A synthetic Entorhinal route answering `agent.waiting_for`. An answer
/// without `agent_id` gets the agent asked about.
struct Entorhinal {
    answer: Arc<Mutex<Result<Value, CallError>>>,
    asked: Arc<Mutex<Vec<(String, Value)>>>,
    opens: AtomicUsize,
    unreachable: AtomicBool,
}

impl Entorhinal {
    fn answering(answer: Result<Value, CallError>) -> Arc<Self> {
        Arc::new(Self {
            answer: Arc::new(Mutex::new(answer)),
            asked: Arc::default(),
            opens: AtomicUsize::new(0),
            unreachable: AtomicBool::new(false),
        })
    }

    fn settled() -> Arc<Self> {
        Self::answering(Ok(json!({"agent_id":AGENT,"waiting":false})))
    }

    fn waiting_for(cut: &str) -> Arc<Self> {
        Self::answering(Ok(pending(cut)))
    }

    fn set(&self, answer: Result<Value, CallError>) {
        *self.answer.lock().unwrap() = answer;
    }

    fn asked(&self) -> Vec<(String, Value)> {
        self.asked.lock().unwrap().clone()
    }
}

fn pending(cut: &str) -> Value {
    json!({"agent_id":AGENT,"waiting":true,"cut_id":cut,"since_ms":1700000000000u64})
}

struct EntorhinalRoute {
    answer: Arc<Mutex<Result<Value, CallError>>>,
    asked: Arc<Mutex<Vec<(String, Value)>>>,
}

impl CatalogOpener for Entorhinal {
    fn open(&self) -> OpenedRoute<'_> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let route = EntorhinalRoute {
            answer: self.answer.clone(),
            asked: self.asked.clone(),
        };
        let unreachable = self.unreachable.load(Ordering::SeqCst);
        Box::pin(async move {
            if unreachable {
                return Err(CallError::Transport);
            }
            Ok(Box::new(route) as Box<dyn CatalogReadRoute>)
        })
    }
}

impl CatalogReadRoute for EntorhinalRoute {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        self.asked
            .lock()
            .unwrap()
            .push((method.to_owned(), params.clone()));
        let mut reply = self.answer.lock().unwrap().clone();
        if let Ok(Value::Object(fields)) = &mut reply {
            fields
                .entry("agent_id")
                .or_insert_with(|| params["agent_id"].clone());
        }
        Box::pin(async move { reply })
    }
}

fn cut_path(scratch: &Scratch) -> PathBuf {
    cerebellum_core::format_floor::module_directory(&scratch.0).join("agent-data/cuts.json")
}

/// A participant wired to `door` and `entorhinal`, durable when a scratch home is provided.
fn wired(door: &Arc<FakeDoor>, entorhinal: &Arc<Entorhinal>, scratch: Option<&Scratch>) -> Planes {
    let planes = scratch.map_or_else(|| planes(door), |home| durable_planes(home, door));
    crate::agent_data_wire::waiting::install(&planes.agent_data, entorhinal.clone());
    planes
}

/// Restarts the participant from its checkpoint, keeping the flags store.
fn reopen(
    planes: &mut Planes,
    door: &Arc<FakeDoor>,
    entorhinal: &Arc<Entorhinal>,
    scratch: &Scratch,
) {
    planes.agent_data = wired(door, entorhinal, Some(scratch)).agent_data;
    planes
        .agent_data
        .publish_view_at_start(&planes.private_content);
}

/// Flags `agent` on a fresh source, prepares `FIRST_CUT`, and returns the
/// descriptor of the stream that prepare wrote.
async fn written(door: &Arc<FakeDoor>, agent: &str, flags: &[Source]) -> Value {
    let source = planes(door);
    assert!(
        source
            .private_content
            .import_agent(agent, &flags.iter().copied().collect())
            .await
    );
    let prepared = call(
        &source,
        Op::Prepare.method(),
        json!({"refs":[{"ref_kind":"agent","ref":agent}],"cutId":FIRST_CUT}),
    )
    .await;
    let item = &prepared["items"][0];
    door.calls.lock().unwrap().clear();
    json!({"sessionRef":item["sessionRef"],"floor":0,"end":item["endOffset"],"digest":item["digest"]})
}

fn carried(cut: &str, kind: &str, streams: Value) -> Value {
    json!({
        "refs":[{"ref_kind":"agent","ref":AGENT}],
        "cutId":cut,
        "carried":{"kind":kind,"agent_id":AGENT,"streams":streams},
    })
}

fn cut_params(cut: &str) -> Value {
    json!({"refs":[{"ref_kind":"agent","ref":AGENT}],"cutId":cut})
}

/// A refusal sent through the wire handler, which must be one its op may send.
async fn refused(planes: &Planes, method: &str, params: Value) -> ErrorBody {
    let (ty, body) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":method,"params":params}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{method}: {body}");
    let refusal: ErrorBody = serde_json::from_value(body).unwrap();
    let op = Op::from_method(method).unwrap();
    assert!(
        allowed_refusals(op).contains(&refusal.code),
        "{method} cannot refuse with {}",
        refusal.code,
    );
    refusal
}

fn door_calls(door: &FakeDoor) -> Vec<(String, Value)> {
    std::mem::take(&mut *door.calls.lock().unwrap())
}

fn indexed_digest(session: &Value, end: u64) -> (String, Value) {
    (
        "session.digest".into(),
        json!({"sessionRef":session,"end":end}),
    )
}

fn plain_read(session: &Value, from: u64, limit: u64) -> (String, Value) {
    (
        "session.read".into(),
        json!({"sessionRef":session,"fromOffset":from,"limit":limit}),
    )
}

async fn status(planes: &Planes, cut: &str) -> Value {
    call(planes, Op::Status.method(), cut_params(cut)).await["step"].clone()
}

fn flags(planes: &Planes) -> BTreeSet<Source> {
    planes.private_content.export_agent(AGENT)
}

fn invalid_reason(refusal: &ErrorBody, descriptor: &Value) -> String {
    assert_eq!(
        refusal.code,
        RefusalCode::CarriedStreamInvalid,
        "{refusal:?}"
    );
    let detail = refusal.detail.clone().unwrap();
    assert_eq!(detail.as_object().unwrap().len(), 2, "{detail}");
    assert_eq!(detail["sessionRef"], descriptor["sessionRef"]);
    detail["reason"].as_str().unwrap().to_owned()
}

/// The crate's carried vectors decode for an agent ref, and the participant
/// offers transfers exactly as the vectors do. Each published refusal maps to the
/// driver action (what Entorhinal does next) the vector names, and the vector
/// requests are refused for the stream they name: it was never written here,
/// and the others are trimmed.
#[tokio::test]
async fn published_carried_vectors_decode_and_are_answered() {
    let vectors = pinned_release_vector_file(
        "carried-streams.json",
        "5463f8f6eb20c8fdb2827fa5255d48be98704392dc3dd2616a7d0e0d619089d2",
    );
    let describe = vectors["replies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|sample| sample["method"] == "agent_data.describe")
        .unwrap();
    let door = Arc::new(FakeDoor::default());
    let entorhinal = Entorhinal::settled();
    let receiver = wired(&door, &entorhinal, None);
    assert_eq!(
        describe["result"]["features"],
        json!([cortexkit_role_agent_data::describe::CARRIED_IMPORT])
    );
    let advertised = call(&receiver, "agent_data.describe", json!({})).await;
    assert_eq!(
        advertised["features"], describe["result"]["features"],
        "{advertised}"
    );
    for addition in vectors["op_additions"].as_array().unwrap() {
        let op = Op::from_method(&format!("agent_data.{}", addition["op"].as_str().unwrap()));
        for code in addition["codes"].as_array().unwrap() {
            let code: RefusalCode = serde_json::from_value(code.clone()).unwrap();
            assert!(allowed_refusals(op.unwrap()).contains(&code), "{addition}");
        }
    }
    for sample in vectors["refusals"].as_array().unwrap() {
        let op = Op::from_method(&format!("agent_data.{}", sample["op"].as_str().unwrap()));
        let body: ErrorBody = serde_json::from_value(sample["body"].clone()).unwrap();
        use cortexkit_role_agent_data::errors::{driver_action_for, DriverAction};
        let expected = match sample["driver"].as_str().unwrap() {
            "abort" => DriverAction::Abort,
            "terminal_for_step" => DriverAction::TerminalForStep,
            other => panic!("unexpected driver action {other}"),
        };
        assert_eq!(
            driver_action_for(op.unwrap(), &body.code),
            expected,
            "{sample}"
        );
    }
    let sample = |name: &str| {
        let mut sample = vectors["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|sample| sample["name"] == name)
            .unwrap_or_else(|| panic!("no sample {name:?}"))
            .clone();
        // The published samples use another participant's ref kind and agent.
        sample["params"]["refs"] = params()["refs"].clone();
        sample["params"]["carried"]["agent_id"] = json!(AGENT);
        Request::decode(sample["method"].as_str().unwrap(), &sample["params"]).unwrap();
        sample
    };
    let late = sample("late import after the module arrives");
    entorhinal.set(Ok(pending(late["params"]["cutId"].as_str().unwrap())));
    let descriptor = &late["params"]["carried"]["streams"][0];
    let refusal = refused(&receiver, "agent_data.import", late["params"].clone()).await;
    // The door has no such stream and cannot verify its digest at `end`.
    assert_eq!(invalid_reason(&refusal, descriptor), "offset_out_of_range");
    let trimmed = sample("import a trimmed stream during the next move");
    assert_eq!(
        refused(&receiver, "agent_data.import", trimmed["params"].clone())
            .await
            .code,
        RefusalCode::FloorUnsupported
    );
    let activate = sample("activate with the identical carried value");
    assert_eq!(
        refused(&receiver, "agent_data.activate", activate["params"].clone())
            .await
            .code,
        RefusalCode::CutUnknown
    );
    let compare = sample("compare local data with the exact carried streams");
    assert!(flags(&receiver).is_empty());
    for cut in [&late, &trimmed] {
        assert_eq!(
            status(&receiver, cut["params"]["cutId"].as_str().unwrap()).await,
            "none"
        );
    }
    assert_eq!(
        door_calls(&door),
        [indexed_digest(
            &descriptor["sessionRef"],
            descriptor["end"].as_u64().unwrap()
        )]
    );
    // Flagged here with no baseline: divergence does not read the trimmed stream.
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    assert_eq!(
        call(&receiver, "agent_data.diverged", compare["params"].clone()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door_calls(&door).is_empty());
}

/// A carried move imports the stream an earlier cut wrote, named exactly and
/// read whole without a cut, and a restart replays every saved reply.
#[tokio::test]
async fn a_carried_move_reads_the_named_stream_and_replays_after_restart() {
    let scratch = Scratch::new();
    let path = cut_path(&scratch);
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let entorhinal = Entorhinal::settled();
    let mut receiver = wired(&door, &entorhinal, Some(&scratch));
    let request = carried(MOVE_CUT, "move", json!([descriptor]));

    // Nothing flagged here: at the cut without reading anything.
    assert_eq!(
        call(&receiver, "agent_data.diverged", request.clone()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door_calls(&door).is_empty());

    let imported = call(&receiver, "agent_data.import", request.clone()).await;
    let end = descriptor["end"].as_u64().unwrap();
    assert_eq!(
        imported,
        json!({"items":[{"sessionRef":descriptor["sessionRef"],"endOffset":end,"digest":descriptor["digest"]}]})
    );
    assert_eq!(
        door_calls(&door),
        [
            indexed_digest(&descriptor["sessionRef"], end),
            plain_read(&descriptor["sessionRef"], 0, end)
        ]
    );
    assert!(flags(&receiver).is_empty());

    reopen(&mut receiver, &door, &entorhinal, &scratch);
    assert!(flags(&receiver).is_empty());
    assert_eq!(
        call(&receiver, "agent_data.import", request.clone()).await,
        imported
    );
    assert_eq!(
        call(&receiver, "agent_data.activate", request.clone()).await,
        json!({})
    );
    let saved = std::fs::read(&path).unwrap();
    reopen(&mut receiver, &door, &entorhinal, &scratch);
    assert_eq!(flags(&receiver), BTreeSet::from([Source::PersonBrowser]));
    assert_eq!(
        call(&receiver, "agent_data.activate", request.clone()).await,
        json!({})
    );
    assert_eq!(status(&receiver, MOVE_CUT).await, "activated");
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert!(door_calls(&door).is_empty());
    // A move import never asks whether the agent is waiting.
    assert!(entorhinal.asked().is_empty());
}

/// A stream longer than one page is read in 32 KiB pages up to the
/// descriptor's end; bytes the stream gained after it are never read.
#[tokio::test]
async fn a_carried_stream_is_read_in_pages_and_bytes_past_its_end_are_ignored() {
    let door = Arc::new(FakeDoor::default());
    let mut descriptor = written(&door, AGENT, &[Source::DesktopApp]).await;
    let session = descriptor["sessionRef"].as_str().unwrap().to_owned();
    let end = 32 * 1024 + 17;
    {
        let mut streams = door.streams.lock().unwrap();
        let bytes = streams.get_mut(&session).unwrap();
        // Trailing JSON whitespace keeps the flags and forces a second page.
        bytes.resize(end, b' ');
        descriptor["end"] = json!(end);
        descriptor["digest"] = json!(door::hex(&Sha256::digest(&bytes[..])));
        bytes.extend_from_slice(b"appended after the cut");
    }
    let entorhinal = Entorhinal::settled();
    let receiver = wired(&door, &entorhinal, None);
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    let pages = [
        indexed_digest(&descriptor["sessionRef"], end as u64),
        plain_read(&descriptor["sessionRef"], 0, 32 * 1024),
        plain_read(&descriptor["sessionRef"], 32 * 1024, 17),
    ];
    // The full-digest check does not need the midstate or future metadata.
    let indexed =
        json!({"result":{"end":end,"floor":0,"digest":descriptor["digest"],"future":true}});
    door.raw_replies
        .lock()
        .unwrap()
        .insert("session.digest", indexed.to_string().into_bytes());
    // The local label does not make divergence read the stream.
    assert_eq!(
        call(&receiver, "agent_data.diverged", request.clone()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door_calls(&door).is_empty());
    assert_eq!(
        call(&receiver, "agent_data.import", request).await["items"][0]["endOffset"],
        end
    );
    assert_eq!(door_calls(&door), pages);
    assert_eq!(flags(&receiver), BTreeSet::from([Source::DesktopApp]));
}

#[tokio::test]
async fn a_short_carried_page_resumes_at_the_returned_end_and_checks_the_whole_digest() {
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let end = descriptor["end"].as_u64().unwrap();
    let session = &descriptor["sessionRef"];
    let bytes = door.streams.lock().unwrap()[session.as_str().unwrap()].clone();
    assert!(end > 7 && end < 32 * 1024);
    let receiver = wired(&door, &Entorhinal::settled(), None);
    let local = BTreeSet::from([Source::DesktopApp]);
    assert!(receiver.private_content.import_agent(AGENT, &local).await);
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    door.plain_pages.lock().unwrap().insert(
        0,
        Ok(json!({"fromOffset":0,"endOffset":7,"streamEnd":end,"bytes":door::hex(&bytes[..7])})),
    );
    let reads = [
        indexed_digest(session, end),
        plain_read(session, 0, end),
        plain_read(session, 7, end - 7),
    ];
    assert_eq!(
        call(&receiver, "agent_data.diverged", request.clone()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door_calls(&door).is_empty());

    // The first page is still correct. A change to a later page must reject
    // the whole import even when the digest index still agrees.
    *door.digest_reply.lock().unwrap() = Some(Ok(digest_reply(&bytes)));
    let mut later = bytes[7..].to_vec();
    later[0] ^= 1;
    door.plain_pages.lock().unwrap().insert(
        7,
        Ok(json!({"fromOffset":7,"endOffset":end,"streamEnd":end,"bytes":door::hex(&later)})),
    );
    let refusal = refused(&receiver, "agent_data.import", request.clone()).await;
    assert_eq!(invalid_reason(&refusal, &descriptor), "digest_mismatch");
    assert_eq!(door_calls(&door), reads);
    assert_eq!(flags(&receiver), local);
    assert_eq!(status(&receiver, MOVE_CUT).await, "none");

    door.plain_pages.lock().unwrap().remove(&7);
    let imported = call(&receiver, "agent_data.import", request.clone()).await;
    assert_eq!(imported["items"][0]["digest"], descriptor["digest"]);
    assert_eq!(door_calls(&door), reads);
    assert_eq!(flags(&receiver), local);
    call(&receiver, "agent_data.activate", request).await;
    assert_eq!(
        flags(&receiver),
        BTreeSet::from([Source::DesktopApp, Source::PersonBrowser])
    );
}

#[tokio::test(start_paused = true)]
async fn two_short_carried_pages_share_the_digest_and_inbound_deadline() {
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let end = descriptor["end"].as_u64().unwrap();
    let session = &descriptor["sessionRef"];
    let first = door.streams.lock().unwrap()[session.as_str().unwrap()][0];
    door.plain_pages.lock().unwrap().insert(
        0,
        Ok(json!({"fromOffset":0,"endOffset":1,"streamEnd":end,"bytes":door::hex(&[first])})),
    );
    // Each call fits its own 15s cap, but the second page arrives after or
    // exactly at the shared deadline. A ready reply cannot beat that cutoff.
    let receiver = wired(&door, &Entorhinal::settled(), None);
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    for (inbound_secs, delay_secs) in [(60, 11), (24, 11), (24, 8)] {
        *door.read_delay.lock().unwrap() = Duration::from_secs(delay_secs);
        let start = tokio::time::Instant::now();
        let refusal = crate::call_context::CALL_DEADLINE
            .scope(
                start + Duration::from_secs(inbound_secs),
                refused(&receiver, "agent_data.import", request.clone()),
            )
            .await;
        assert_eq!(refusal.code, RefusalCode::Unavailable);
        assert_eq!(start.elapsed(), Duration::from_secs(30.min(inbound_secs)));
        assert_eq!(
            door_calls(&door),
            [
                indexed_digest(session, end),
                plain_read(session, 0, end),
                plain_read(session, 1, end - 1)
            ]
        );
        assert!(flags(&receiver).is_empty());
        assert_eq!(status(&receiver, MOVE_CUT).await, "none");
    }
    let expired = crate::call_context::CALL_DEADLINE
        .scope(
            tokio::time::Instant::now(),
            refused(&receiver, "agent_data.import", request),
        )
        .await;
    assert_eq!(expired.code, RefusalCode::Unavailable);
    assert!(door_calls(&door).is_empty());
}

#[tokio::test]
async fn carried_index_mismatch_or_unindexed_end_stops_before_reading_any_bytes() {
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let end = descriptor["end"].as_u64().unwrap();
    let session = &descriptor["sessionRef"];
    let receiver = wired(&door, &Entorhinal::settled(), None);
    let local = BTreeSet::from([Source::DesktopApp]);
    assert!(receiver.private_content.import_agent(AGENT, &local).await);
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    let wrong_index = digest_reply(&vec![0; end as usize]);
    assert_ne!(wrong_index["digest"], descriptor["digest"]);
    for (reply, reason) in [
        (Ok(wrong_index), "digest_mismatch"),
        (Err(refusal("digest_unindexed")), "digest_unindexed"),
        (Err(refusal("below_floor")), "below_floor"),
        (Err(refusal("offset_out_of_range")), "offset_out_of_range"),
        (Err(refusal("digest_mismatch")), "digest_mismatch"),
        (Err(refusal("verify_failed")), "digest_mismatch"),
    ] {
        *door.digest_reply.lock().unwrap() = Some(reply);
        assert_eq!(
            call(&receiver, "agent_data.diverged", request.clone()).await,
            json!({"refs":[{"state":"at_cut"}]})
        );
        assert!(door_calls(&door).is_empty());
        let refusal = refused(&receiver, "agent_data.import", request.clone()).await;
        assert_eq!(invalid_reason(&refusal, &descriptor), reason);
        assert_eq!(door_calls(&door), [indexed_digest(session, end)]);
        assert_eq!(flags(&receiver), local);
        assert_eq!(status(&receiver, MOVE_CUT).await, "none");
    }
}

#[tokio::test]
async fn a_zero_end_carried_stream_checks_the_index_and_decodes_no_bytes() {
    let door = Arc::new(FakeDoor::default());
    let session = "feedfacefeedfacefeedfacefeedface";
    door.streams.lock().unwrap().insert(session.into(), vec![]);
    let receiver = wired(&door, &Entorhinal::settled(), None);
    let local = BTreeSet::from([Source::DesktopApp]);
    assert!(receiver.private_content.import_agent(AGENT, &local).await);
    let descriptor = json!({"sessionRef":session,"floor":0,"end":0,
        "digest":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"});
    let mut wrong = descriptor.clone();
    wrong["digest"] = json!("0".repeat(64));
    let mut missing = descriptor.clone();
    missing["sessionRef"] = json!("0badc0de0badc0de0badc0de0badc0de");
    for (descriptor, reason) in [
        (&descriptor, "incompatible_version"),
        (&wrong, "digest_mismatch"),
        (&missing, "offset_out_of_range"),
    ] {
        let request = carried(MOVE_CUT, "move", json!([descriptor]));
        assert_eq!(
            call(&receiver, "agent_data.diverged", request.clone()).await,
            json!({"refs":[{"state":"at_cut"}]})
        );
        assert!(door_calls(&door).is_empty());
        let refusal = refused(&receiver, "agent_data.import", request).await;
        if reason == "incompatible_version" {
            assert_eq!(refusal.code, RefusalCode::IncompatibleVersion);
        } else {
            assert_eq!(invalid_reason(&refusal, descriptor), reason);
        }
        assert_eq!(
            door_calls(&door),
            [indexed_digest(&descriptor["sessionRef"], 0)]
        );
    }
    assert_eq!(flags(&receiver), local);
    assert_eq!(status(&receiver, MOVE_CUT).await, "none");
}

#[tokio::test]
async fn a_trim_after_export_cannot_be_retried_from_zero() {
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let end = descriptor["end"].as_u64().unwrap();
    assert!(end > 1);
    let receiver = wired(&door, &Entorhinal::settled(), None);
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    for floor in [1, end] {
        *door.digest_reply.lock().unwrap() = Some(Ok(json!({
            "floor": floor, "end":end, "digest":descriptor["digest"]
        })));
        let refusal = refused(&receiver, "agent_data.import", request.clone()).await;
        assert_eq!(invalid_reason(&refusal, &descriptor), "below_floor");
        assert_eq!(
            door_calls(&door),
            [indexed_digest(&descriptor["sessionRef"], end)]
        );
        assert!(flags(&receiver).is_empty());
        assert_eq!(status(&receiver, MOVE_CUT).await, "none");
    }
}

#[tokio::test]
async fn malformed_carried_digest_replies_retry_without_reading_bytes() {
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let end = descriptor["end"].as_u64().unwrap();
    let session = &descriptor["sessionRef"];
    let receiver = wired(&door, &Entorhinal::settled(), None);
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    let digest = &descriptor["digest"];
    let duplicate = format!(r#"{{"result":{{"end":1,"end":{end},"floor":0,"digest":{digest}}}}}"#);
    let mut cases = vec!["not JSON".into(), "{}".into(), duplicate];
    for (field, bad) in [
        ("end", json!(end + 1)),
        ("end", json!(null)),
        ("floor", json!(end + 1)),
        ("floor", Value::Null),
        ("digest", json!("0".repeat(63))),
        ("digest", json!("Z".repeat(64))),
        ("digest", json!("A".repeat(64))),
    ] {
        let mut result = json!({"end":end,"floor":0,"digest":digest});
        result[field] = bad;
        cases.push(json!({"result":result}).to_string());
    }
    for raw in cases {
        door.raw_replies
            .lock()
            .unwrap()
            .insert("session.digest", raw.as_bytes().to_vec());
        let refusal = refused(&receiver, "agent_data.import", request.clone()).await;
        assert_eq!(refusal.code, RefusalCode::Unavailable, "{raw}");
        assert_eq!(door_calls(&door), [indexed_digest(session, end)]);
    }
    door.raw_replies.lock().unwrap().clear();
    *door.digest_reply.lock().unwrap() = Some(Err(refusal("unavailable")));
    assert_eq!(
        refused(&receiver, "agent_data.import", request).await.code,
        RefusalCode::Unavailable
    );
    assert_eq!(door_calls(&door), [indexed_digest(session, end)]);
    assert!(flags(&receiver).is_empty());
    assert_eq!(status(&receiver, MOVE_CUT).await, "none");
}

#[tokio::test]
async fn malformed_carried_read_replies_retry_instead_of_reporting_a_cut_refusal() {
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let end = descriptor["end"].as_u64().unwrap();
    let session = &descriptor["sessionRef"];
    let bytes = door::hex(&door.streams.lock().unwrap()[session.as_str().unwrap()]);
    let receiver = wired(&door, &Entorhinal::settled(), None);
    let local = BTreeSet::from([Source::DesktopApp]);
    assert!(receiver.private_content.import_agent(AGENT, &local).await);
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    let page =
        format!(r#"{{"fromOffset":0,"endOffset":{end},"streamEnd":{end},"bytes":"{bytes}"}}"#);
    for raw in [
        "not JSON".into(),
        "{}".into(),
        format!(r#"{{"result":null,"result":{page}}}"#),
        format!(
            r#"{{"result":{{"fromOffset":1,{}}}}}"#,
            &page[1..page.len() - 1]
        ),
    ] {
        door.raw_replies
            .lock()
            .unwrap()
            .insert("session.read", raw.as_bytes().to_vec());
        assert_eq!(
            call(&receiver, "agent_data.diverged", request.clone()).await,
            json!({"refs":[{"state":"at_cut"}]})
        );
        assert!(door_calls(&door).is_empty());
        let refusal = refused(&receiver, "agent_data.import", request.clone()).await;
        assert_eq!(refusal.code, RefusalCode::Unavailable, "{raw}");
        assert_eq!(
            door_calls(&door),
            [indexed_digest(session, end), plain_read(session, 0, end)]
        );
    }
    assert_eq!(flags(&receiver), local);
    assert_eq!(status(&receiver, MOVE_CUT).await, "none");
}

/// `streams: []` means the agent had no flags: nothing is read, flags here
/// stay, and import and activate still record the cut.
#[tokio::test]
async fn an_empty_carried_set_reads_nothing_and_still_records_the_cut() {
    let door = Arc::new(FakeDoor::default());
    let entorhinal = Entorhinal::waiting_for(LATE_CUT);
    let receiver = wired(&door, &entorhinal, None);
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::SignedInSite]))
            .await
    );
    let request = carried(LATE_CUT, "late", json!([]));
    // The local label is kept even though the carried set is empty.
    assert_eq!(
        call(&receiver, "agent_data.diverged", request.clone()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert_eq!(
        call(&receiver, "agent_data.import", request.clone()).await,
        json!({"items":[]})
    );
    {
        let state = receiver.agent_data.state.lock().await;
        assert!(matches!(
            state.document.cuts[LATE_CUT].stage,
            Some(checkpoint::Stage::Proof(_))
        ));
        assert!(state.document.last.is_empty());
    }
    assert_eq!(
        call(&receiver, "agent_data.activate", request.clone()).await,
        json!({})
    );
    assert_eq!(status(&receiver, LATE_CUT).await, "activated");
    assert!(door_calls(&door).is_empty());
    assert_eq!(flags(&receiver), BTreeSet::from([Source::SignedInSite]));
    // Diverged asked nothing; import and activate each checked the late cut.
    assert_eq!(entorhinal.asked().len(), 2);
    // A later move back still keeps the local flags.
    assert_eq!(
        call(&receiver, "agent_data.diverged", cut_params(MOVE_CUT)).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
}

#[tokio::test]
async fn empty_carried_import_saves_a_proof_and_reopens_the_exact_empty_activation() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let entorhinal = Entorhinal::settled();
    let receiver = wired(&door, &entorhinal, Some(&scratch));
    let input = carried(CUT, "move", json!([]));
    let path = cut_path(&scratch);
    assert_eq!(
        call(&receiver, "agent_data.import", input.clone()).await,
        json!({"items":[]})
    );
    let staged: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        staged["cuts"][CUT]["payloads"],
        json!({(AGENT):{"v":1,"agent_id":AGENT,"sources":[]}})
    );
    assert!(door::is_lower_hex(
        staged["cuts"][CUT]["stage"]["proof"].as_str().unwrap()
    ));
    assert!(staged.get("last").is_none());
    drop(receiver);

    let receiver = wired(&door, &entorhinal, Some(&scratch));
    call(&receiver, "agent_data.activate", input.clone()).await;
    const REQUEST: &str = concat!(
        r#"{"carried":{"agent_id":"agent-x","kind":"move","streams":[]},"#,
        r#""cutId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","refs":[{"ref":"agent-x","ref_kind":"agent"}]}"#,
    );
    let expected = format!(
        r#"{{"format_version":3,"cuts":{{"{CUT}":{{"step":"activated","refs":null,"payloads":{{}},"replies":{{"agent_data.activate":{{"request":{REQUEST},"reply":{{}}}},"agent_data.import":{{"request":{REQUEST},"reply":{{"items":[]}}}}}}}}}},"last":{{"{AGENT}":[]}},"activated":{{}}}}"#,
    );
    assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
    drop(receiver);
    let receiver = wired(&door, &entorhinal, Some(&scratch));
    assert_eq!(
        call(&receiver, "agent_data.status", cut_params(CUT)).await,
        json!({"step":"activated"})
    );
    assert_eq!(
        call(&receiver, "agent_data.activate", input).await,
        json!({})
    );
    assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
    assert!(door_calls(&door).is_empty());
    assert!(flags(&receiver).is_empty());
}

/// A late import goes ahead only while Entorhinal names exactly its cut as
/// waiting, and checks again before activate. Only a well-formed answer that
/// the cut isn't waiting refuses not_waiting; every read that gives no such
/// answer is retried. A refusal reads no stream and changes nothing.
#[tokio::test]
async fn a_late_import_and_its_activate_need_the_waiting_cut() {
    use crate::ability_catalog::route::decode_response;
    use cortexkit_role_agent_data::waiting_for::METHOD;

    let scratch = Scratch::new();
    let path = cut_path(&scratch);
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let entorhinal = Entorhinal::waiting_for(MOVE_CUT);
    let mut receiver = wired(&door, &entorhinal, Some(&scratch));
    let request = carried(LATE_CUT, "late", json!([descriptor]));
    let duplicate = format!(
        r#"{{"result":{{"agent_id":"{AGENT}","waiting":false,"waiting":true,"cut_id":"{LATE_CUT}"}}}}"#
    );
    let answers = || {
        [
            (Ok(pending(MOVE_CUT)), RefusalCode::NotWaiting),
            (
                Ok(json!({"agent_id":AGENT,"waiting":false})),
                RefusalCode::NotWaiting,
            ),
            (
                Err(CallError::Refused("caller_forbidden".into(), None)),
                RefusalCode::Unavailable,
            ),
            (
                Err(CallError::Refused("store_unavailable".into(), None)),
                RefusalCode::Unavailable,
            ),
            (Err(CallError::Transport), RefusalCode::Unavailable),
            // About another agent.
            (
                Ok(json!({"agent_id":OTHER_AGENT,"waiting":true,"cut_id":LATE_CUT})),
                RefusalCode::Unavailable,
            ),
            (Ok(pending("malformed")), RefusalCode::Unavailable),
            (
                Ok(pending("EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE")),
                RefusalCode::Unavailable,
            ),
            (Ok(pending("ee")), RefusalCode::Unavailable),
            (
                Ok(json!({"agent_id":AGENT,"waiting":false,"since_ms":690})),
                RefusalCode::NotWaiting,
            ),
            (
                Ok(json!({"agent_id":AGENT,"waiting":false,"since_ms":null})),
                RefusalCode::NotWaiting,
            ),
            (
                Ok(json!({"agent_id":AGENT,"waiting":false,"cut_id":null})),
                RefusalCode::NotWaiting,
            ),
            (
                Ok(json!({"agent_id":AGENT,"waiting":false,"cut_id":LATE_CUT})),
                RefusalCode::Unavailable,
            ),
            (
                decode_response(METHOD, duplicate.as_bytes()),
                RefusalCode::Unavailable,
            ),
            // Malformed: waiting with no cut, an extra member, not an object.
            (
                Ok(json!({"agent_id":AGENT,"waiting":true})),
                RefusalCode::Unavailable,
            ),
            (
                Ok(json!({"agent_id":AGENT,"waiting":true,"cut_id":LATE_CUT,"extra":1})),
                RefusalCode::Unavailable,
            ),
            (Ok(json!("waiting")), RefusalCode::Unavailable),
        ]
    };

    for (answer, code) in answers() {
        entorhinal.set(answer.clone());
        let refusal = refused(&receiver, "agent_data.import", request.clone()).await;
        assert_eq!(refusal.code, code, "{answer:?}");
        assert!(door_calls(&door).is_empty());
        assert!(flags(&receiver).is_empty());
        assert!(!path.exists(), "a refused import saves nothing");
        assert_eq!(status(&receiver, LATE_CUT).await, "none");
    }
    // A route that can't be opened, and participants with no route to ask.
    let pending_with_null_since =
        json!({"agent_id":AGENT,"waiting":true,"cut_id":LATE_CUT,"since_ms":null});
    entorhinal.set(Ok(pending_with_null_since.clone()));
    entorhinal.unreachable.store(true, Ordering::SeqCst);
    assert_eq!(
        refused(&receiver, "agent_data.import", request.clone())
            .await
            .code,
        RefusalCode::Unavailable
    );
    entorhinal.unreachable.store(false, Ordering::SeqCst);
    for participant in [Participant::in_memory(), Participant::unwired_for_test()] {
        let mut planes = planes(&door);
        planes.agent_data = Arc::new(participant);
        planes.agent_data.set_door(door.clone());
        assert_eq!(
            refused(&planes, "agent_data.import", request.clone())
                .await
                .code,
            RefusalCode::Unavailable
        );
    }
    assert!(door_calls(&door).is_empty());

    let imported = call(&receiver, "agent_data.import", request.clone()).await;
    assert!(flags(&receiver).is_empty());
    assert_eq!(door_calls(&door).len(), 2);
    let asked = entorhinal.asked();
    assert_eq!(asked.len(), answers().len() + 1);
    assert!(asked
        .iter()
        .all(|call| *call == ("agent.waiting_for".into(), json!({"agent_id":AGENT}))));

    // The same answers before activate, after a restart: nothing changes,
    // and activate succeeds once the row names this cut again.
    let saved = std::fs::read(&path).unwrap();
    reopen(&mut receiver, &door, &entorhinal, &scratch);
    for (answer, code) in answers() {
        entorhinal.set(answer.clone());
        let refusal = refused(&receiver, "agent_data.activate", request.clone()).await;
        assert_eq!(refusal.code, code, "{answer:?}");
        assert_eq!(status(&receiver, LATE_CUT).await, "imported");
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        assert!(door_calls(&door).is_empty());
        assert!(flags(&receiver).is_empty());
    }
    entorhinal.set(Ok(pending_with_null_since));
    assert_eq!(
        call(&receiver, "agent_data.activate", request.clone()).await,
        json!({})
    );
    assert!(door_calls(&door).is_empty());
    assert_eq!(flags(&receiver), BTreeSet::from([Source::PersonBrowser]));

    // Saved outcomes replay without asking, whatever Entorhinal says now.
    entorhinal.set(Ok(json!({"agent_id":AGENT,"waiting":false})));
    let asked = entorhinal.asked().len();
    reopen(&mut receiver, &door, &entorhinal, &scratch);
    assert_eq!(
        call(&receiver, "agent_data.import", request.clone()).await,
        imported
    );
    assert_eq!(
        call(&receiver, "agent_data.activate", request).await,
        json!({})
    );
    assert_eq!(entorhinal.asked().len(), asked);
}

/// A stream mismatch names the stream. An inconsistent page is a retryable
/// service failure, not proof of a mismatch. Neither changes the checkpoint.
#[tokio::test]
async fn a_carried_stream_that_does_not_match_is_refused_without_effects() {
    let scratch = Scratch::new();
    let path = cut_path(&scratch);
    let door = Arc::new(FakeDoor::default());
    let good = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let foreign = written(&door, OTHER_AGENT, &[Source::PersonBrowser]).await;
    let entorhinal = Entorhinal::settled();
    let receiver = wired(&door, &entorhinal, Some(&scratch));
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    let end = good["end"].as_u64().unwrap();
    let session = good["sessionRef"].clone();
    let with = |field: &str, value: Value| {
        let mut descriptor = good.clone();
        descriptor[field] = value;
        descriptor
    };
    let page = |fields: Value| -> Result<Value, ErrorBody> {
        let bytes = door.streams.lock().unwrap()[session.as_str().unwrap()].clone();
        let mut page =
            json!({"fromOffset":0,"endOffset":end,"streamEnd":end,"bytes":door::hex(&bytes)});
        for (field, value) in fields.as_object().unwrap() {
            page[field] = value.clone();
        }
        Ok(page)
    };
    let not_json = b"not json at all";
    door.streams
        .lock()
        .unwrap()
        .insert("feedfacefeedfacefeedfacefeedface".into(), not_json.to_vec());
    let unreadable = json!({"sessionRef":"feedfacefeedfacefeedfacefeedface","floor":0,
        "end":not_json.len(),"digest":door::hex(&Sha256::digest(not_json))});
    // (descriptor, injected first page, expected reason or code, door calls)
    type Case = (Value, Option<Result<Value, ErrorBody>>, &'static str, usize);
    let cases: Vec<Case> = vec![
        (
            with("sessionRef", json!("0badc0de0badc0de0badc0de0badc0de")),
            None,
            "offset_out_of_range",
            1,
        ),
        (with("end", json!(end + 1)), None, "offset_out_of_range", 1),
        (
            with("end", json!(256 * 1024 + 1)),
            None,
            "offset_out_of_range",
            0,
        ),
        (
            with("digest", json!("0".repeat(64))),
            None,
            "digest_mismatch",
            1,
        ),
        (foreign, None, "wrong_agent", 2),
        (
            good.clone(),
            Some(page(json!({"endOffset":0,"bytes":""}))),
            "unavailable",
            2,
        ),
        // A zero-byte read at the stream's real end is a valid EOF reply,
        // unlike a stalled read when the door still reports enough data.
        (
            good.clone(),
            Some(page(json!({"endOffset":0,"bytes":"","streamEnd":0}))),
            "offset_out_of_range",
            2,
        ),
        (
            good.clone(),
            Some(Err(refusal("below_floor"))),
            "below_floor",
            2,
        ),
        (
            good.clone(),
            Some(Err(refusal("offset_out_of_range"))),
            "offset_out_of_range",
            2,
        ),
        (
            good.clone(),
            Some(Err(refusal("verify_failed"))),
            "digest_mismatch",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"fromOffset":1}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"endOffset":end - 1}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(
                json!({"endOffset":end + 1, "streamEnd":end + 1, "bytes":"00".repeat(end as usize + 1)}),
            )),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"streamEnd":null}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"streamEnd":end - 1}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(
                json!({"streamEnd":end - 1,"endOffset":end - 1,"bytes":"00".repeat(end as usize - 1)}),
            )),
            "offset_out_of_range",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"bytes":"00"}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"bytes":"zz".repeat(end as usize)}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"bytes":"00".repeat(end as usize)}))),
            "digest_mismatch",
            2,
        ),
        // Pages longer than requested are refused by their length before decoding.
        (
            good.clone(),
            Some(page(json!({"bytes":"zz".repeat(end as usize + 1)}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(json!({"bytes":"zz".repeat(4 * 1024 * 1024)}))),
            "unavailable",
            2,
        ),
        (
            good.clone(),
            Some(page(
                json!({"bytes":format!("{}00", door::hex(&door.streams.lock().unwrap()[session.as_str().unwrap()]))}),
            )),
            "unavailable",
            2,
        ),
        (unreadable, None, "incompatible_version", 2),
        (
            good.clone(),
            Some(Err(refusal("unavailable"))),
            "unavailable",
            2,
        ),
    ];
    for (descriptor, first_page, expected, call_count) in cases {
        let request = carried(MOVE_CUT, "move", json!([descriptor]));
        if let Some(first_page) = first_page {
            door.plain_pages.lock().unwrap().insert(0, first_page);
        }
        assert_eq!(
            call(&receiver, "agent_data.diverged", request.clone()).await,
            json!({"refs":[{"state":"at_cut"}]})
        );
        assert!(door_calls(&door).is_empty());
        let refusal = refused(&receiver, "agent_data.import", request).await;
        match expected {
            "unavailable" => assert_eq!(refusal.code, RefusalCode::Unavailable),
            "incompatible_version" => assert_eq!(refusal.code, RefusalCode::IncompatibleVersion),
            _ => assert_eq!(invalid_reason(&refusal, &descriptor), expected),
        }
        let session = &descriptor["sessionRef"];
        let end = descriptor["end"].as_u64().unwrap();
        assert_eq!(
            door_calls(&door),
            [indexed_digest(session, end), plain_read(session, 0, end)][..call_count],
            "{descriptor}"
        );
        door.plain_pages.lock().unwrap().clear();
        assert_eq!(flags(&receiver), BTreeSet::from([Source::DesktopApp]));
        assert!(!path.exists(), "a refused import saves nothing");
    }
    assert_eq!(status(&receiver, MOVE_CUT).await, "none");
    // The same request succeeds once the door's temporary failure clears.
    let request = carried(MOVE_CUT, "move", json!([good]));
    call(&receiver, "agent_data.import", request.clone()).await;
    assert_eq!(flags(&receiver), BTreeSet::from([Source::DesktopApp]));
    call(&receiver, "agent_data.activate", request).await;
    assert_eq!(
        flags(&receiver),
        BTreeSet::from([Source::DesktopApp, Source::PersonBrowser])
    );
}

/// The flags are one JSON document, so a trimmed stream is refused before
/// any read on import, but isn't relevant to the local divergence answer.
#[tokio::test]
async fn a_trimmed_carried_stream_is_floor_unsupported_without_reading() {
    let door = Arc::new(FakeDoor::default());
    let mut descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    descriptor["floor"] = json!(1);
    let entorhinal = Entorhinal::settled();
    let receiver = wired(&door, &entorhinal, None);
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    // Nothing here to compare: diverged needs no bytes and answers at once.
    assert_eq!(
        call(&receiver, "agent_data.diverged", request.clone()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    assert_eq!(
        call(&receiver, "agent_data.diverged", request.clone()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    let refusal = refused(&receiver, "agent_data.import", request).await;
    assert_eq!(refusal.code, RefusalCode::FloorUnsupported);
    assert_eq!(
        cortexkit_role_agent_data::errors::driver_action_for(Op::Import, &refusal.code),
        cortexkit_role_agent_data::errors::DriverAction::Abort
    );
    assert!(door_calls(&door).is_empty());
    assert_eq!(flags(&receiver), BTreeSet::from([Source::DesktopApp]));
    assert_eq!(status(&receiver, MOVE_CUT).await, "none");
}

/// `carried` must name this participant's one agent ref and at most one
/// stream; anything else is refused before any read or query.
#[tokio::test]
async fn a_carried_value_this_participant_could_not_have_written_is_invalid() {
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let mut second = descriptor.clone();
    second["sessionRef"] = json!("0badc0de0badc0de0badc0de0badc0de");
    let entorhinal = Entorhinal::waiting_for(LATE_CUT);
    let receiver = wired(&door, &entorhinal, None);
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    let mut other_agent = carried(LATE_CUT, "late", json!([descriptor]));
    other_agent["carried"]["agent_id"] = json!(OTHER_AGENT);
    let mut two_refs = carried(LATE_CUT, "late", json!([descriptor]));
    two_refs["refs"] =
        json!([{"ref_kind":"agent","ref":AGENT},{"ref_kind":"agent","ref":OTHER_AGENT}]);
    let mut with_source = carried(LATE_CUT, "late", json!([descriptor]));
    with_source["sourceCutId"] = json!(FIRST_CUT);
    for params in [
        other_agent,
        two_refs,
        carried(LATE_CUT, "late", json!([descriptor, second])),
        with_source,
    ] {
        for method in [
            "agent_data.diverged",
            "agent_data.import",
            "agent_data.activate",
        ] {
            assert_eq!(
                refused(&receiver, method, params.clone()).await.code,
                RefusalCode::InvalidRequest,
                "{method} {params}"
            );
        }
    }
    assert!(door_calls(&door).is_empty());
    assert!(entorhinal.asked().is_empty());
    assert_eq!(flags(&receiver), BTreeSet::from([Source::DesktopApp]));
}

#[tokio::test]
async fn unsupported_refs_still_refuse_fresh_reads_and_writes_before_any_work() {
    let door = Arc::new(FakeDoor::default());
    let entorhinal = Entorhinal::settled();
    let receiver = wired(&door, &entorhinal, None);
    let mut request = cut_params(MOVE_CUT);
    request["refs"][0]["ref_kind"] = json!("other");
    for (op, code) in [
        (Op::Busy, RefusalCode::UnknownRef),
        (Op::Status, RefusalCode::InvalidRequest),
        (Op::Diverged, RefusalCode::InvalidRequest),
        (Op::Prepare, RefusalCode::UnknownRef),
        (Op::Import, RefusalCode::InvalidRequest),
        (Op::Abort, RefusalCode::InvalidRequest),
    ] {
        let params = if op == Op::Busy {
            json!({"refs":request["refs"]})
        } else {
            request.clone()
        };
        Request::decode(op.method(), &params).expect("valid on the wire");
        let err = refused(&receiver, op.method(), params).await;
        assert_eq!(err.code, code, "{op:?}");
        if code == RefusalCode::UnknownRef {
            assert_eq!(err.detail.as_ref(), Some(&request["refs"][0]));
        }
    }
    assert!(door_calls(&door).is_empty());
    assert!(entorhinal.asked().is_empty());
    assert_eq!(status(&receiver, MOVE_CUT).await, "none");
}

/// Activate must name exactly the carried streams its import read, or none
/// when import read the cut, also after a restart. Any other change to a
/// repeated request is still `id_reused`.
#[tokio::test]
async fn activate_with_a_changed_carried_value_is_refused_and_changes_nothing() {
    let scratch = Scratch::new();
    let path = cut_path(&scratch);
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let entorhinal = Entorhinal::settled();
    let mut receiver = wired(&door, &entorhinal, Some(&scratch));
    let request = carried(MOVE_CUT, "move", json!([descriptor]));
    let imported = call(&receiver, "agent_data.import", request.clone()).await;
    door_calls(&door);

    let mut other_digest = descriptor.clone();
    other_digest["digest"] = json!("0".repeat(64));
    let mut late = request.clone();
    late["carried"]["kind"] = json!("late");
    // These changes are valid on the wire but invalid for a fresh import
    // here. On a repeat, the saved request determines the refusal first.
    let mut renamed = request.clone();
    renamed["carried"]["agent_id"] = json!(OTHER_AGENT);
    let mut changed_kind = renamed.clone();
    changed_kind["refs"][0]["ref_kind"] = json!("other");
    let mut kind_only = request.clone();
    kind_only["refs"][0]["ref_kind"] = json!("other");
    let mut extra = descriptor.clone();
    extra["sessionRef"] = json!("0badc0de0badc0de0badc0de0badc0de");
    let changed = [
        changed_kind,
        renamed,
        carried(MOVE_CUT, "move", json!([descriptor, extra])),
        carried(MOVE_CUT, "move", json!([other_digest])),
        carried(MOVE_CUT, "move", json!([])),
        late,
        cut_params(MOVE_CUT),
    ];
    let saved = std::fs::read(&path).unwrap();
    for _restart in 0..2 {
        reopen(&mut receiver, &door, &entorhinal, &scratch);
        assert_eq!(
            refused(&receiver, "agent_data.import", kind_only.clone())
                .await
                .code,
            RefusalCode::IdReused
        );
        for params in &changed {
            assert_eq!(
                refused(&receiver, "agent_data.activate", params.clone())
                    .await
                    .code,
                RefusalCode::CarriedChanged,
                "{params}"
            );
            // A repeated import with another carried value is id_reused.
            assert_eq!(
                refused(&receiver, "agent_data.import", params.clone())
                    .await
                    .code,
                RefusalCode::IdReused,
                "{params}"
            );
        }
        assert_eq!(status(&receiver, MOVE_CUT).await, "imported");
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
    reopen(&mut receiver, &door, &entorhinal, &scratch);
    assert_eq!(
        call(&receiver, "agent_data.import", request.clone()).await,
        imported
    );
    assert_eq!(
        call(&receiver, "agent_data.activate", request.clone()).await,
        json!({})
    );
    // After activation a changed value is still compared with the import's.
    let activated = std::fs::read(&path).unwrap();
    for params in &changed {
        assert_eq!(
            refused(&receiver, "agent_data.activate", params.clone())
                .await
                .code,
            RefusalCode::CarriedChanged,
            "{params}"
        );
        assert_eq!(
            refused(&receiver, "agent_data.import", params.clone())
                .await
                .code,
            RefusalCode::IdReused,
            "{params}"
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), activated);
    assert!(door_calls(&door).is_empty());
    assert!(entorhinal.asked().is_empty());
    assert_eq!(flags(&receiver), BTreeSet::from([Source::PersonBrowser]));

    // Adding carried to an activate after an import that read the cut.
    let prepared = {
        let source = planes(&door);
        call(&source, "agent_data.prepare", cut_params(LATE_CUT)).await
    };
    seal(&door, LATE_CUT, &prepared);
    call(&receiver, "agent_data.import", cut_params(LATE_CUT)).await;
    assert_eq!(
        refused(
            &receiver,
            "agent_data.activate",
            carried(LATE_CUT, "move", json!([]))
        )
        .await
        .code,
        RefusalCode::CarriedChanged
    );
    assert_eq!(status(&receiver, LATE_CUT).await, "imported");
    // A restore names sourceCutId and no carried value: a different
    // sourceCutId on a repeated activate stays id_reused.
    let mut restore = cut_params(LATE_CUT);
    restore["sourceCutId"] = json!(FIRST_CUT);
    let original = std::fs::read(&path).unwrap();
    let added = refused(&receiver, "agent_data.activate", restore.clone()).await;
    assert_eq!(added.code, RefusalCode::InvalidRequest);
    assert_eq!(added.message, "sourceCutId differs from import");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    call(&receiver, "agent_data.activate", cut_params(LATE_CUT)).await;
    assert_eq!(
        refused(&receiver, "agent_data.activate", restore)
            .await
            .code,
        RefusalCode::IdReused
    );
}

/// A source whose agent is still waiting for a move's flags refuses to
/// prepare or export them before any snapshot, upload or change. An answer
/// that can't be read never lets flags leave unverified.
#[tokio::test]
async fn a_source_refuses_to_export_flags_while_its_agent_is_waiting() {
    let scratch = Scratch::new();
    let path = cut_path(&scratch);
    let door = Arc::new(FakeDoor::default());
    let entorhinal = Entorhinal::waiting_for(LATE_CUT);
    let mut source = wired(&door, &entorhinal, Some(&scratch));
    assert!(
        source
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
            .await
    );
    for (answer, code) in [
        (Ok(pending(LATE_CUT)), RefusalCode::AgentDataWaiting),
        (
            Err(CallError::Refused("caller_forbidden".into(), None)),
            RefusalCode::AgentDataWaiting,
        ),
        // Not a shape Entorhinal sends: a cut beside waiting: false.
        (
            Ok(json!({"waiting":false,"cut_id":LATE_CUT})),
            RefusalCode::AgentDataWaiting,
        ),
        (Err(CallError::Transport), RefusalCode::Unavailable),
    ] {
        entorhinal.set(answer);
        assert_eq!(
            refused(&source, "agent_data.prepare", params()).await.code,
            code
        );
        assert!(door_calls(&door).is_empty());
        assert!(!path.exists(), "a refused prepare saves nothing");
    }
    entorhinal.unreachable.store(true, Ordering::SeqCst);
    assert_eq!(
        refused(&source, "agent_data.prepare", params()).await.code,
        RefusalCode::Unavailable
    );
    entorhinal.unreachable.store(false, Ordering::SeqCst);

    // Two agents share one route and one deadline.
    entorhinal.set(Ok(json!({"waiting":false})));
    let opens = entorhinal.opens.load(Ordering::SeqCst);
    let asked = entorhinal.asked().len();
    let two = json!({"refs":[{"ref_kind":"agent","ref":AGENT},{"ref_kind":"agent","ref":OTHER_AGENT}],"cutId":CUT});
    let prepared = call(&source, "agent_data.prepare", two.clone()).await;
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), opens + 1);
    assert_eq!(
        entorhinal.asked()[asked..],
        [
            ("agent.waiting_for".to_owned(), json!({"agent_id":AGENT})),
            (
                "agent.waiting_for".to_owned(),
                json!({"agent_id":OTHER_AGENT})
            ),
        ]
    );
    door_calls(&door);

    // The agent started waiting between prepare and export.
    entorhinal.set(Ok(pending(LATE_CUT)));
    let saved = std::fs::read(&path).unwrap();
    reopen(&mut source, &door, &entorhinal, &scratch);
    assert_eq!(
        refused(&source, "agent_data.export", two.clone())
            .await
            .code,
        RefusalCode::AgentDataWaiting
    );
    assert!(door_calls(&door).is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(status(&source, CUT).await, "prepared");
    // A saved outcome replays without asking.
    let asked = entorhinal.asked().len();
    assert_eq!(
        call(&source, "agent_data.prepare", two.clone()).await,
        prepared
    );
    assert_eq!(entorhinal.asked().len(), asked);
    assert_eq!(flags(&source), BTreeSet::from([Source::PersonBrowser]));

    // A participant whose route was never configured exports nothing.
    let mut unwired = planes(&door);
    unwired.agent_data = Arc::new(Participant::unwired_for_test());
    unwired.agent_data.set_door(door.clone());
    assert_eq!(
        refused(&unwired, "agent_data.prepare", params()).await.code,
        RefusalCode::Unavailable
    );
    assert!(door_calls(&door).is_empty());
}

/// Entorhinal answers `store_unavailable` while its waiting table can't be
/// read, as right after it starts. That is no answer about waiting: every
/// operation that asks refuses `unavailable`, which the driver retries,
/// changes nothing, and succeeds on retry once the table can be read.
#[tokio::test]
async fn a_waiting_store_that_is_not_ready_yet_is_retried_on_every_operation() {
    let store_unavailable = || Err(CallError::Refused("store_unavailable".into(), None));
    let scratch = Scratch::new();
    let path = cut_path(&scratch);
    let door = Arc::new(FakeDoor::default());
    let descriptor = written(&door, AGENT, &[Source::PersonBrowser]).await;
    let entorhinal = Entorhinal::answering(store_unavailable());
    let receiver = wired(&door, &entorhinal, Some(&scratch));
    let request = carried(LATE_CUT, "late", json!([descriptor]));

    // A late import: nothing read, flagged or saved until the store answers.
    assert_eq!(
        refused(&receiver, "agent_data.import", request.clone())
            .await
            .code,
        RefusalCode::Unavailable
    );
    assert!(door_calls(&door).is_empty());
    assert!(flags(&receiver).is_empty());
    assert!(!path.exists());
    entorhinal.set(Ok(pending(LATE_CUT)));
    call(&receiver, "agent_data.import", request.clone()).await;
    assert!(flags(&receiver).is_empty());
    door_calls(&door);

    // Its activate, after the import was recorded.
    entorhinal.set(store_unavailable());
    let saved = std::fs::read(&path).unwrap();
    assert_eq!(
        refused(&receiver, "agent_data.activate", request.clone())
            .await
            .code,
        RefusalCode::Unavailable
    );
    assert_eq!(status(&receiver, LATE_CUT).await, "imported");
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    entorhinal.set(Ok(pending(LATE_CUT)));
    assert_eq!(
        call(&receiver, "agent_data.activate", request).await,
        json!({})
    );
    assert!(door_calls(&door).is_empty());
    assert_eq!(flags(&receiver), BTreeSet::from([Source::PersonBrowser]));

    // Prepare and export on a source: no snapshot, upload or save.
    let source_home = Scratch::new();
    let source_path = cut_path(&source_home);
    let source = wired(&door, &entorhinal, Some(&source_home));
    assert!(
        source
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    entorhinal.set(store_unavailable());
    assert_eq!(
        refused(&source, "agent_data.prepare", params()).await.code,
        RefusalCode::Unavailable
    );
    assert!(door_calls(&door).is_empty());
    assert!(!source_path.exists());
    entorhinal.set(Ok(json!({"agent_id":AGENT,"waiting":false})));
    call(&source, "agent_data.prepare", params()).await;
    door_calls(&door);
    entorhinal.set(store_unavailable());
    let saved = std::fs::read(&source_path).unwrap();
    assert_eq!(
        refused(&source, "agent_data.export", params()).await.code,
        RefusalCode::Unavailable
    );
    assert!(door_calls(&door).is_empty());
    assert_eq!(std::fs::read(&source_path).unwrap(), saved);
    assert_eq!(status(&source, CUT).await, "prepared");
    entorhinal.set(Ok(json!({"agent_id":AGENT,"waiting":false})));
    call(&source, "agent_data.export", params()).await;
    assert_eq!(status(&source, CUT).await, "exported");
}
