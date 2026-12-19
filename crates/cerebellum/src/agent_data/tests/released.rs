//! After `release`, the released agent's tool calls are refused here.
//!
//! The refusal holds for both release targets, survives a restart, and is
//! lifted by a move back or a restore once its `activate` succeeds. A tool
//! call that was already running when `release` began finishes before
//! `release` answers.

use super::*;
use crate::private_content_marks_tests::{bind_tool_scope, head_stamp};

const BACK: &str = "dddddddddddddddddddddddddddddddd";
const ARCHIVE_ID: &str = "0123456789abcdef0123456789abcdef";
const HOLDER_BOX: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "agent-y";
const COMPUTER_MESSAGE: &str = "This Fonso now lives on another computer, so Browser and \
                                Computer Use here doesn't run its calls.";
const ARCHIVE_MESSAGE: &str =
    "This Fonso was moved into an archive, so Browser and Computer Use here doesn't run its calls.";

fn cut(id: &str) -> Value {
    json!({"refs":[{"ref_kind":"agent","ref":AGENT}],"cutId":id})
}

fn to_computer() -> Value {
    let mut release = cut(CUT);
    release["holder"] = json!("02020202020202020202020202020202");
    release["holderBox"] = json!(HOLDER_BOX);
    release
}

fn to_archive() -> Value {
    let mut release = cut(CUT);
    release["archive"] = json!(ARCHIVE_ID);
    release
}

/// Bind a head tool route for `agent` on `channel`, as prefrontal would.
fn bind(planes: &Planes, channel: u16, agent: &str) -> AcceptedBindFacts {
    let facts = bind_tool_scope(&head_stamp(&format!("scope-{channel}"), agent));
    planes.routes.insert(channel, 1, facts.clone());
    facts
}

fn admitted(planes: &Planes, facts: &AcceptedBindFacts) -> bool {
    planes.agent_data.admit_call(facts).is_ok()
}

/// Send a tool call on `channel` and return the first frame it answers with.
async fn tool_call(planes: &Planes, channel: u16) -> (FrameType, Value) {
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        1,
        7,
        serde_json::to_vec(&json!({"name":"browser_use","arguments":{"action":"snapshot"}}))
            .unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_tool_request_for_test_with_existing_planes(frame, &tx, planes)
        .await
        .unwrap();
    let frame = rx.recv().await.unwrap();
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

async fn prepare_and_export(planes: &Planes) {
    call(planes, "agent_data.prepare", cut(CUT)).await;
    call(planes, "agent_data.export", cut(CUT)).await;
}

/// Import and activate an empty incoming cut for the agent under `id`,
/// with `source_cut` named on a restore.
async fn import(planes: &Planes, door: &FakeDoor, id: &str, source_cut: Option<&str>) -> Value {
    door.sealed.lock().unwrap().insert(id.into(), json!([]));
    let mut step = cut(id);
    if let Some(source_cut) = source_cut {
        step["sourceCutId"] = json!(source_cut);
    }
    call(planes, "agent_data.import", step.clone()).await;
    step
}

fn released_file(scratch: &Scratch) -> PathBuf {
    scratch
        .0
        .join("cortexkit/cerebellum/agent-data")
        .join(crate::agent_data::released::FILE_NAME)
}

#[tokio::test]
async fn a_release_refuses_the_agents_later_tool_calls_for_either_target() {
    for (release, message) in [
        (to_computer(), COMPUTER_MESSAGE),
        (to_archive(), ARCHIVE_MESSAGE),
    ] {
        let door = Arc::new(FakeDoor::default());
        let planes = planes(&door);
        let moving = bind(&planes, 2, AGENT);
        let staying = bind(&planes, 3, OTHER);
        prepare_and_export(&planes).await;
        // Nothing is frozen before the release: prepare answers frozen: false.
        assert!(admitted(&planes, &moving), "{release}");

        assert_eq!(
            call(&planes, "agent_data.release", release.clone()).await,
            json!({"enforced":true})
        );
        let (ty, refusal) = tool_call(&planes, 2).await;
        assert_eq!(ty, FrameType::Error, "{release}: {refusal}");
        assert_eq!(
            refusal,
            json!({"code":"agent_moved","message":message}),
            "{release}"
        );
        // The holder's box id never reaches the agent.
        assert!(!refusal.to_string().contains(HOLDER_BOX));
        assert!(admitted(&planes, &staying), "{release}");
        // A repeated release keeps its first reply and the refusal.
        assert_eq!(
            call(&planes, "agent_data.release", release.clone()).await,
            json!({"enforced":true})
        );
        assert!(!admitted(&planes, &moving), "{release}");
    }
}

#[tokio::test]
async fn the_refusal_survives_a_restart() {
    for (release, to) in [(to_computer(), "computer"), (to_archive(), "archive")] {
        let scratch = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let planes = durable_planes(&scratch, &door);
        prepare_and_export(&planes).await;
        assert!(!released_file(&scratch).exists());
        assert_eq!(
            call(&planes, "agent_data.release", release.clone()).await,
            json!({"enforced":true})
        );
        let stored: Value =
            serde_json::from_slice(&std::fs::read(released_file(&scratch)).unwrap()).unwrap();
        assert_eq!(
            stored,
            json!({"v":1,"agents":{(AGENT):{"cut":CUT,"to":to}}})
        );

        let restarted = durable_planes(&scratch, &door);
        let moving = bind(&restarted, 2, AGENT);
        assert!(!admitted(&restarted, &moving), "{release}");
        let (ty, refusal) = tool_call(&restarted, 2).await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(refusal["code"], "agent_moved");
        assert_eq!(
            call(&restarted, "agent_data.status", cut(CUT)).await,
            json!({"step":"released"})
        );
        assert_eq!(
            call(&restarted, "agent_data.release", release).await,
            json!({"enforced":true})
        );
    }
}

#[tokio::test]
async fn a_move_back_lifts_the_refusal_only_when_activate_succeeds() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    let moving = bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;
    call(&planes, "agent_data.release", to_computer()).await;
    assert!(!admitted(&planes, &moving));

    // An import that is aborted leaves the agent where it went.
    let aborted = import(&planes, &door, "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", None).await;
    assert!(!admitted(&planes, &moving));
    call(&planes, "agent_data.abort", aborted).await;
    assert!(!admitted(&planes, &moving));

    // A staged import alone doesn't bring the agent back.
    let back = import(&planes, &door, BACK, None).await;
    assert!(!admitted(&planes, &moving));
    assert_eq!(
        call(&planes, "agent_data.activate", back.clone()).await,
        json!({})
    );
    assert!(admitted(&planes, &moving));
    let stored: Value =
        serde_json::from_slice(&std::fs::read(released_file(&scratch)).unwrap()).unwrap();
    assert_eq!(stored, json!({"v":1,"agents":{}}));

    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    assert!(admitted(&restarted, &moving));
    // Repeating the activation answers as before and changes nothing.
    assert_eq!(
        call(&restarted, "agent_data.activate", back).await,
        json!({})
    );
    assert!(admitted(&restarted, &moving));
}

