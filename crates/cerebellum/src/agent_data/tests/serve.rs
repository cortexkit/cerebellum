//! Serving a version 3 checkpoint, which this build reads but never writes.
//!
//! Queries and `diverged` count the labels activated moves made effective,
//! and never the payloads of an import still waiting for activation. Saved
//! replies replay and the refusals a saved record settles alone answer as
//! on version 2; every other operation is refused before it waits, reads a
//! stream or writes.

use super::*;
use crate::ability_catalog::{
    reader::{CallError, CatalogReadReply, CatalogReadRoute},
    route::{CatalogOpener, OpenedRoute},
};
use crate::private_content::PrivateContent;
use crate::private_content_marks_tests::{bind_tool_scope, head_stamp, query_scopes};
use cerebellum_core::format_floor::FORMAT_FLOOR_FILE;
use std::sync::atomic::{AtomicUsize, Ordering};

const OTHER: &str = "agent-y";
const STAGED: &str = "cccccccccccccccccccccccccccccccc";
const PREPARED: &str = "dddddddddddddddddddddddddddddddd";
const EXPORTED: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const FRESH: &str = "ffffffffffffffffffffffffffffffff";
const PROOF: &str = "abababababababababababababababababababababababababababababababab";
const SESSION: &str = "283f99f2e03607d7dfd9b0100dd64601";
const HOLDER: &str = "02020202020202020202020202020202";
const FLOOR_3: &[u8] = br#"{"version":1,"floors":{"agent-data-cuts":3}}"#;

/// A synthetic Entorhinal route that answers every agent is settled, and
/// counts the calls made on it.
#[derive(Default)]
struct Settled {
    calls: Arc<AtomicUsize>,
}

struct SettledRoute(Arc<AtomicUsize>);

impl CatalogOpener for Settled {
    fn open(&self) -> OpenedRoute<'_> {
        let route = SettledRoute(self.calls.clone());
        Box::pin(async move { Ok(Box::new(route) as Box<dyn CatalogReadRoute>) })
    }
}

impl CatalogReadRoute for SettledRoute {
    fn call(&mut self, _method: &'static str, params: Value) -> CatalogReadReply<'_> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let reply: Result<Value, CallError> =
            Ok(json!({"agent_id":params["agent_id"],"waiting":false}));
        Box::pin(async move { reply })
    }
}

fn refs(owners: &[&str]) -> Value {
    owners
        .iter()
        .map(|owner| json!({"ref_kind":"agent","ref":owner}))
        .collect()
}

fn on(cut: &str, owners: &[&str]) -> Value {
    json!({"refs":refs(owners),"cutId":cut})
}

fn payload(owner: &str, sources: Value) -> Value {
    json!({"v":1,"agent_id":owner,"sources":sources})
}

/// The import of `OTHER` waiting under `STAGED`, carried from another cut.
fn staged_import() -> Value {
    let mut request = on(STAGED, &[OTHER]);
    request["carried"] = json!({"kind":"move","agent_id":OTHER,"streams":[{
        "sessionRef":SESSION,"floor":0,"end":57,
        "digest":"0559714dd398612f7b91e4b27c1bb2db56f6d4e025b5ef831500eb713450fbe5",
    }]});
    Request::decode("agent_data.import", &request)
        .unwrap()
        .with_sorted_refs()
        .params()
}

/// A checkpoint of `version` 2 or 3 holding an aborted cut, an import
/// waiting for activation and a prepared and an exported source cut. In
/// version 3, `AGENT` has an activated label recorded nowhere else.
fn record(version: u64) -> Value {
    let mut document = json!({
        "format_version":version,
        "last":{(AGENT):[]},
        "cuts":{
            (CUT):{
                "step":"aborted","refs":null,"payloads":{},
                "replies":{"agent_data.abort":{"request":params(),"reply":{}}},
            },
            (STAGED):{
                "step":"imported","refs":refs(&[OTHER]),
                "payloads":{(OTHER):payload(OTHER, json!(["person_browser"]))},
                "replies":{"agent_data.import":{"request":staged_import(),"reply":{"items":[]}}},
            },
            (PREPARED):{
                "step":"prepared","refs":refs(&[AGENT]),
                "payloads":{(AGENT):payload(AGENT, json!(["signed_in_site"]))},
                "replies":{"agent_data.prepare":{
                    "request":on(PREPARED, &[AGENT]),"reply":{"items":[],"external":[]},
                }},
            },
            (EXPORTED):{
                "step":"exported","refs":refs(&[AGENT]),
                "payloads":{(AGENT):payload(AGENT, json!([]))},
                "replies":{
                    "agent_data.prepare":{
                        "request":on(EXPORTED, &[AGENT]),"reply":{"items":[],"external":[]},
                    },
                    "agent_data.export":{"request":on(EXPORTED, &[AGENT]),"reply":{"items":[]}},
                },
            },
        },
    });
    if version == 3 {
        document["activated"] = json!({(AGENT):["desktop_app"]});
        document["cuts"][STAGED]["stage"] = json!({"proof":PROOF});
    }
    document
}

