use super::*;
use crate::for_tests::browser_marks::bind_tool_scope;
use crate::permission_scope_dispatch::test_support::live_head;
use crate::{Frame, Planes};
use sha2::{Digest, Sha256};
use std::time::Duration;
use subc_protocol::{FrameType, Principal, RouteTarget};

const CUT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub(super) const AGENT: &str = "agent-x";

pub(crate) fn worker_stamp() -> subc_protocol::scope::ScopeStamp {
    use subc_protocol::scope::{ScopeKind, ScopeParent, ScopeStamp};
    let owner = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let mut stamp = ScopeStamp::new(owner.clone(), "sc_worker", 3, ScopeKind::Worker)
        .with_owner_authorized(true);
    stamp.parent = Some(ScopeParent::new(owner, "sc_head_alf", 7));
    stamp
}

#[derive(Default)]
pub(super) struct FakeDoor {
    pub(super) streams: Mutex<BTreeMap<String, Vec<u8>>>,
    pub(super) sealed: Mutex<BTreeMap<String, Value>>,
    pub(super) calls: Mutex<Vec<(String, Value)>>,
    pub(super) cut_pages: Mutex<BTreeMap<usize, Result<Value, ErrorBody>>>,
    /// Replaces the reply to a plain `session.read` (no `cutId`) at an offset.
    pub(super) plain_pages: Mutex<BTreeMap<usize, Result<Value, ErrorBody>>>,
    /// Overrides the digest index independently of the bytes served to reads.
    pub(super) digest_reply: Mutex<Option<Result<Value, ErrorBody>>>,
    /// Untyped response bodies to exercise the session door's wire decoder.
    pub(super) raw_replies: Mutex<BTreeMap<&'static str, Vec<u8>>>,
    pub(super) read_delay: Mutex<Duration>,
    /// The next `session.admit` stores its bytes, but its reply is lost.
    pub(super) lose_admit_reply: std::sync::atomic::AtomicBool,
}

pub(super) fn digest_reply(bytes: &[u8]) -> Value {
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

pub(super) fn params() -> Value {
    json!({"refs":[{"ref_kind":"agent","ref":AGENT}],"cutId":CUT})
}

pub(super) fn facts(module: &str) -> AcceptedBindFacts {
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

pub(super) async fn wire(
    planes: &Planes,
    caller: AcceptedBindFacts,
    body: Value,
) -> (FrameType, Value) {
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

pub(super) async fn call(planes: &Planes, method: &str, params: Value) -> Value {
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

pub(super) fn refusal(code: &str) -> ErrorBody {
    serde_json::from_value(json!({"code":code,"message":"test door refusal"})).unwrap()
}

pub(super) async fn prepare_export(planes: &Planes) {
    call(planes, "agent_data.prepare", params()).await;
    call(planes, "agent_data.export", params()).await;
}

pub(super) async fn release(planes: &Planes) {
    let mut release = params();
    release["archive"] = json!("0123456789abcdef0123456789abcdef");
    assert_eq!(
        call(planes, "agent_data.release", release).await,
        json!({"enforced":true})
    );
}

pub(crate) async fn release_fixture_agent(planes: &Planes) {
    planes.agent_data.set_door(Arc::new(FakeDoor::default()));
    prepare_export(planes).await;
    release(planes).await;
}

pub(crate) fn worker() -> AcceptedBindFacts {
    let stamp = worker_stamp();
    let facts = bind_tool_scope(&stamp);
    assert!(stamp.attributes.agent_id.is_none());
    assert!(!facts.agent_project_id_attested);
    facts
}

pub(crate) fn worker_head() -> Value {
    let mut head = live_head();
    head["scope"]["attributes"]["agent_id"] = json!(AGENT);
    head
}
