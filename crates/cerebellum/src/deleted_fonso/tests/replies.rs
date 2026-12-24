//! Agents and Projects as a script. The replies are the recorded ones, or one
//! of them with a different id.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};

use super::super::identity::{fate, fate_in, list, Fate};
use super::{GONE, OTHER};
use crate::ability_catalog::{
    reader::{CallError, CatalogReadReply, CatalogReadRoute},
    route::{decode_response, CatalogOpener, OpenedRoute},
};

const LISTS: &str =
    include_str!("../../../tests/vectors/agent-identity-reads-v1/agent-list-include-gone.json");
const RESOLVES: &str =
    include_str!("../../../tests/vectors/agent-identity-reads-v1/agent-resolve.json");
const MERGED: &str =
    include_str!("../../../tests/vectors/agent-identity-reads-v1/agent-resolve-merged.json");

fn records(file: &str) -> Vec<Value> {
    serde_json::from_str(file).unwrap()
}

#[derive(Clone, Debug)]
pub(super) enum Answer {
    Reply(Value),
    Refused(&'static str),
    Transport,
    Never,
}

#[derive(Default)]
struct Script {
    /// Pages in order. The last one is given again and again.
    list: VecDeque<Answer>,
    resolve: Option<Answer>,
    /// Whom `agent.resolve` may be asked about, when that isn't [`GONE`].
    asked_about: Option<&'static str>,
    /// The answers about one Fonso in order, instead of `resolve`. The last one
    /// is given again and again.
    about: BTreeMap<&'static str, VecDeque<Answer>>,
    calls: Vec<(&'static str, Value)>,
    /// When `agent.list` was called.
    listed_at: Vec<tokio::time::Instant>,
    opened: usize,
    closed: usize,
}

#[derive(Clone, Default)]
pub(super) struct Entorhinal {
    script: Arc<Mutex<Script>>,
    ended: Arc<tokio::sync::Notify>,
}

struct Route(Entorhinal);

impl Drop for Route {
    fn drop(&mut self) {
        self.0.script.lock().unwrap().closed += 1;
        self.0.ended.notify_waiters();
    }
}

impl Entorhinal {
    /// [`GONE`] was deleted, or merged into another Fonso.
    pub(super) fn with_gone(merged: bool) -> Self {
        let entorhinal = Self::default();
        entorhinal.list(vec![page(&[OTHER], &[GONE], None)]);
        entorhinal.resolve(Answer::Reply(if merged {
            renamed(&records(MERGED)[0], GONE)
        } else {
            retired(GONE)
        }));
        entorhinal
    }

    pub(super) fn list(&self, pages: Vec<Answer>) {
        self.script.lock().unwrap().list = pages.into();
    }

    pub(super) fn resolve(&self, answer: Answer) {
        self.script.lock().unwrap().resolve = Some(answer);
    }

    /// From now on the questions about `agent` have these answers.
    pub(super) fn resolve_about(&self, agent: &'static str, answers: Vec<Answer>) {
        let mut script = self.script.lock().unwrap();
        script.about.insert(agent, answers.into());
    }

    /// `agent` was deleted, and nobody else may be asked about.
    pub(super) fn with_deleted(agent: &'static str) -> Self {
        let entorhinal = Self::default();
        entorhinal.list(vec![page(&[OTHER], &[agent], None)]);
        entorhinal.resolve(Answer::Reply(retired(agent)));
        entorhinal.script.lock().unwrap().asked_about = Some(agent);
        entorhinal
    }

    pub(super) fn methods(&self) -> Vec<&'static str> {
        let script = self.script.lock().unwrap();
        script.calls.iter().map(|(method, _)| *method).collect()
    }

    pub(super) fn count(&self, method: &str) -> usize {
        self.methods().iter().filter(|m| **m == method).count()
    }