/// A durable participant on `path`, wired to `door` and `waiting`, that has
/// read its checkpoint once as startup does.
fn durable(door: &Arc<FakeDoor>, waiting: &Arc<Settled>, path: &Path) -> Planes {
    let mut planes = planes(door);
    planes.agent_data = Arc::new(Participant {
        path: Some(path.to_owned()),
        ..Participant::in_memory()
    });
    planes.agent_data.set_door(door.clone());
    planes.agent_data.set_waiting_route(waiting.clone());
    planes
        .agent_data
        .publish_view_at_start(&planes.private_content);
    planes
}

/// Writes `document` beside a floor naming version 3.
fn materialize(scratch: &Scratch, document: &Value) -> PathBuf {
    let path = scratch.0.join("cuts.json");
    std::fs::write(&path, serde_json::to_vec(document).unwrap()).unwrap();
    std::fs::write(scratch.0.join(FORMAT_FLOOR_FILE), FLOOR_3).unwrap();
    path
}

async fn refused(planes: &Planes, method: &str, params: Value) -> Value {
    let (ty, e) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":method,"params":params}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{method}: {e}");
    e
}

/// Requests a saved record answers alone, with what they get: on version 2
/// and on version 3 alike.
fn answered_from_the_record() -> Vec<(&'static str, Value, Result<Value, &'static str>)> {
    let staged = staged_import();
    let mut kind_changed = staged.clone();
    kind_changed["refs"][0]["ref_kind"] = json!("other");
    let mut streams_changed = staged.clone();
    streams_changed["carried"]["streams"] = json!([]);
    let mut kind_and_streams = streams_changed.clone();
    kind_and_streams["refs"][0]["ref_kind"] = json!("other");
    let mut abort_kind = params();
    abort_kind["refs"][0]["ref_kind"] = json!("other");
    vec![
        // Exact repeats replay their saved replies.
        ("agent_data.abort", params(), Ok(json!({}))),
        ("agent_data.import", staged.clone(), Ok(json!({"items":[]}))),
        (
            "agent_data.prepare",
            on(PREPARED, &[AGENT]),
            Ok(json!({"items":[],"external":[]})),
        ),
        (
            "agent_data.export",
            on(EXPORTED, &[AGENT]),
            Ok(json!({"items":[]})),
        ),
        // A changed repeat is a replay error before its ref kind or
        // carried value is checked.
        ("agent_data.import", kind_changed, Err("id_reused")),
        ("agent_data.abort", abort_kind, Err("id_reused")),
        (
            "agent_data.activate",
            streams_changed,
            Err("carried_changed"),
        ),
        (
            "agent_data.activate",
            kind_and_streams,
            Err("carried_changed"),
        ),
        (
            "agent_data.activate",
            on(STAGED, &[OTHER]),
            Err("carried_changed"),
        ),
        // Steps and ref sets.
        (
            "agent_data.prepare",
            on(STAGED, &[OTHER]),
            Err("invalid_state"),
        ),
        (
            "agent_data.activate",
            on(PREPARED, &[AGENT]),
            Err("invalid_state"),
        ),
        ("agent_data.export", on(FRESH, &[AGENT]), Err("cut_unknown")),
        (
            "agent_data.export",
            on(PREPARED, &[OTHER]),
            Err("invalid_state"),
        ),
    ]
}

