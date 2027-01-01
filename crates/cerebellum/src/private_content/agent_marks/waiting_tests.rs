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
    private_content_marks_tests::{
        bind_tool_scope, exact_scope, head_stamp, program_stamp, query_scopes, query_wire,
        Supervisor,
    },
    HealthState,
};
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
};
use subc_protocol::{scope::ScopeStamp, Principal};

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

fn bind_head(planes: &Planes, channel: u16, scope: &str, agent: &str) -> ScopeStamp {
    let stamp = head_stamp(scope, agent);
    planes.routes.insert(channel, 1, bind_tool_scope(&stamp));
    stamp
}

fn wired(entorhinal: &Arc<Entorhinal>) -> Planes {
    let planes = Planes::new(Arc::new(HealthState::new()));
    crate::agent_data_wire::waiting::install(&planes.agent_data, entorhinal.clone());
    planes
}

fn text(reply: &Value) -> String {
    serde_json::to_string(reply).unwrap()
}

#[tokio::test]
async fn a_waiting_agent_is_private_even_with_no_flags_here() {
    let entorhinal = Entorhinal::answering(|agent| Ok(pending(agent)));
    let planes = wired(&entorhinal);
    let moved = bind_head(&planes, 2, "moved", AGENT);
    assert_eq!(
        text(&query_scopes(&planes, &moved, None).await),
        ALL_SOURCES
    );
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
    let here = bind_head(&planes, 2, "here", AGENT);
    bind_head(&planes, 3, "elsewhere", OTHER);
    assert_eq!(text(&query_scopes(&planes, &here, None).await), UNMARKED);
    assert_eq!(entorhinal.asked_about(), [AGENT]);
}

#[tokio::test]
async fn an_answer_for_another_agent_does_not_clear() {
    let entorhinal = Entorhinal::answering(|_| Ok(settled(OTHER)));
    let planes = wired(&entorhinal);
    let here = bind_head(&planes, 2, "here", AGENT);
    assert_eq!(text(&query_scopes(&planes, &here, None).await), ALL_SOURCES);
    assert_eq!(entorhinal.asked_about(), [AGENT]);
}

#[tokio::test]
async fn refusals_failures_and_malformed_answers_are_private() {
    use crate::ability_catalog::route::decode_response;
    use cortexkit_role_agent_data::waiting_for::METHOD;

    let duplicate =
        format!(r#"{{"result":{{"agent_id":"{AGENT}","waiting":true,"waiting":false}}}}"#);
    let answers: Vec<Result<Value, CallError>> = vec![
        // Entorhinal's sample refusal for a caller it does not admit.
        Err(CallError::Refused("caller_forbidden".into(), None)),
        Err(CallError::Refused("unknown_method".into(), None)),
        Err(CallError::Transport),
        Ok(json!({"agent_id":AGENT,"waiting":"false"})),
        Ok(json!({"agent_id":AGENT})),
        Ok(json!({"agent_id":AGENT,"waiting":false,"cut_id":"11223344556677889900aabbccddeeff"})),
        Ok(json!({"agent_id":AGENT,"waiting":true,"cut_id":"malformed"})),
        decode_response(METHOD, duplicate.as_bytes()),
        Ok(json!({"agent_id":AGENT,"waiting":false,"extra":true})),
        Ok(json!({"agent_id":null,"waiting":false})),
        Ok(json!([{"agent_id":AGENT,"waiting":false}])),
        Ok(Value::Null),
    ];
    for answer in answers {
        let shown = format!("{answer:?}");
        let entorhinal = Entorhinal::answering(move |_| answer.clone());
        let planes = wired(&entorhinal);
        let here = bind_head(&planes, 2, "here", AGENT);
        assert_eq!(
            text(&query_scopes(&planes, &here, None).await),
            ALL_SOURCES,
            "{shown}"
        );
        assert_eq!(entorhinal.asked_about(), [AGENT], "{shown}");
    }
}

#[tokio::test]
async fn settled_answers_with_optional_metadata_do_not_clear_private_content() {
    for answer in [
        json!({"agent_id":AGENT,"waiting":false,"since_ms":690}),
        json!({"agent_id":AGENT,"waiting":false,"since_ms":null}),
        json!({"agent_id":AGENT,"waiting":false,"cut_id":null}),
    ] {
        let entorhinal = Entorhinal::answering(move |_| Ok(answer.clone()));
        let planes = wired(&entorhinal);
        let here = bind_head(&planes, 2, "here", AGENT);
        assert_eq!(text(&query_scopes(&planes, &here, None).await), ALL_SOURCES);
        assert_eq!(entorhinal.asked_about(), [AGENT]);
    }
}

#[tokio::test]
async fn a_route_that_cannot_open_is_private() {
    let entorhinal = Entorhinal::unreachable();
    let planes = wired(&entorhinal);
    let here = bind_head(&planes, 2, "here", AGENT);
    assert_eq!(text(&query_scopes(&planes, &here, None).await), ALL_SOURCES);
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), 1);
    assert!(entorhinal.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_silent_route_answers_private_within_the_query_budget() {
    let entorhinal = Entorhinal::with(Arc::new(|_: String| -> Reply {
        Box::pin(std::future::pending::<Result<Value, CallError>>())
    }));
    let planes = wired(&entorhinal);
    let here = bind_head(&planes, 2, "here", AGENT);
    let tuple = exact_scope(&here);
    let describes = [(tuple.clone(), Some(&here))];
    let mut supervisor = Supervisor::connect(&planes);
    let started = Instant::now();
    let reply = supervisor
        .run(&describes, query_wire(&planes, &tuple, None))
        .await;
    assert_eq!(text(&reply), ALL_SOURCES);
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
            supervisor.run(&describes, query_wire(&planes, &tuple, None)),
        )
        .await;
    assert_eq!(text(&reply), ALL_SOURCES);
    let spent = started.elapsed();
    assert!(
        spent >= Duration::from_millis(100) && spent < Duration::from_millis(150),
        "{spent:?}"
    );
    assert_eq!(entorhinal.asked_about(), [AGENT, AGENT]);
}

