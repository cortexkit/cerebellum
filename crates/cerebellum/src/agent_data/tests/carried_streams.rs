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

async fn status(planes: &Planes, cut: &str) -> Value {
    call(planes, Op::Status.method(), cut_params(cut)).await["step"].clone()
}

fn flags(planes: &Planes) -> BTreeSet<Source> {
    planes.private_content.export_agent(AGENT)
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