#[tokio::test]
async fn saved_records_answer_the_same_on_version_2_and_version_3() {
    for version in [2, 3] {
        let scratch = Scratch::new();
        let path = materialize(&scratch, &record(version));
        let original = std::fs::read(&path).unwrap();
        let door = Arc::new(FakeDoor::default());
        let waiting = Arc::new(Settled::default());
        let planes = durable(&door, &waiting, &path);
        for (method, params, expected) in answered_from_the_record() {
            match expected {
                Ok(reply) => assert_eq!(
                    call(&planes, method, params.clone()).await,
                    reply,
                    "v{version} {method}: {params}"
                ),
                Err(code) => assert_eq!(
                    refused(&planes, method, params.clone()).await["code"],
                    code,
                    "v{version} {method}: {params}"
                ),
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), original, "v{version}");
        assert!(door.calls.lock().unwrap().is_empty(), "v{version}");
        assert_eq!(waiting.calls.load(Ordering::SeqCst), 0, "v{version}");
    }
}

#[tokio::test]
async fn version_3_serves_reads_and_refuses_every_fresh_write_before_any_work() {
    let scratch = Scratch::new();
    let path = materialize(&scratch, &record(3));
    let original = std::fs::read(&path).unwrap();
    let door = Arc::new(FakeDoor::default());
    let waiting = Arc::new(Settled::default());
    let planes = durable(&door, &waiting, &path);
    let not_written = unavailable("checkpoint version 3 is not written by this build").message;

    // Each of these passes every check a saved record settles. Without the
    // refusal, the import would read the door and apply its labels, the
    // export would upload, the late import and the prepare would ask
    // Entorhinal, and every one would save.
    let mut late = on(FRESH, &[AGENT]);
    late["carried"] = json!({"kind":"late","agent_id":AGENT,"streams":[]});
    let mut release = on(EXPORTED, &[AGENT]);
    release["holder"] = json!(HOLDER);
    for (method, params) in [
        ("agent_data.import", on(FRESH, &[AGENT])),
        ("agent_data.import", late),
        ("agent_data.prepare", on(FRESH, &[AGENT])),
        ("agent_data.export", on(PREPARED, &[AGENT])),
        ("agent_data.activate", staged_import()),
        ("agent_data.abort", on(STAGED, &[OTHER])),
        ("agent_data.abort", on(FRESH, &[AGENT])),
        ("agent_data.release", release),
    ] {
        let e = refused(&planes, method, params.clone()).await;
        assert_eq!(e["code"], "unavailable", "{method}: {params}");
        assert_eq!(e["message"], not_written, "{method}: {params}");
        assert!(door.calls.lock().unwrap().is_empty(), "{method}: {params}");
        assert_eq!(waiting.calls.load(Ordering::SeqCst), 0, "{method}");
        assert_eq!(std::fs::read(&path).unwrap(), original, "{method}");
    }

    // Reads answer. describe is exactly what earlier builds answer.
    assert_eq!(
        serde_json::to_vec(&call(&planes, "agent_data.describe", json!({})).await).unwrap(),
        serde_json::to_vec(&json!({
            "ref_kinds":["agent"],
            "stores":[{"name":"cerebellum-marks/v1","sync_class":"agent"}],
            "external":false,
            "archive":true,
            "formats":{"writes":{"agent":"cerebellum-flags/1"},"reads":["cerebellum-flags/1"]},
        }))
        .unwrap()
    );
    assert_eq!(
        call(
            &planes,
            "agent_data.busy",
            json!({"refs":refs(&[AGENT, OTHER])})
        )
        .await,
        json!({"refs":[{"state":"idle"},{"state":"idle"}]})
    );
    for (cut, step) in [
        (CUT, "aborted"),
        (STAGED, "imported"),
        (PREPARED, "prepared"),
        (EXPORTED, "exported"),
        (FRESH, "none"),
    ] {
        assert_eq!(
            call(&planes, "agent_data.status", on(cut, &[AGENT])).await,
            json!({"step":step})
        );
    }
    // The activated label is past `AGENT`'s recorded empty set; the staged
    // label of `OTHER` is not held here at all.
    assert_eq!(
        call(&planes, "agent_data.diverged", on(FRESH, &[AGENT, OTHER])).await,
        json!({"refs":[{"state":"advanced"},{"state":"at_cut"}]})
    );
    assert_eq!(
        answer_for(&planes, AGENT),
        json!({"private_content":true,"sources":["desktop_app"]})
    );
    assert_eq!(
        answer_for(&planes, OTHER),
        json!({"private_content":false,"sources":[]})
    );
    assert_eq!(
        planes.private_content.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp])
    );
    assert!(planes.private_content.export_agent(OTHER).is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        std::fs::read(scratch.0.join(FORMAT_FLOOR_FILE)).unwrap(),
        FLOOR_3
    );
    assert!(door.calls.lock().unwrap().is_empty());
    assert_eq!(waiting.calls.load(Ordering::SeqCst), 0);
}

