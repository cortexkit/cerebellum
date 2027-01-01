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
const PROOF: &str = "abababababababababababababababababababababababababababababababab";
const SESSION: &str = "283f99f2e03607d7dfd9b0100dd64601";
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
    planes.agent_data = Arc::new(Participant::at_checkpoint_for_test(path.to_owned(), false));
    #[cfg(windows)]
    planes.agent_data.sync_checkpoint_for_test();
    planes.agent_data.set_door(door.clone());
    crate::agent_data_wire::waiting::install(&planes.agent_data, waiting.clone());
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

/// An unreadable local file blocks activation before either legacy
/// confirmation or proof verification.
#[tokio::test]
async fn unreadable_local_labels_refuse_even_a_stale_proof_before_integrity_checks() {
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
        let report = crate::control::health_report(&planes.health, &planes.routes, Some(&planes));
        let subc_protocol::session::ModuleControlResponse::HealthCheck { detail, .. } = report
        else {
            panic!("expected a health report");
        };
        assert!(detail
            .unwrap()
            .contains("The record of private content could not be read."));
        assert_eq!(
            call(&planes, "agent_data.diverged", params()).await,
            json!({"refs":[{"state":"unknown"}]}),
            "v{version}"
        );
        let original = std::fs::read(&path).unwrap();
        let e = refused(&planes, "agent_data.activate", params()).await;
        assert_eq!(e["code"], "unavailable");
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read(&marks).unwrap(), b"unreadable");
        assert!(door.calls.lock().unwrap().is_empty());
    }
}