#[tokio::test]
async fn an_agent_that_cannot_be_resolved_is_private_without_asking_entorhinal() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let mut planes = wired(&entorhinal);
    planes.scopes = Arc::new(crate::scope_watch::ScopeRevocation::with_intervals(
        Duration::from_secs(1),
        Duration::from_millis(5),
    ));
    // A cached route names the agent, but the supervisor never answers.
    let stale = bind_head(&planes, 2, "stale", AGENT);
    let tuple = exact_scope(&stale);
    let mut supervisor = Supervisor::connect(&planes);
    let (reply, _) = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        tokio::join!(
            query_wire(&planes, &tuple, None),
            supervisor.describe(&tuple)
        )
    })
    .await
    .expect("the query must finish even when the supervisor never replies");
    assert_eq!(text(&reply), ALL_SOURCES);
    supervisor.assert_idle();
    assert!(entorhinal.calls().is_empty());
}

#[tokio::test]
async fn a_described_scope_without_an_agent_is_private_without_asking_entorhinal() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let planes = wired(&entorhinal);
    let mut stale = head_stamp("stale", AGENT);
    stale.attributes.agent_id = None;
    let reply = query_scopes(&planes, &stale, None).await;
    assert_eq!(text(&reply), ALL_SOURCES);
    assert!(entorhinal.calls().is_empty());
}

#[tokio::test]
async fn contradictory_bindings_for_one_exact_tuple_stay_private() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let planes = wired(&entorhinal);
    let first = bind_head(&planes, 2, "shared", AGENT);
    bind_head(&planes, 3, "shared", OTHER);
    assert_eq!(
        text(&query_scopes(&planes, &first, None).await),
        ALL_SOURCES
    );
    assert!(entorhinal.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn query_rejects_live_agent_mismatches_before_the_move_wait() {
    let parent = head_stamp("parent", AGENT);
    let child = program_stamp("run", AGENT, &parent);
    for (side, stamp) in [("child", &child), ("parent", &parent)] {
        for agent_id in [None, Some(""), Some(OTHER)] {
            let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
            let planes = wired(&entorhinal);
            let mut live = stamp.clone();
            live.attributes.agent_id = agent_id.map(str::to_owned);
            planes.routes.insert(2, 1, bind_tool_scope(&live));

            let reply = query_scopes(&planes, &child, Some(&parent)).await;
            assert_eq!(
                entorhinal.opens.load(Ordering::SeqCst),
                0,
                "{side} {agent_id:?}"
            );
            assert!(entorhinal.calls().is_empty(), "{side} {agent_id:?}");
            assert_eq!(text(&reply), ALL_SOURCES, "{side} {agent_id:?}");
        }
    }
}

#[tokio::test]
async fn the_same_ref_and_epoch_under_another_owner_do_not_make_a_tuple_ambiguous() {
    let entorhinal = Entorhinal::answering(|agent| {
        Ok(if agent == AGENT {
            settled(agent)
        } else {
            pending(agent)
        })
    });
    let planes = wired(&entorhinal);
    let first = bind_head(&planes, 2, "shared", AGENT);
    let mut second = head_stamp("shared", OTHER);
    second.owner = Principal::Reserved {
        module_id: "basal".into(),
    };
    planes.routes.insert(3, 1, bind_tool_scope(&second));
    assert_eq!(text(&query_scopes(&planes, &first, None).await), UNMARKED);
    assert_eq!(entorhinal.asked_about(), [AGENT]);
}

#[tokio::test]
async fn a_new_epoch_for_the_same_ref_cannot_answer_for_the_old_session() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let planes = wired(&entorhinal);
    let old = bind_head(&planes, 2, "reused", AGENT);
    let mut current = head_stamp("reused", OTHER);
    current.scope_epoch = 2;
    let old_tuple = exact_scope(&old);
    let current_tuple = exact_scope(&current);
    let mut supervisor = Supervisor::connect(&planes);
    let refused = supervisor
        .run(
            &[(old_tuple.clone(), Some(&current))],
            query_wire(&planes, &old_tuple, None),
        )
        .await;
    assert_eq!(text(&refused), ALL_SOURCES);
    assert!(entorhinal.calls().is_empty());

    let accepted = supervisor
        .run(
            &[(current_tuple.clone(), Some(&current))],
            query_wire(&planes, &current_tuple, None),
        )
        .await;
    assert_eq!(text(&accepted), UNMARKED);
    assert_eq!(entorhinal.asked_about(), [OTHER]);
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
    crate::agent_data_wire::waiting::install(&planes.agent_data, entorhinal.clone());
    let moved = bind_head(&planes, 2, "moved", AGENT);
    assert_eq!(
        text(&query_scopes(&planes, &moved, None).await),
        r#"{"private_content":true,"sources":["desktop_app"]}"#
    );
    assert_eq!(entorhinal.asked_about(), [AGENT]);
}