/// The same checkpoint without its activated label answers `at_cut`, so the
/// `advanced` above comes from the activated label alone.
#[tokio::test]
async fn without_the_activated_label_the_same_agent_is_at_the_cut() {
    let mut document = record(3);
    document["activated"] = json!({});
    let scratch = Scratch::new();
    let path = materialize(&scratch, &document);
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &Arc::new(Settled::default()), &path);
    assert_eq!(
        call(&planes, "agent_data.diverged", on(FRESH, &[AGENT, OTHER])).await,
        json!({"refs":[{"state":"at_cut"},{"state":"at_cut"}]})
    );
    assert_eq!(
        answer_for(&planes, AGENT),
        json!({"private_content":false,"sources":[]})
    );
}

/// An activated `Unattributed` closes a query exactly as a stored one does,
/// even beside a concrete label of the session's own, through the full
/// query path, before and after both stores reopen.
#[tokio::test]
async fn an_activated_unattributed_label_closes_a_query_with_a_concrete_hit() {
    let scratch = Scratch::new();
    let checkpoint = materialize(
        &scratch,
        &json!({
            "format_version":3,"cuts":{},
            "activated":{(AGENT):["unattributed"],(OTHER):["signed_in_site"]},
        }),
    );
    let marks = scratch.0.join("private-content").join("marks.json");
    let door = Arc::new(FakeDoor::default());
    let waiting = Arc::new(Settled::default());
    let open = |now: u64| {
        let mut planes = planes(&door);
        planes.private_content = Arc::new(PrivateContent::open_at(marks.clone(), now));
        planes
            .private_content
            .set_write_deadline(crate::test_support::HANG_GUARD);
        planes.agent_data = durable(&door, &waiting, &checkpoint).agent_data;
        planes
            .agent_data
            .publish_view_at_start(&planes.private_content);
        planes
    };
    let now = crate::wall_clock_ms();
    let mut planes = open(now);
    for round in ["first", "reopened"] {
        if round == "reopened" {
            planes.private_content.shut_down_cleanly_at(now);
            planes = open(now);
        }
        assert_eq!(planes.private_content.health(), "loaded", "{round}");
        // Each round marks sessions of its own: the label file may project
        // an earlier round's marks into a form that closes those sessions
        // after a reload.
        let stamps = [
            head_stamp(&format!("closed-{round}"), AGENT),
            head_stamp(&format!("control-{round}"), OTHER),
        ];
        for (channel, stamp) in (2..).zip(&stamps) {
            planes
                .private_content
                .mark_exact_at(stamp, Retention::Head, Source::PersonBrowser, now)
                .await;
            planes.routes.insert(channel, 1, bind_tool_scope(stamp));
        }
        let closed = query_scopes(&planes, &stamps[0], None).await;
        assert_eq!(closed, closed_answer(), "{round}");
        assert_eq!(
            planes.private_content.answer_exact_at(&stamps[0], now),
            closed_answer(),
            "{round}"
        );
        // The store is healthy: the other agent's session is answered with
        // its own and its activated labels, not closed.
        let control = query_scopes(&planes, &stamps[1], None).await;
        assert_eq!(
            control,
            json!({"private_content":true,"sources":["person_browser","signed_in_site"]}),
            "{round}"
        );
    }
    assert!(waiting.calls.load(Ordering::SeqCst) > 0);
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn privacy_query_recovers_the_view_after_a_failed_startup_read() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(scratch.0.join(FORMAT_FLOOR_FILE), FLOOR_3).unwrap();
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &Arc::new(Settled::default()), &path);
    let health = || {
        json!(crate::control::health_report(
            &planes.health,
            &planes.routes,
            Some(&planes),
        ))["metrics"]["privateContentStore"]
            .clone()
    };
    let stamp = head_stamp("recover-view", AGENT);
    planes.routes.insert(2, 1, bind_tool_scope(&stamp));

    assert_eq!(answer_for(&planes, AGENT), closed_answer());
    assert_eq!(health(), "activated_view_unavailable");
    materialize(&scratch, &record(3));

    assert_eq!(
        query_scopes(&planes, &stamp, None).await,
        json!({"private_content":true,"sources":["desktop_app"]}),
    );
    assert_eq!(health(), "loaded");
    assert_eq!(
        answer_for(&planes, OTHER),
        json!({"private_content":false,"sources":[]}),
    );
}