    /// The Fonsos `agent.resolve` asked about, in the order it asked.
    pub(super) fn resolved(&self) -> Vec<String> {
        let script = self.script.lock().unwrap();
        script
            .calls
            .iter()
            .filter(|(method, _)| *method == "agent.resolve")
            .map(|(_, params)| params["agent_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The seconds from `start` to each `agent.list`.
    pub(super) fn listed_after(&self, start: tokio::time::Instant) -> Vec<u64> {
        let script = self.script.lock().unwrap();
        let after = |at: &tokio::time::Instant| at.duration_since(start).as_secs();
        script.listed_at.iter().map(after).collect()
    }

    /// How many routes were opened and closed.
    pub(super) fn routes(&self) -> (usize, usize) {
        let script = self.script.lock().unwrap();
        (script.opened, script.closed)
    }

    pub(super) async fn closed(&self, routes: usize) {
        loop {
            let ended = self.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if self.routes().1 >= routes {
                return;
            }
            ended.await;
        }
    }
}

impl CatalogOpener for Entorhinal {
    fn open(&self) -> OpenedRoute<'_> {
        self.script.lock().unwrap().opened += 1;
        Box::pin(async { Ok(Box::new(Route(self.clone())) as Box<dyn CatalogReadRoute>) })
    }
}

impl CatalogReadRoute for Route {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        let mut script = self.0.script.lock().unwrap();
        script.calls.push((method, params.clone()));
        let answer = match method {
            "agent.list" => {
                script.listed_at.push(tokio::time::Instant::now());
                assert_eq!(params["include_gone"], true);
                assert_eq!(params["limit"], 200);
                if script.list.len() > 1 {
                    script.list.pop_front().unwrap()
                } else {
                    script.list[0].clone()
                }
            }
            "agent.resolve" => {
                let asked = params["agent_id"].as_str().unwrap();
                if let Some(answers) = script.about.get_mut(asked) {
                    if answers.len() > 1 {
                        answers.pop_front().unwrap()
                    } else {
                        answers[0].clone()
                    }
                } else {
                    let agent = script.asked_about.unwrap_or(GONE);
                    assert_eq!(params, json!({ "agent_id": agent }));
                    script.resolve.clone().unwrap()
                }
            }
            other => panic!("unexpected call: {other}"),
        };
        drop(script);
        Box::pin(async move {
            match answer {
                Answer::Reply(result) => {
                    // Through the decoder of the real route.
                    let body = json!({ "result": result }).to_string();
                    decode_response(method, body.as_bytes())
                }
                Answer::Refused(code) => Err(CallError::Refused(code.into(), None)),
                Answer::Transport => Err(CallError::Transport),
                Answer::Never => std::future::pending().await,
            }
        })
    }
}

/// A recorded page with other ids.
pub(super) fn page(live: &[&str], gone: &[&str], next: Option<&str>) -> Answer {
    let recorded = &records(LISTS)[0]["reply"]["result"];
    let with_ids = |entry: &Value, ids: &[&str]| -> Value {
        ids.iter()
            .map(|id| {
                let mut entry = entry.clone();
                entry["agent_id"] = json!(id);
                entry
            })
            .collect()
    };
    let mut page = recorded.clone();
    page["agents"] = with_ids(&recorded["agents"][0], live);
    page["gone"] = with_ids(&recorded["gone"][0], gone);
    page["next_cursor"] = json!(next);
    let members = page.as_object_mut().unwrap();
    // The recorded replies leave both out when there is nothing to say.
    if gone.is_empty() {
        members.remove("gone");
    }
    if next.is_none() {
        members.remove("next_cursor");
    }
    Answer::Reply(page)
}

fn renamed(record: &Value, agent: &str) -> Value {
    let mut reply = record["reply"]["result"].clone();
    reply["agent_id"] = json!(agent);
    reply
}

pub(super) fn live(agent: &str) -> Value {
    renamed(&records(RESOLVES)[0], agent)
}

pub(super) fn retired(agent: &str) -> Value {
    renamed(&records(RESOLVES)[2], agent)
}

/// Every answer about [`GONE`] that isn't a plain "gone".
pub(super) fn not_gone() -> Vec<(&'static str, Answer)> {
    let recorded = records(RESOLVES);
    let changed = |change: fn(&mut Value)| {
        let mut reply = retired(GONE);
        change(&mut reply);
        Answer::Reply(reply)
    };
    vec![
        // An archived Fonso, and one on another computer, are live too.
        ("live", Answer::Reply(renamed(&recorded[0], GONE))),
        ("unknown", Answer::Reply(renamed(&recorded[3], GONE))),
        ("unknown_agent", Answer::Refused("unknown_agent")),
        ("refused", Answer::Refused("invalid_request")),
        ("connection lost", Answer::Transport),
        ("timeout", Answer::Never),
        ("another id", Answer::Reply(retired(OTHER))),
        (
            "new status",
            changed(|reply| reply["status"] = json!("suspended")),
        ),
        (
            "new reason",
            changed(|reply| reply["gone"]["reason"] = json!("expired")),
        ),
        ("no reason", changed(|reply| reply["gone"] = Value::Null)),
        (
            "live but gone",
            changed(|reply| reply["status"] = json!("live")),
        ),
        (
            "retired but merged",
            changed(|reply| reply["merged_into"] = json!("agent_0000000000000602")),
        ),
        (
            "merged into nothing",
            changed(|reply| {
                reply["status"] = json!("merged");
                reply["gone"]["reason"] = json!("merged");
            }),
        ),
        (
            "no status",
            changed(|reply| {
                reply.as_object_mut().unwrap().remove("status");
            }),
        ),
        ("not an object", Answer::Reply(json!(["retired"]))),
    ]
}

/// Lists that don't have [`GONE`] as gone.
pub(super) fn lists_without_gone() -> Vec<(&'static str, Answer)> {
    let Answer::Reply(mut new_reason) = page(&[OTHER], &[GONE], None) else {
        unreachable!()
    };
    new_reason["gone"][0]["gone"]["reason"] = json!("expired");
    vec![
        ("live", page(&[GONE, OTHER], &[], None)),
        ("not in the list", page(&[OTHER], &[], None)),
        ("live and gone", page(&[GONE, OTHER], &[GONE], None)),
        ("new reason", Answer::Reply(new_reason)),
        ("refused", Answer::Refused("invalid_cursor")),
        ("connection lost", Answer::Transport),
        ("timeout", Answer::Never),
        ("unreadable", Answer::Reply(json!({"agents": 3}))),
    ]
}

/// The pages exactly as Agents and Projects gave them.
#[tokio::test]
async fn recorded_list_has_its_two_gone_fonsos() {
    let records = records(LISTS);
    let entorhinal = Entorhinal::default();
    entorhinal.list(
        records[..3]
            .iter()
            .map(|record| Answer::Reply(record["reply"]["result"].clone()))
            .collect(),
    );
    let listed = list(&entorhinal).await;
    assert!(listed.complete);
    let gone: Vec<_> = listed.gone.into_iter().collect();
    assert_eq!(gone, ["agent_0000000000000703", "agent_0000000000000704"]);
    let cursor = |params: &Value| params.get("cursor").cloned();
    let asked: Vec<_> = {
        let script = entorhinal.script.lock().unwrap();
        script.calls.iter().map(|(_, p)| cursor(p)).collect()
    };
    let recorded: Vec<_> = records[..3].iter().map(|r| cursor(&r["request"])).collect();
    assert_eq!(asked, recorded);

    // Without `include_gone`, and in every refusal, nobody is gone.
    for record in &records[3..] {
        let answered = record["reply"].get("result").is_some();
        entorhinal.list(vec![match record["reply"].get("result") {
            Some(result) => {
                let mut result = result.clone();
                result.as_object_mut().unwrap().remove("next_cursor");
                Answer::Reply(result)
            }
            None => Answer::Refused("invalid_request"),
        }]);
        let listed = list(&entorhinal).await;
        assert!(listed.gone.is_empty(), "{record}");
        assert_eq!(listed.complete, answered, "{record}");
    }
}

#[test]
fn recorded_answers_about_one_fonso_are_read_as_they_are() {
    let (mut gone, mut live) = (Vec::new(), Vec::new());
    for record in records(RESOLVES).iter().chain(&records(MERGED)) {
        let Some(result) = record["reply"].get("result") else {
            assert!(record["reply"]["code"].is_string());
            continue;
        };
        let agent = record["request"]["agent_id"].as_str().unwrap();
        match fate_in(agent, result.clone()) {
            Fate::Gone => gone.push(agent.to_owned()),
            Fate::Live => live.push(agent.to_owned()),
            _ => assert_eq!(agent, "agent_ffffffffffffffff"),
        }
        let another = fate_in("agent_0000000000000999", result.clone());
        assert_eq!(another, Fate::Unclear);
    }
    assert_eq!(
        live,
        [
            "agent_0000000000000001",
            "agent_0000000000000005",
            "agent_0000000000000602"
        ]
    );
    assert_eq!(gone, ["agent_0000000000000004", "agent_0000000000000601"]);
}

#[tokio::test]
async fn route_that_cannot_be_opened_means_not_gone() {
    struct Closed;
    impl CatalogOpener for Closed {
        fn open(&self) -> OpenedRoute<'_> {
            Box::pin(async { Err(CallError::Transport) })
        }
    }
    assert_eq!(fate(&Closed, GONE).await, Fate::NoAnswer);
    let listed = list(&Closed).await;
    assert!(listed.gone.is_empty() && listed.live.is_empty());
    assert!(!listed.complete);
}

/// A reply that says two things about the status says nothing.
#[test]
fn answer_with_two_statuses_is_not_read() {
    let body = format!(
        r#"{{"result":{{"agent_id":"{GONE}","status":"live","gone":{{"at":1,"reason":"deleted"}},"merged_into":null,"status":"retired"}}}}"#
    );
    assert_eq!(
        decode_response("agent.resolve", body.as_bytes()),
        Err(CallError::Transport)
    );
}
