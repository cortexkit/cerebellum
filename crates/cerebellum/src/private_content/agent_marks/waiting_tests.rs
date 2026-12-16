//! Queries for an agent that may still be moving here from another computer.
//!
//! Each test wires a synthetic Entorhinal route into an in-memory
//! participant, so `private_content.query` takes the production path: every
//! scope's agent is resolved and Entorhinal is asked whether it is waiting
//! for a move. The replies are literal copies of Entorhinal's shared
//! `agent.waiting_for` samples, with the agent ids those samples use.

use super::*;
use crate::{
    ability_catalog::{
        reader::{CallError, CatalogReadReply, CatalogReadRoute},
        route::{CatalogOpener, OpenedRoute},
    },
    agent_data::waiting::{decode, Unread, Waiting},
    private_content_marks_tests::query as wire_query,
    HealthState,
};
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp},
    Principal, RouteTarget,
};

const AGENT: &str = "agent_0000000000000042";
const OTHER: &str = "agent_0000000000000099";
const ALL_SOURCES: &str =
    r#"{"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]}"#;
const UNMARKED: &str = r#"{"private_content":false,"sources":[]}"#;

/// Entorhinal's sample answer for an agent with a move under way.
fn pending(agent: &str) -> Value {
    json!({"agent_id":agent,"cut_id":"11223344556677889900aabbccddeeff","since_ms":690,"waiting":true})
}

/// Entorhinal's sample answer for an agent no move is bringing here.
fn settled(agent: &str) -> Value {
    json!({"agent_id":agent,"waiting":false})
}

type Reply = Pin<Box<dyn Future<Output = Result<Value, CallError>> + Send>>;
type Answer = Arc<dyn Fn(String) -> Reply + Send + Sync>;

/// A synthetic Entorhinal management route. It records every route it opens
/// and every call made on them, and answers each call with `answer`.
struct Entorhinal {
    opens: AtomicUsize,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    open_fails: bool,
    answer: Answer,
}

impl Entorhinal {
    fn answering(
        answer: impl Fn(&str) -> Result<Value, CallError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        let answer = Arc::new(answer);
        Self::with(Arc::new(move |agent: String| -> Reply {
            let reply = answer(&agent);
            Box::pin(async move { reply })
        }))
    }

    fn unreachable() -> Arc<Self> {
        Arc::new(Self {
            open_fails: true,
            ..Arc::into_inner(Self::answering(|agent| Ok(settled(agent)))).unwrap()
        })
    }

    fn with(answer: Answer) -> Arc<Self> {
        Arc::new(Self {
            opens: AtomicUsize::new(0),
            calls: Arc::default(),
            open_fails: false,
            answer,
        })
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }

    fn asked_about(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .map(|(method, params)| {
                assert_eq!(method, "agent.waiting_for");
                assert_eq!(params.as_object().unwrap().len(), 1, "{params}");
                params["agent_id"].as_str().unwrap().to_owned()
            })
            .collect()
    }
}

impl CatalogOpener for Entorhinal {
    fn open(&self) -> OpenedRoute<'_> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let route = Route {
            calls: self.calls.clone(),
            answer: self.answer.clone(),
        };
        let fails = self.open_fails;
        Box::pin(async move {
            if fails {
                return Err(CallError::Transport);
            }
            Ok(Box::new(route) as Box<dyn CatalogReadRoute>)
        })
    }
}

struct Route {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    answer: Answer,
}

impl CatalogReadRoute for Route {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), params.clone()));
        let agent = params["agent_id"].as_str().unwrap_or_default().to_owned();
        (self.answer)(agent)
    }
}

fn principal(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

fn bound(scope: &str, owner: &str, agent: Option<&str>, parent: Option<&str>) -> AcceptedBindFacts {
    let kind = if parent.is_some() {
        ScopeKind::Ephemeral
    } else {
        ScopeKind::Head
    };
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", scope),
        Some(principal(owner)),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(principal(owner), scope, 1, kind)
            .with_attributes(ScopeAttributes::new().with_agent_id(agent.map(Into::into)))
            .with_parent(parent.map(|parent| ScopeParent::new(principal(owner), parent, 1))),
    ))
}

