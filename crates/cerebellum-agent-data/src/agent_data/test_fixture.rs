use super::*;
use cerebellum_core::peer_route::BoxFuture;
use sha2::{Digest, Sha256};
use std::time::Duration;

const CUT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const AGENT: &str = "agent-x";

#[derive(Default)]
pub struct FakeDoor {
    pub streams: Mutex<BTreeMap<String, Vec<u8>>>,
    pub sealed: Mutex<BTreeMap<String, Value>>,
    pub calls: Mutex<Vec<(String, Value)>>,
    pub cut_pages: Mutex<BTreeMap<usize, Result<Value, ErrorBody>>>,
    /// Replaces the reply to a plain `session.read` (no `cutId`) at an offset.
    pub plain_pages: Mutex<BTreeMap<usize, Result<Value, ErrorBody>>>,
    /// Overrides the digest index independently of the bytes served to reads.
    pub digest_reply: Mutex<Option<Result<Value, ErrorBody>>>,
    /// Untyped response bodies to exercise the session door's wire decoder.
    pub raw_replies: Mutex<BTreeMap<&'static str, Vec<u8>>>,
    pub read_delay: Mutex<Duration>,
    /// The next `session.admit` stores its bytes, but its reply is lost.
    pub lose_admit_reply: std::sync::atomic::AtomicBool,
}

pub fn digest_reply(bytes: &[u8]) -> Value {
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
    ) -> BoxFuture<'a, Result<Value, ErrorBody>> {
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

pub fn params() -> Value {
    json!({"refs":[{"ref_kind":"agent","ref":AGENT}],"cutId":CUT})
}

pub fn refusal(code: &str) -> ErrorBody {
    serde_json::from_value(json!({"code":code,"message":"test door refusal"})).unwrap()
}