#[tokio::test(start_paused = true)]
async fn failed_privacy_retry_does_not_reread_for_thirty_seconds() {
    use std::time::Duration;

    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(scratch.0.join(FORMAT_FLOOR_FILE), FLOOR_3).unwrap();
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &Arc::new(Settled::default()), &path);
    let stamp = head_stamp("retry-view", AGENT);
    planes.routes.insert(2, 1, bind_tool_scope(&stamp));

    // The first privacy retry still finds the checkpoint missing.
    assert_eq!(query_scopes(&planes, &stamp, None).await, closed_answer());
    assert_eq!(
        planes.private_content.health(),
        "activated_view_unavailable"
    );

    // If a second query reads the repaired file early, its answer changes.
    materialize(&scratch, &record(3));
    tokio::time::advance(Duration::from_secs(29)).await;
    assert_eq!(query_scopes(&planes, &stamp, None).await, closed_answer());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(
        query_scopes(&planes, &stamp, None).await,
        json!({"private_content":true,"sources":["desktop_app"]}),
    );
}

#[tokio::test]
async fn retry_publishes_before_a_request_can_publish_a_newer_view() {
    use std::{
        future::{poll_fn, Future},
        task::Poll,
    };
    use tokio::sync::oneshot;

    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(scratch.0.join(FORMAT_FLOOR_FILE), FLOOR_3).unwrap();
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &Arc::new(Settled::default()), &path);
    materialize(&scratch, &record(3));

    let (read, paused) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    *planes.agent_data.after_retry_read.lock().unwrap() = Some(Box::new(move || {
        read.send(()).unwrap();
        wait.blocking_recv().unwrap();
    }));
    let mut retry = tokio::spawn({
        let participant = planes.agent_data.clone();
        let marks = planes.private_content.clone();
        async move { participant.retry_view(&marks).await }
    });
    tokio::select! {
        reached = paused => reached.unwrap(),
        done = &mut retry => panic!("retry finished before pausing: {done:?}"),
    }

    let mut newer = record(3);
    newer["activated"][AGENT] = json!(["signed_in_site"]);
    materialize(&scratch, &newer);
    let request = Request::decode(Op::Describe.method(), &json!({})).unwrap();
    let mut describe = std::pin::pin!(planes.agent_data.execute(&planes.private_content, request));
    let retry_holds_checkpoint = planes.agent_data.state.try_lock().is_err();
    let while_paused = if retry_holds_checkpoint {
        // Poll once to start the real request without waiting on the retry.
        poll_fn(|cx| Poll::Ready(describe.as_mut().poll(cx))).await
    } else {
        // If the lock is free, finish the newer read before the retry can
        // publish, making a stale overwrite observable rather than a race.
        Poll::Ready(describe.as_mut().await)
    };
    resume.send(()).unwrap();
    retry.await.unwrap();

    let waited = while_paused.is_pending();
    match while_paused {
        Poll::Pending => describe.await,
        Poll::Ready(reply) => reply,
    }
    .unwrap();
    assert_eq!(
        answer_for(&planes, AGENT),
        json!({"private_content":true,"sources":["signed_in_site"]}),
        "the retry must not overwrite the newer view",
    );
    assert!(waited, "describe must wait for the retry to publish");
}