fn wired(entorhinal: &Arc<Entorhinal>) -> Planes {
    let planes = Planes::new(Arc::new(HealthState::new()));
    planes.agent_data.set_waiting_route(entorhinal.clone());
    planes
}

fn text(reply: &Value) -> String {
    serde_json::to_string(reply).unwrap()
}

#[tokio::test]
async fn a_waiting_agent_is_private_even_with_no_flags_here() {
    let entorhinal = Entorhinal::answering(|agent| Ok(pending(agent)));
    let planes = wired(&entorhinal);
    planes
        .routes
        .insert(2, 1, bound("moved", "prefrontal", Some(AGENT), None));
    assert_eq!(text(&wire_query(&planes, "moved").await), ALL_SOURCES);
    assert_eq!(entorhinal.asked_about(), [AGENT]);
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_agent_not_waiting_is_cleared_whatever_other_agents_wait_for() {
    let entorhinal = Entorhinal::answering(|agent| {
        Ok(if agent == AGENT {
            settled(agent)
        } else {
            pending(agent)
        })
    });
    let planes = wired(&entorhinal);
    planes
        .routes
        .insert(2, 1, bound("here", "prefrontal", Some(AGENT), None));
    planes
        .routes
        .insert(3, 1, bound("elsewhere", "prefrontal", Some(OTHER), None));
    assert_eq!(text(&wire_query(&planes, "here").await), UNMARKED);
    assert_eq!(entorhinal.asked_about(), [AGENT]);
}

#[tokio::test]
async fn an_answer_for_another_agent_does_not_clear() {
    let entorhinal = Entorhinal::answering(|_| Ok(settled(OTHER)));
    let planes = wired(&entorhinal);
    planes
        .routes
        .insert(2, 1, bound("here", "prefrontal", Some(AGENT), None));
    assert_eq!(text(&wire_query(&planes, "here").await), ALL_SOURCES);
    assert_eq!(entorhinal.asked_about(), [AGENT]);
}

#[tokio::test]
async fn refusals_failures_and_malformed_answers_are_private() {
    let answers: Vec<Result<Value, CallError>> = vec![
        // Entorhinal's sample refusal for a caller it does not admit.
        Err(CallError::Refused("caller_forbidden".into(), None)),
        Err(CallError::Refused("unknown_method".into(), None)),
        Err(CallError::Transport),
        Ok(json!({"agent_id":AGENT,"waiting":"false"})),
        Ok(json!({"agent_id":AGENT})),
        Ok(json!({"agent_id":AGENT,"waiting":false,"cut_id":"11223344556677889900aabbccddeeff"})),
        Ok(json!({"agent_id":AGENT,"waiting":false,"since_ms":690})),
        Ok(json!({"agent_id":AGENT,"waiting":false,"extra":true})),
        Ok(json!({"agent_id":null,"waiting":false})),
        Ok(json!([{"agent_id":AGENT,"waiting":false}])),
        Ok(Value::Null),
    ];
    for answer in answers {
        let shown = format!("{answer:?}");
        let entorhinal = Entorhinal::answering(move |_| answer.clone());
        let planes = wired(&entorhinal);
        planes
            .routes
            .insert(2, 1, bound("here", "prefrontal", Some(AGENT), None));
        assert_eq!(
            text(&wire_query(&planes, "here").await),
            ALL_SOURCES,
            "{shown}"
        );
        assert_eq!(entorhinal.asked_about(), [AGENT], "{shown}");
    }
}

#[tokio::test]
async fn a_route_that_cannot_open_is_private() {
    let entorhinal = Entorhinal::unreachable();
    let planes = wired(&entorhinal);
    planes
        .routes
        .insert(2, 1, bound("here", "prefrontal", Some(AGENT), None));
    assert_eq!(text(&wire_query(&planes, "here").await), ALL_SOURCES);
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), 1);
    assert!(entorhinal.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_silent_route_answers_private_within_the_query_budget() {
    let entorhinal = Entorhinal::with(Arc::new(|_: String| -> Reply {
        Box::pin(std::future::pending::<Result<Value, CallError>>())
    }));
    let planes = wired(&entorhinal);
    planes
        .routes
        .insert(2, 1, bound("here", "prefrontal", Some(AGENT), None));
    let started = Instant::now();
    assert_eq!(text(&wire_query(&planes, "here").await), ALL_SOURCES);
    let spent = started.elapsed();
    assert!(
        spent >= Duration::from_millis(900) && spent < Duration::from_secs(1),
        "{spent:?}"
    );
    // A shorter inbound call deadline bounds the whole read instead.
    let started = Instant::now();
    let reply = crate::call_context::CALL_DEADLINE
        .scope(
            started + Duration::from_millis(100),
            wire_query(&planes, "here"),
        )
        .await;
    assert_eq!(text(&reply), ALL_SOURCES);
    let spent = started.elapsed();
    assert!(
        spent >= Duration::from_millis(100) && spent < Duration::from_millis(150),
        "{spent:?}"
    );
}

#[tokio::test]
async fn an_agent_that_cannot_be_resolved_is_private_without_asking_entorhinal() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let mut planes = wired(&entorhinal);
    planes.scopes = Arc::new(crate::scope_watch::ScopeRevocation::with_intervals(
        Duration::from_secs(1),
        Duration::from_millis(5),
    ));
    // No route names the scope's agent, and nobody answers the describe.
    planes
        .routes
        .insert(2, 1, bound("stale", "prefrontal", None, None));
    let (tx, mut rx) = tokio::sync::mpsc::channel(10);
    assert!(planes.scopes.control.connect(&tx));
    assert_eq!(text(&wire_query(&planes, "stale").await), ALL_SOURCES);
    let request = serde_json::from_slice::<Value>(&rx.recv().await.unwrap().body).unwrap();
    assert_eq!(request["op"], "scope.describe");
    assert_eq!(request["owner"]["module_id"], "prefrontal");
    assert!(entorhinal.calls().is_empty());
}