#[tokio::test]
async fn a_restore_from_the_archive_lifts_the_refusal() {
    let door = Arc::new(FakeDoor::default());
    let planes = planes(&door);
    let moving = bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;
    call(&planes, "agent_data.release", to_archive()).await;
    assert!(!admitted(&planes, &moving));

    let restore = import(&planes, &door, BACK, Some(CUT)).await;
    assert!(!admitted(&planes, &moving));
    call(&planes, "agent_data.activate", restore).await;
    assert!(admitted(&planes, &moving));
}

#[tokio::test]
async fn a_call_running_when_release_starts_finishes_before_release_answers() {
    let door = Arc::new(FakeDoor::default());
    let planes = planes(&door);
    let facts = bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;

    // A tool call admitted before the release, still running.
    let participant = Arc::clone(&planes.agent_data);
    let running = participant
        .admit_call(&facts)
        .expect("admitted before release");

    let releasing = planes.clone();
    let release =
        tokio::spawn(async move { call(&releasing, "agent_data.release", to_computer()).await });
    // Once the tombstone is published, a new call is refused...
    tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        while admitted(&planes, &facts) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("release never published its tombstone");
    // ...but release does not answer while the earlier call can still write.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !release.is_finished(),
        "release answered over a running call"
    );

    // The running call records its flag, then ends.
    planes
        .private_content
        .mark_exact_at(
            facts.scope.as_ref().unwrap(),
            Retention::Head,
            Source::PersonBrowser,
            crate::wall_clock_ms(),
        )
        .await;
    drop(running);
    let reply = tokio::time::timeout(crate::test_support::HANG_GUARD, release)
        .await
        .expect("release did not answer after the call ended")
        .unwrap();
    assert_eq!(reply, json!({"enforced":true}));
    assert!(!admitted(&planes, &facts));
}

#[tokio::test]
async fn an_unreadable_record_refuses_every_agents_calls() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let path = released_file(&scratch);
    cerebellum_core::private_fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{not json").unwrap();
    let planes = durable_planes(&scratch, &door);
    let facts = bind(&planes, 2, OTHER);
    let (ty, refusal) = tool_call(&planes, 2).await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(refusal["code"], "agent_moved");
    assert!(!admitted(&planes, &facts));
    // A release can't add to a record it can't read, so it is refused and
    // the record is left as it was.
    prepare_and_export(&planes).await;
    let (ty, e) = wire(
        &planes,
        super::facts("entorhinal"),
        json!({"method":"agent_data.release","params":to_computer()}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "unavailable");
    assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
}