/// Startup reads the activated labels from the checkpoint, writes nothing
/// there, and the label file never stores them.
#[tokio::test]
async fn startup_reads_the_activated_labels_and_the_label_file_never_stores_them() {
    let home = Scratch::new();
    let directory = home.0.join("cortexkit/cerebellum/agent-data");
    cerebellum_core::private_fs::create_dir_all(&directory).unwrap();
    let checkpoint = serde_json::to_vec(&json!({
        "format_version":3,"cuts":{},"activated":{(AGENT):["desktop_app"]},
    }))
    .unwrap();
    std::fs::write(directory.join("cuts.json"), &checkpoint).unwrap();
    std::fs::write(directory.join(FORMAT_FLOOR_FILE), FLOOR_3).unwrap();
    let marks = home.0.join("private-content").join("marks.json");
    let now = crate::wall_clock_ms();

    let participant = Participant::with_data_home(Some(&home.0));
    let store = Arc::new(PrivateContent::open_at(marks.clone(), now));
    store.set_write_deadline(crate::test_support::HANG_GUARD);
    // Before startup reads the checkpoint, the store holds no activated
    // labels; production starts closed until this read.
    assert!(store.export_agent(AGENT).is_empty());
    participant.publish_view_at_start(&store);
    assert_eq!(
        store.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp])
    );
    assert_eq!(
        std::fs::read(directory.join("cuts.json")).unwrap(),
        checkpoint
    );
    assert_eq!(
        std::fs::read(directory.join(FORMAT_FLOOR_FILE)).unwrap(),
        FLOOR_3
    );

    // A label write stores this computer's own labels only.
    store
        .mark_exact_at(
            &head_stamp("own", OTHER),
            Retention::Head,
            Source::PersonBrowser,
            now,
        )
        .await;
    let written = String::from_utf8(std::fs::read(&marks).unwrap()).unwrap();
    assert!(written.contains(OTHER), "{written}");
    assert!(!written.contains(AGENT), "{written}");
    store.shut_down_cleanly_at(now);
    let reopened = PrivateContent::open_at(marks, now);
    assert!(reopened.export_agent(AGENT).is_empty());
    assert_eq!(
        reopened.export_agent(OTHER),
        BTreeSet::from([Source::PersonBrowser])
    );
}

/// With the local label file unreadable, this build keeps the earlier
/// answers: `diverged` compares a fail-closed set, so it is `advanced`, and
/// a version 2 activation is bookkeeping. On version 3 the activation is a
/// fresh write, refused as every other.
#[tokio::test]
async fn unreadable_local_labels_keep_the_earlier_diverged_and_activation() {
    for version in [2, 3] {
        let scratch = Scratch::new();
        let mut document = json!({
            "format_version":version,
            "last":{(AGENT):["desktop_app"]},
            "cuts":{(CUT):{
                "step":"imported","refs":refs(&[AGENT]),
                "payloads":{(AGENT):payload(AGENT, json!(["desktop_app"]))},
                "replies":{"agent_data.import":{"request":params(),"reply":{"items":[]}}},
            }},
        });
        if version == 3 {
            document["activated"] = json!({});
            document["cuts"][CUT]["stage"] = json!({"proof":PROOF});
        }
        let path = materialize(&scratch, &document);
        let marks = scratch.0.join("private-content").join("marks.json");
        cerebellum_core::private_fs::create_dir_all(marks.parent().unwrap()).unwrap();
        std::fs::write(&marks, b"unreadable").unwrap();
        let door = Arc::new(FakeDoor::default());
        let mut planes = durable(&door, &Arc::new(Settled::default()), &path);
        planes.private_content = Arc::new(PrivateContent::open_at(
            marks.clone(),
            crate::wall_clock_ms(),
        ));
        assert_eq!(planes.private_content.health(), "unreadable");
        assert_eq!(
            call(&planes, "agent_data.diverged", params()).await,
            json!({"refs":[{"state":"advanced"}]}),
            "v{version}"
        );
        if version == 2 {
            assert_eq!(
                call(&planes, "agent_data.activate", params()).await,
                json!({})
            );
            let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["format_version"], 2);
            assert_eq!(saved["cuts"][CUT]["step"], "activated");
            assert!(saved.get("activated").is_none());
        } else {
            let original = std::fs::read(&path).unwrap();
            let e = refused(&planes, "agent_data.activate", params()).await;
            assert_eq!(e["code"], "unavailable");
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        assert_eq!(std::fs::read(&marks).unwrap(), b"unreadable");
        assert!(door.calls.lock().unwrap().is_empty());
    }
}