#[tokio::test]
async fn a_described_scope_without_an_agent_is_private_without_asking_entorhinal() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let planes = wired(&entorhinal);
    let (tx, mut rx) = tokio::sync::mpsc::channel(10);
    assert!(planes.scopes.control.connect(&tx));
    let lookup = wire_query(&planes, "stale");
    let answer = async {
        let frame = rx.recv().await.unwrap();
        let stamp = bound("stale", "prefrontal", None, None).scope.unwrap();
        planes.scopes.control.deliver(frame.header.corr, crate::scope_watch::ControlAnswer::Response(json!({"op":"scope.describe","status":"live","owner_synced":true,"owner_configured":true,"daemon_incarnation":"test-daemon","scope_epoch":1,"scope":stamp})));
    };
    let (reply, ()) = tokio::join!(lookup, answer);
    assert_eq!(text(&reply), ALL_SOURCES);
    assert!(entorhinal.calls().is_empty());
}

#[tokio::test]
async fn contradictory_bindings_are_private_without_asking_anyone() {
    for second in [
        bound("shared", "prefrontal", Some(OTHER), None),
        bound("shared", "basal", Some(AGENT), None),
        bound("shared", "basal", None, None),
    ] {
        let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
        let planes = wired(&entorhinal);
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        assert!(planes.scopes.control.connect(&tx));
        planes
            .routes
            .insert(2, 1, bound("shared", "prefrontal", Some(AGENT), None));
        planes.routes.insert(3, 1, second);
        assert_eq!(text(&wire_query(&planes, "shared").await), ALL_SOURCES);
        assert!(entorhinal.calls().is_empty());
        assert!(
            rx.try_recv().is_err(),
            "an ambiguous binding is not described"
        );
    }
}