#[tokio::test]
async fn query_rechecks_live_bindings_and_epochs_after_the_move_wait() {
    use crate::private_content::format_tests::Scratch;
    use crate::private_content_marks_tests::FRESH_AND_V4;
    use crate::scope_watch::ScopeKey;

    let actions = [
        "different parent agent",
        "different child agent",
        "agentless parent",
        "agentless child",
        "end",
        "advance",
        "closed",
        "flag",
    ];
    for (seed, action) in actions
        .into_iter()
        .flat_map(|action| FRESH_AND_V4.map(|seed| (seed, action)))
    {
        let scratch = Scratch::new();
        if let Some(seed) = seed {
            fs::write(scratch.marks(), seed).unwrap();
        }
        let mut planes = Planes::new(Arc::new(HealthState::new()));
        planes.private_content = Arc::new(PrivateContent::open(scratch.marks()));
        planes
            .private_content
            .set_write_deadline(crate::test_support::HANG_GUARD);
        let parent = bind_head(&planes, 3, "parent", AGENT);
        let child = program_stamp("run", AGENT, &parent);
        if action != "flag" {
            planes
                .private_content
                .mark_exact_at(
                    &child,
                    Retention::Run,
                    Source::DesktopApp,
                    crate::wall_clock_ms(),
                )
                .await;
        }
        let before = if seed.is_some() || action != "flag" {
            Some(fs::read(scratch.marks()).unwrap())
        } else {
            assert!(!scratch.marks().exists());
            None
        };
        let entorhinal = Entorhinal::with(Arc::new({
            let scope = Arc::clone(&planes.scopes);
            let routes = planes.routes.clone();
            let store = Arc::clone(&planes.private_content);
            let parent = parent.clone();
            let child = child.clone();
            move |agent: String| -> Reply {
                let (scope, routes, store, mut parent, mut child) = (
                    scope.clone(),
                    routes.clone(),
                    store.clone(),
                    parent.clone(),
                    child.clone(),
                );
                Box::pin(async move {
                    match action {
                        "different parent agent" => {
                            parent.attributes.agent_id = Some(OTHER.into());
                            scope.note_capture_epoch(&parent);
                            routes.insert(4, 1, bind_tool_scope(&parent));
                        }
                        "different child agent" => {
                            child.attributes.agent_id = Some(OTHER.into());
                            scope.note_capture_epoch(&child);
                            routes.insert(4, 1, bind_tool_scope(&child));
                        }
                        "agentless parent" => {
                            parent.attributes.agent_id = None;
                            routes.insert(4, 1, bind_tool_scope(&parent));
                        }
                        "agentless child" => {
                            child.attributes.agent_id = None;
                            routes.insert(4, 1, bind_tool_scope(&child));
                        }
                        "end" => scope.record_capture_end(&ScopeKey::from_stamp(&parent)),
                        "advance" => {
                            parent.scope_epoch += 1;
                            scope.note_capture_epoch(&parent);
                            routes.insert(4, 1, bind_tool_scope(&parent));
                        }
                        "closed" => assert!(routes.remove(3, 1).is_some()),
                        "flag" => {
                            store
                                .mark_exact_at(
                                    &child,
                                    Retention::Run,
                                    Source::DesktopApp,
                                    crate::wall_clock_ms(),
                                )
                                .await
                        }
                        _ => unreachable!(),
                    }
                    Ok(settled(&agent))
                })
            }
        }));
        crate::agent_data_wire::waiting::install(&planes.agent_data, entorhinal.clone());
        let tuple = exact_scope(&child);
        let head_tuple = exact_scope(&parent);
        let reply = Supervisor::connect(&planes)
            .run(
                &[
                    (tuple.clone(), Some(&child)),
                    (head_tuple.clone(), Some(&parent)),
                ],
                query_wire(&planes, &tuple, Some(&head_tuple)),
            )
            .await;
        planes.private_content.wait_for_writer().await;
        let disk = load(&scratch.marks()).unwrap().unwrap();
        assert_eq!(disk.version, 4, "{action}");
        assert!(disk.heads.is_empty() && disk.runs.is_empty(), "{action}");
        assert_eq!(entorhinal.asked_about(), [AGENT], "{action}");
        if matches!(action, "flag" | "closed") {
            assert_eq!(
                text(&reply),
                r#"{"private_content":true,"sources":["desktop_app"]}"#
            );
            assert_eq!(
                disk.sessions.heads[&SessionKey::from_stamp(&parent).unwrap()].marks
                    [&Source::DesktopApp]
                    .agent(),
                Some(AGENT)
            );
        } else {
            assert_eq!(text(&reply), ALL_SOURCES, "{action}");
            assert!(disk.sessions.heads.is_empty(), "{action}");
            assert_eq!(
                fs::read(scratch.marks()).unwrap(),
                before.unwrap(),
                "{action}"
            );
            assert_eq!(
                text(
                    &planes
                        .private_content
                        .answer_exact_at(&parent, crate::wall_clock_ms())
                ),
                UNMARKED,
                "{action}"
            );
        }
    }
}

#[tokio::test]
async fn a_link_to_another_fonso_neither_reads_nor_transfers_marks() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let planes = wired(&entorhinal);
    let parent = bind_head(&planes, 3, "parent", OTHER);
    let child = program_stamp("run", AGENT, &parent);
    planes.routes.insert(2, 1, bind_tool_scope(&child));
    planes
        .private_content
        .mark("run", Retention::Run, Source::DesktopApp)
        .await;
    assert_eq!(
        text(&query_scopes(&planes, &child, Some(&parent)).await),
        ALL_SOURCES
    );
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), 0);
    assert!(entorhinal.asked_about().is_empty());
    assert_eq!(text(&query_scopes(&planes, &parent, None).await), UNMARKED);
    assert_eq!(entorhinal.asked_about(), [OTHER]);
}

#[tokio::test]
async fn one_move_check_for_a_program_and_head_of_the_same_fonso() {
    let entorhinal = Entorhinal::answering(|agent| Ok(settled(agent)));
    let planes = wired(&entorhinal);
    let parent = bind_head(&planes, 3, "parent", AGENT);
    let child = program_stamp("run", AGENT, &parent);
    let sibling = program_stamp("sibling", AGENT, &parent);
    planes.routes.insert(2, 1, bind_tool_scope(&child));
    planes.routes.insert(4, 1, bind_tool_scope(&sibling));
    planes.routes.insert(5, 1, bind_tool_scope(&sibling));
    assert_eq!(
        text(&query_scopes(&planes, &child, Some(&parent)).await),
        UNMARKED
    );
    assert_eq!(entorhinal.asked_about(), [AGENT]);
    assert_eq!(
        text(&query_scopes(&planes, &sibling, Some(&parent)).await),
        UNMARKED
    );
    assert_eq!(entorhinal.asked_about(), [AGENT, AGENT]);
    assert_eq!(entorhinal.opens.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_durable_participant_without_its_route_answers_private() {
    let mut planes = Planes::new(Arc::new(HealthState::new()));
    planes.agent_data = Arc::new(crate::agent_data::Participant::unwired_for_test());
    let here = bind_head(&planes, 2, "here", AGENT);
    assert_eq!(text(&query_scopes(&planes, &here, None).await), ALL_SOURCES);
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
            &json!({"agent_id":AGENT,"waiting":true,"cut_id":"11223344556677889900aabbccddeeff"})
        ),
        Ok(Waiting::Pending {
            cut_id: "11223344556677889900aabbccddeeff".into(),
            since_ms: None,
        })
    );
}