#[tokio::test]
async fn flags_imported_while_the_query_waits_are_in_its_answer() {
    let planes = Planes::new(Arc::new(HealthState::new()));
    let store = planes.private_content.clone();
    // The move's import lands, and Entorhinal clears its waiting marker,
    // while this query is asking about the agent.
    let entorhinal = Entorhinal::with(Arc::new(move |agent: String| -> Reply {
        let store = store.clone();
        Box::pin(async move {
            assert!(
                store
                    .import_agent(&agent, &BTreeSet::from([Source::DesktopApp]))
                    .await
            );
            Ok(settled(&agent))
        })
    }));
    planes.agent_data.set_waiting_route(entorhinal.clone());
    planes
        .routes
        .insert(2, 1, bound("moved", "prefrontal", Some(AGENT), None));
    assert_eq!(
        text(&wire_query(&planes, "moved").await),
        r#"{"private_content":true,"sources":["desktop_app"]}"#
    );
    assert_eq!(entorhinal.asked_about(), [AGENT]);
}

#[tokio::test]
async fn every_agent_in_the_parent_union_is_asked_about() {
    let entorhinal = Entorhinal::answering(|agent| {
        Ok(if agent == AGENT {
            settled(agent)
        } else {
            pending(agent)
        })
    });
    let planes = wired(&entorhinal);
    planes.routes.insert(
        2,
        1,
        bound("run", "prefrontal", Some(AGENT), Some("parent")),
    );
    planes
        .routes
        .insert(3, 1, bound("parent", "prefrontal", Some(OTHER), None));
    assert_eq!(text(&wire_query(&planes, "run").await), ALL_SOURCES);
    assert_eq!(entorhinal.asked_about(), [AGENT, OTHER]);
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn one_request_per_distinct_agent_over_one_route() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let planes = wired(&entorhinal);
    planes.routes.insert(
        2,
        1,
        bound("run", "prefrontal", Some(AGENT), Some("parent")),
    );
    planes
        .routes
        .insert(3, 1, bound("parent", "prefrontal", Some(AGENT), None));
    planes.routes.insert(
        4,
        1,
        bound("sibling", "prefrontal", Some(OTHER), Some("parent")),
    );
    planes.routes.insert(
        5,
        1,
        bound("sibling", "prefrontal", Some(OTHER), Some("parent")),
    );
    assert_eq!(text(&wire_query(&planes, "run").await), UNMARKED);
    assert_eq!(entorhinal.asked_about(), [AGENT]);
    assert_eq!(text(&wire_query(&planes, "sibling").await), UNMARKED);
    assert_eq!(entorhinal.asked_about(), [AGENT, OTHER, AGENT]);
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_durable_participant_without_its_route_answers_private() {
    let mut planes = Planes::new(Arc::new(HealthState::new()));
    planes.agent_data = Arc::new(crate::agent_data::Participant::unwired_for_test());
    planes
        .routes
        .insert(2, 1, bound("here", "prefrontal", Some(AGENT), None));
    assert_eq!(text(&wire_query(&planes, "here").await), ALL_SOURCES);
}

#[test]
fn entorhinal_samples_decode_to_their_typed_answers() {
    assert_eq!(
        decode(AGENT, &pending(AGENT)),
        Ok(Waiting::Pending {
            cut_id: "11223344556677889900aabbccddeeff".into(),
            since_ms: Some(690),
        })
    );
    assert_eq!(decode(AGENT, &settled(AGENT)), Ok(Waiting::NotWaiting));
    assert_eq!(decode(OTHER, &settled(OTHER)), Ok(Waiting::NotWaiting));
    assert_eq!(decode(AGENT, &settled(OTHER)), Err(Unread::OtherAgent));
    assert_eq!(
        decode(AGENT, &json!({"agent_id":AGENT,"waiting":true})),
        Err(Unread::Malformed)
    );
    assert_eq!(
        decode(
            AGENT,
            &json!({"agent_id":AGENT,"waiting":true,"cut_id":"c1"})
        ),
        Ok(Waiting::Pending {
            cut_id: "c1".into(),
            since_ms: None,
        })
    );
}
