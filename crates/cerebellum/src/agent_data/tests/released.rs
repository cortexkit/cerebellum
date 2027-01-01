//! After `release`, the released agent's tool calls are refused here.
//!
//! The refusal holds for both release targets, survives a restart, and is
//! lifted by a move back or a restore once its `activate` succeeds. A tool
//! call that was already running when `release` began finishes before
//! `release` answers.

use super::*;
use crate::private_content_marks_tests::{bind_tool_scope, head_stamp};
use cerebellum_agent_data::for_tests::checkpoint_faults::{self as faults, Point};
use std::io;

mod storage;

const BACK: &str = "dddddddddddddddddddddddddddddddd";
const ARCHIVE_ID: &str = "0123456789abcdef0123456789abcdef";
const HOLDER_BOX: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "agent-y";
const NEXT: &str = "ffffffffffffffffffffffffffffffff";
const SECOND_BACK: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const FRESH_BACK: &str = "abababababababababababababababab";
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

async fn release_again(planes: &Planes) {
    for op in ["agent_data.prepare", "agent_data.export"] {
        call(planes, op, cut(NEXT)).await;
    }
    let mut later = to_computer();
    later["cutId"] = json!(NEXT);
    assert_eq!(
        call(planes, "agent_data.release", later).await,
        json!({"enforced":true})
    );
}

/// Import an empty incoming cut for the agent under `id`,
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

fn stored(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn tombstone(cut: &str) -> Value {
    json!({"cut":cut,"to":"computer"})
}

fn armed(cut: &str, incoming: &str) -> Value {
    let mut entry = tombstone(cut);
    entry["bound_import"] = json!(incoming);
    entry
}

async fn assert_moved(planes: &Planes, channel: u16) {
    let (ty, reply) = tool_call(planes, channel).await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "agent_moved", "{reply}");
}

async fn pending_return(scratch: &Scratch, door: &Arc<FakeDoor>) -> (Planes, Value) {
    let planes = durable_planes(scratch, door);
    bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;
    call(&planes, "agent_data.release", to_computer()).await;
    let back = import(&planes, door, BACK, None).await;
    (planes, back)
}

#[tokio::test]
async fn activation_write_failure_keeps_a_released_agent_refused_after_restart() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;

    let fault = faults::install(
        planes
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap(),
        |point| {
            if point == Point::BeforeReplace {
                Err(io::Error::other("activation checkpoint was not replaced"))
            } else {
                Ok(())
            }
        },
    );
    let (ty, reply) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.activate","params":back}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "unavailable");
    assert_moved(&planes, 2).await;
    drop(fault);
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    assert_moved(&restarted, 2).await;
    assert_eq!(
        call(&restarted, "agent_data.status", back.clone()).await,
        json!({"step":"imported"})
    );
    for _ in 0..2 {
        assert_eq!(
            call(&restarted, "agent_data.activate", back.clone()).await,
            json!({})
        );
        assert!(admitted(&restarted, &moving));
    }
}

#[tokio::test]
async fn failure_before_final_authorization_refuses_tools_and_abort_clears_the_marker() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;
    call(&planes, "agent_data.release", to_computer()).await;
    door.sealed.lock().unwrap().insert(BACK.into(), json!([]));
    let back = cut(BACK);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let before = std::fs::read(path).unwrap();
    let record = released_file(&scratch);
    let arm_fault = faults::install(&record, |point| {
        if point == Point::BeforeReplace {
            Err(io::Error::other("could not persist the activation marker"))
        } else {
            Ok(())
        }
    });
    assert_unavailable(&planes, "agent_data.import", back.clone()).await;
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(CUT));
    assert_moved(&planes, 2).await;
    drop(arm_fault);

    call(&planes, "agent_data.import", back.clone()).await;
    let before = std::fs::read(path).unwrap();
    let observed = record.clone();
    let fault = faults::install(path, move |point| {
        if point == Point::BeforeFinalAuthorization {
            assert_eq!(stored(&observed)["agents"][AGENT], armed(CUT, BACK));
            Err(io::Error::other("stopped before final authorization"))
        } else {
            Ok(())
        }
    });
    assert_unavailable(&planes, "agent_data.activate", back.clone()).await;
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_moved(&planes, 2).await;
    drop(fault);

    call(&planes, "agent_data.abort", back).await;
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(CUT));
    assert_moved(&planes, 2).await;
}

#[tokio::test]
async fn durable_activation_is_open_at_startup_even_when_compaction_failed_after_save() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;
    let record = released_file(&scratch);
    let observed = record.clone();
    let fault = faults::install(&record, move |point| {
        if point == Point::BeforeReplace && stored(&observed)["agents"][AGENT] == armed(CUT, BACK) {
            Err(io::Error::other("compaction did not replace the record"))
        } else {
            Ok(())
        }
    });
    assert_eq!(
        call(&planes, "agent_data.activate", back.clone()).await,
        json!({})
    );
    assert_eq!(stored(&record)["agents"][AGENT], armed(CUT, BACK));
    assert!(admitted(&planes, &bind(&planes, 2, AGENT)));
    drop(planes);
    drop(fault);

    let survivor = std::fs::read(&record).unwrap();
    let restarted = durable_planes(&scratch, &door);
    assert!(admitted(&restarted, &bind(&restarted, 2, AGENT)));
    drop(restarted);

    // A replay can also reconcile after a startup record read failed.
    std::fs::write(&record, b"{not json").unwrap();
    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    assert_moved(&restarted, 2).await;
    std::fs::write(&record, survivor).unwrap();
    assert_eq!(
        call(&restarted, "agent_data.activate", back).await,
        json!({})
    );
    assert!(admitted(&restarted, &moving));
    assert_eq!(stored(&record), json!({"v":1,"agents":{}}));
}

#[tokio::test]
async fn only_the_released_agents_named_by_the_import_get_armed() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    const LOCAL: &str = "agent-z";
    let mut both = cut(CUT);
    both["refs"] = json!([{"ref_kind":"agent","ref":AGENT},{"ref_kind":"agent","ref":OTHER}]);
    for op in ["agent_data.prepare", "agent_data.export"] {
        call(&planes, op, both.clone()).await;
    }
    let mut release = to_computer();
    release["refs"] = both["refs"].clone();
    call(&planes, "agent_data.release", release).await;

    let mut back = cut(BACK);
    back["refs"] = json!([{"ref_kind":"agent","ref":AGENT},{"ref_kind":"agent","ref":LOCAL}]);
    door.sealed.lock().unwrap().insert(BACK.into(), json!([]));
    let moving = bind(&planes, 2, AGENT);
    let record = released_file(&scratch);
    let observed = record.clone();
    let fault = faults::install(
        planes
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap(),
        move |point| {
            if point == Point::BeforeReplace {
                assert_eq!(
                    stored(&observed)["agents"],
                    json!({
                        (AGENT):armed(CUT, BACK),
                        (OTHER):tombstone(CUT),
                    })
                );
            }
            Ok(())
        },
    );
    call(&planes, "agent_data.import", back.clone()).await;
    drop(fault);
    assert_moved(&planes, 2).await;
    call(&planes, "agent_data.activate", back).await;
    assert_eq!(stored(&record)["agents"], json!({(OTHER):tombstone(CUT)}));
    assert!(admitted(&planes, &moving));
    assert!(admitted(&planes, &bind(&planes, 3, LOCAL)));
    bind(&planes, 4, OTHER);
    assert_moved(&planes, 4).await;

    // A surviving marker is not proof for an agent absent from the saved refs.
    std::fs::write(
        &record,
        json!({"v":1,"agents":{(OTHER):armed(CUT, BACK)}}).to_string(),
    )
    .unwrap();
    let restarted = durable_planes(&scratch, &door);
    bind(&restarted, 4, OTHER);
    assert_moved(&restarted, 4).await;
}

#[tokio::test]
async fn a_new_release_survives_old_activation_replay_and_a_changed_request_after_restart() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;
    call(&planes, "agent_data.activate", back.clone()).await;
    release_again(&planes).await;
    let record = released_file(&scratch);
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(NEXT));
    assert_eq!(
        call(&planes, "agent_data.activate", back.clone()).await,
        json!({})
    );
    assert_moved(&planes, 2).await;
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    bind(&restarted, 2, AGENT);
    assert_eq!(
        call(&restarted, "agent_data.activate", back.clone()).await,
        json!({})
    );
    let mut changed = back;
    changed["sourceCutId"] = json!(CUT);
    let (ty, reply) = wire(
        &restarted,
        facts("entorhinal"),
        json!({"method":"agent_data.activate","params":changed}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "id_reused");
    assert_moved(&restarted, 2).await;
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(NEXT));
}

#[tokio::test]
async fn a_failed_activation_cannot_return_after_another_return_and_release() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;
    let fault = faults::install(
        planes
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap(),
        |point| {
            if point == Point::BeforeReplace {
                Err(io::Error::other("activation checkpoint was not replaced"))
            } else {
                Ok(())
            }
        },
    );
    assert_unavailable(&planes, "agent_data.activate", back.clone()).await;
    drop(fault);

    let second = import(&planes, &door, SECOND_BACK, None).await;
    assert_eq!(
        call(&planes, "agent_data.activate", second).await,
        json!({})
    );
    assert!(admitted(&planes, &bind(&planes, 2, AGENT)));
    release_again(&planes).await;

    assert_unavailable(&planes, "agent_data.activate", back.clone()).await;
    assert_moved(&planes, 2).await;
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    let record = released_file(&scratch);
    assert_unavailable(&restarted, "agent_data.activate", back.clone()).await;
    assert_moved(&restarted, 2).await;
    // The import answer was lost: its saved reply doesn't bind the new release.
    assert_eq!(
        call(&restarted, "agent_data.import", back.clone()).await,
        json!({"items":[]})
    );
    assert_unavailable(&restarted, "agent_data.activate", back.clone()).await;
    assert_moved(&restarted, 2).await;
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(NEXT));
    assert_eq!(
        call(&restarted, "agent_data.status", back).await,
        json!({"step":"imported"})
    );
    let fresh = import(&restarted, &door, FRESH_BACK, None).await;
    assert_eq!(stored(&record)["agents"][AGENT], armed(NEXT, FRESH_BACK));
    assert_moved(&restarted, 2).await;
    assert_eq!(
        call(&restarted, "agent_data.activate", fresh).await,
        json!({})
    );
    assert!(admitted(&restarted, &moving));
}

#[tokio::test]
async fn a_second_parked_import_supersedes_the_first_on_the_same_release() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;
    let record = released_file(&scratch);
    assert_eq!(stored(&record)["agents"][AGENT], armed(CUT, BACK));
    let second = import(&planes, &door, SECOND_BACK, None).await;
    assert_eq!(stored(&record)["agents"][AGENT], armed(CUT, SECOND_BACK));
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    assert_unavailable(&restarted, "agent_data.activate", back.clone()).await;
    assert_eq!(
        call(&restarted, "agent_data.import", back.clone()).await,
        json!({"items":[]})
    );
    assert_unavailable(&restarted, "agent_data.activate", back.clone()).await;
    call(&restarted, "agent_data.abort", back).await;
    assert_eq!(stored(&record)["agents"][AGENT], armed(CUT, SECOND_BACK));
    assert_moved(&restarted, 2).await;
    assert_eq!(
        call(&restarted, "agent_data.activate", second).await,
        json!({})
    );
    assert!(admitted(&restarted, &moving));
}

#[tokio::test]
async fn an_import_without_a_tombstone_does_not_apply_to_a_later_release() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    let moving = bind(&planes, 2, AGENT);
    let back = import(&planes, &door, BACK, None).await;
    let record = released_file(&scratch);
    assert!(!record.exists());
    assert!(admitted(&planes, &moving));

    prepare_and_export(&planes).await;
    call(&planes, "agent_data.release", to_computer()).await;
    assert_eq!(
        call(&planes, "agent_data.import", back.clone()).await,
        json!({"items":[]})
    );
    assert_unavailable(&planes, "agent_data.activate", back).await;
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(CUT));
    assert_moved(&planes, 2).await;

    let fresh = import(&planes, &door, FRESH_BACK, None).await;
    call(&planes, "agent_data.activate", fresh).await;
    assert!(admitted(&planes, &moving));
}

#[tokio::test]
async fn a_failed_import_has_no_proof_and_a_fresh_retry_binds_to_the_current_release() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;
    call(&planes, "agent_data.release", to_computer()).await;
    door.sealed.lock().unwrap().insert(BACK.into(), json!([]));
    let back = cut(BACK);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let before = std::fs::read(path).unwrap();
    let record = released_file(&scratch);
    let observed = record.clone();
    let fault = faults::install(path, move |point| {
        if point == Point::BeforeReplace {
            assert_eq!(stored(&observed)["agents"][AGENT], armed(CUT, BACK));
            Err(io::Error::other("import checkpoint was not replaced"))
        } else {
            Ok(())
        }
    });
    assert_unavailable(&planes, "agent_data.import", back.clone()).await;
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_moved(&planes, 2).await;
    drop(fault);
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    assert_moved(&restarted, 2).await;
    assert_eq!(
        call(&restarted, "agent_data.status", back.clone()).await,
        json!({"step":"none"})
    );
    let (ty, reply) = wire(
        &restarted,
        facts("entorhinal"),
        json!({"method":"agent_data.activate","params":back}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "cut_unknown");
    assert_moved(&restarted, 2).await;

    release_again(&restarted).await;
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(NEXT));
    let back = import(&restarted, &door, BACK, None).await;
    assert_eq!(stored(&record)["agents"][AGENT], armed(NEXT, BACK));
    assert_moved(&restarted, 2).await;
    assert_eq!(
        call(&restarted, "agent_data.activate", back).await,
        json!({})
    );
    assert!(admitted(&restarted, &moving));
}

#[tokio::test]
async fn an_unconfirmed_save_refuses_tools_until_status_can_sync_and_read_the_checkpoint() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let fault = faults::install(path, |point| match point {
        Point::AfterRename | Point::Sync => Err(io::Error::other("checkpoint sync failed")),
        _ => Ok(()),
    });
    let request = Request::decode("agent_data.activate", &back).unwrap();
    assert!(matches!(
        planes
            .agent_data
            .handle(
                &planes.private_content,
                request,
                WriteContext::capture(None)
            )
            .await,
        Err(Failure::Silent)
    ));
    assert_eq!(stored(path)["cuts"][BACK]["step"], "activated");
    assert_eq!(
        stored(&released_file(&scratch))["agents"][AGENT],
        armed(CUT, BACK)
    );
    assert_moved(&planes, 2).await;
    let (ty, reply) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.status","params":back}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "unavailable");
    assert_moved(&planes, 2).await;
    drop(fault);

    assert_eq!(
        call(&planes, "agent_data.status", back.clone()).await,
        json!({"step":"activated"})
    );
    assert!(admitted(&planes, &bind(&planes, 2, AGENT)));
    assert_eq!(call(&planes, "agent_data.activate", back).await, json!({}));
    assert_eq!(stored(&released_file(&scratch)), json!({"v":1,"agents":{}}));
}

#[tokio::test]
async fn dropped_activation_keeps_compaction_serialized_against_a_later_release() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;
    for op in ["agent_data.prepare", "agent_data.export"] {
        call(&planes, op, cut(NEXT)).await;
    }
    let record = released_file(&scratch);
    let observed = record.clone();
    let (entered, at_compaction) = tokio::sync::oneshot::channel();
    let (finish, wait) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(Some((entered, wait)));
    let fault = faults::install(&record, move |point| {
        if point == Point::BeforeReplace && stored(&observed)["agents"][AGENT] == armed(CUT, BACK) {
            let gate = gate.lock().unwrap().take();
            if let Some((entered, wait)) = gate {
                entered.send(()).unwrap();
                wait.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
            }
        }
        Ok(())
    });
    let worker_planes = planes.clone();
    let activate = back.clone();
    let task =
        tokio::spawn(async move { call(&worker_planes, "agent_data.activate", activate).await });
    tokio::time::timeout(crate::test_support::HANG_GUARD, at_compaction)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    let mut later = to_computer();
    later["cutId"] = json!(NEXT);
    let (ty, reply) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.release","params":later}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "unavailable");
    assert_eq!(stored(&record)["agents"][AGENT], armed(CUT, BACK));
    finish.send(()).unwrap();
    // Status takes the lock after the detached worker and only probes liveness.
    call(&planes, "agent_data.status", back.clone()).await;
    drop(fault);

    assert_eq!(call(&planes, "agent_data.activate", back).await, json!({}));
    call(&planes, "agent_data.release", later).await;
    assert_eq!(stored(&record)["agents"][AGENT], tombstone(NEXT));
    assert_moved(&planes, 2).await;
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
async fn release_interrupted_at_drain_keeps_the_block_but_not_the_receipt_after_restart() {
    for (release, to, restore_from) in [
        (to_computer(), "computer", None),
        (to_archive(), "archive", Some(CUT)),
    ] {
        let scratch = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let planes = durable_planes(&scratch, &door);
        let moving = bind(&planes, 2, AGENT);
        prepare_and_export(&planes).await;
        let running = planes.agent_data.admit_call(&moving).unwrap();
        let (entered, draining) = tokio::sync::oneshot::channel();
        *planes.agent_data.drain_hook_for_test().lock().unwrap() = Some(entered);
        let releasing = planes.clone();
        let params = release.clone();
        let task =
            tokio::spawn(async move { call(&releasing, "agent_data.release", params).await });
        tokio::time::timeout(crate::test_support::HANG_GUARD, draining)
            .await
            .expect("release did not reach drain")
            .expect("release dropped the drain observer");
        let record = released_file(&scratch);
        assert!(
            record.exists(),
            "{to} admission block must already be on disk at drain"
        );
        assert_eq!(
            stored(&record),
            json!({"v":1,"agents":{(AGENT):{"cut":CUT,"to":to}}})
        );
        assert!(
            !task.is_finished(),
            "release answered before the admitted call ended"
        );
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(running);
        drop(planes);

        let restarted = durable_planes(&scratch, &door);
        bind(&restarted, 2, AGENT);
        assert_moved(&restarted, 2).await;
        assert_eq!(
            call(&restarted, "agent_data.status", cut(CUT)).await,
            json!({"step":"exported"})
        );
        let checkpoint = restarted
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap();
        assert!(stored(checkpoint)["cuts"][CUT]["replies"]
            .get("agent_data.release")
            .is_none());
        let back = import(&restarted, &door, BACK, restore_from).await;
        assert_unavailable(&restarted, "agent_data.activate", back.clone()).await;
        assert_eq!(
            call(&restarted, "agent_data.status", cut(BACK)).await,
            json!({"step":"imported"})
        );
        assert_eq!(
            stored(&record)["agents"][AGENT],
            json!({"cut":CUT,"to":to,"bound_import":BACK})
        );
        assert_eq!(
            call(&restarted, "agent_data.release", release.clone()).await,
            json!({"enforced":true})
        );
        assert_eq!(
            call(&restarted, "agent_data.status", cut(CUT)).await,
            json!({"step":"released"})
        );
        assert_eq!(
            call(&restarted, "agent_data.release", release).await,
            json!({"enforced":true})
        );
        assert_moved(&restarted, 2).await;
        assert_eq!(stored(&record)["agents"][AGENT], json!({"cut":CUT,"to":to}));
        assert_unavailable(&restarted, "agent_data.activate", back.clone()).await;
        drop(restarted);

        let restarted = durable_planes(&scratch, &door);
        let moving = bind(&restarted, 2, AGENT);
        assert_unavailable(&restarted, "agent_data.activate", back).await;
        assert_moved(&restarted, 2).await;
        let fresh = import(&restarted, &door, FRESH_BACK, restore_from).await;
        assert_eq!(
            call(&restarted, "agent_data.activate", fresh).await,
            json!({})
        );
        assert!(admitted(&restarted, &moving));
    }
}

async fn assert_unavailable(planes: &Planes, method: &str, params: Value) {
    let (ty, reply) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":method,"params":params}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "unavailable", "{reply}");
}

fn with_agents(mut params: Value, agents: &[&str]) -> Value {
    params["refs"] = json!(agents
        .iter()
        .map(|agent| json!({"ref_kind":"agent","ref":agent}))
        .collect::<Vec<_>>());
    params
}

#[tokio::test]
async fn failed_release_block_is_live_only_and_does_not_spill_into_other_writes() {
    const OLD: &str = "11111111111111111111111111111111";
    const OTHER_BACK: &str = "22222222222222222222222222222222";
    const ABORTED: &str = "33333333333333333333333333333333";
    const UNRELATED: &str = "44444444444444444444444444444444";
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    bind(&planes, 2, AGENT);
    let staying = bind(&planes, 3, OTHER);
    let old = import(&planes, &door, OLD, None).await;
    call(&planes, "agent_data.activate", old.clone()).await;
    prepare_and_export(&planes).await;

    // Leave real compaction work for OTHER so the abort must write the map.
    let other = with_agents(cut(NEXT), &[OTHER]);
    for op in ["agent_data.prepare", "agent_data.export"] {
        call(&planes, op, other.clone()).await;
    }
    let mut other_release = with_agents(to_computer(), &[OTHER]);
    other_release["cutId"] = json!(NEXT);
    call(&planes, "agent_data.release", other_release).await;
    door.sealed
        .lock()
        .unwrap()
        .insert(OTHER_BACK.into(), json!([]));
    let other_back = with_agents(cut(OTHER_BACK), &[OTHER]);
    call(&planes, "agent_data.import", other_back.clone()).await;
    let record = released_file(&scratch);
    let observed = record.clone();
    let compaction_fault = faults::install(&record, move |point| {
        if point == Point::BeforeReplace
            && stored(&observed)["agents"][OTHER] == armed(NEXT, OTHER_BACK)
        {
            Err(io::Error::other("OTHER's compaction failed"))
        } else {
            Ok(())
        }
    });
    call(&planes, "agent_data.activate", other_back).await;
    drop(compaction_fault);
    assert_eq!(
        stored(&record)["agents"],
        json!({(OTHER):armed(NEXT, OTHER_BACK)})
    );

    let release_fault = faults::install(&record, |point| {
        if point == Point::BeforeReplace {
            Err(io::Error::other(
                "the initial release block was not written",
            ))
        } else {
            Ok(())
        }
    });
    assert_unavailable(&planes, "agent_data.release", to_computer()).await;
    assert_eq!(
        stored(&record)["agents"],
        json!({(OTHER):armed(NEXT, OTHER_BACK)})
    );
    assert_moved(&planes, 2).await;
    drop(release_fault);
    call(
        &planes,
        "agent_data.abort",
        with_agents(cut(ABORTED), &[OTHER]),
    )
    .await;
    assert_eq!(stored(&record), json!({"v":1,"agents":{}}));
    assert_eq!(
        call(&planes, "agent_data.status", cut(CUT)).await,
        json!({"step":"exported"})
    );
    assert_eq!(call(&planes, "agent_data.activate", old).await, json!({}));
    assert_moved(&planes, 2).await;

    let mixed = with_agents(cut(BACK), &[AGENT, OTHER]);
    door.sealed.lock().unwrap().insert(BACK.into(), json!([]));
    call(&planes, "agent_data.import", mixed.clone()).await;
    assert_unavailable(&planes, "agent_data.activate", mixed.clone()).await;
    assert_eq!(
        call(&planes, "agent_data.status", mixed.clone()).await,
        json!({"step":"imported"})
    );
    assert_eq!(stored(&record), json!({"v":1,"agents":{}}));
    let unrelated = with_agents(cut(UNRELATED), &[OTHER]);
    door.sealed
        .lock()
        .unwrap()
        .insert(UNRELATED.into(), json!([]));
    call(&planes, "agent_data.import", unrelated.clone()).await;
    assert_eq!(
        call(&planes, "agent_data.activate", unrelated).await,
        json!({})
    );
    assert!(admitted(&planes, &staying));
    assert_moved(&planes, 2).await;

    assert_eq!(
        call(&planes, "agent_data.release", to_computer()).await,
        json!({"enforced":true})
    );
    assert_eq!(stored(&record)["agents"], json!({(AGENT):tombstone(CUT)}));
    assert_moved(&planes, 2).await;
    assert_unavailable(&planes, "agent_data.activate", mixed.clone()).await;
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    let staying = bind(&restarted, 3, OTHER);
    assert_unavailable(&restarted, "agent_data.activate", mixed).await;
    assert_moved(&restarted, 2).await;
    door.sealed
        .lock()
        .unwrap()
        .insert(FRESH_BACK.into(), json!([]));
    let fresh = with_agents(cut(FRESH_BACK), &[AGENT, OTHER]);
    call(&restarted, "agent_data.import", fresh.clone()).await;
    assert_eq!(
        call(&restarted, "agent_data.activate", fresh).await,
        json!({})
    );
    assert!(admitted(&restarted, &moving));
    assert!(admitted(&restarted, &staying));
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
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    let moving = bind(&planes, 2, AGENT);
    let sources = BTreeSet::from([Source::DesktopApp]);
    planes.private_content.import_agent(AGENT, &sources).await;
    let prepared = call(&planes, "agent_data.prepare", cut(CUT)).await;
    call(&planes, "agent_data.export", cut(CUT)).await;
    call(&planes, "agent_data.release", to_archive()).await;
    assert!(!admitted(&planes, &moving));

    seal(&door, BACK, &prepared);
    let mut restore = cut(BACK);
    restore["sourceCutId"] = json!(CUT);
    let imported = call(&planes, "agent_data.import", restore.clone()).await;
    assert_eq!(imported["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        stored(&released_file(&scratch))["agents"][AGENT],
        json!({"cut":CUT,"to":"archive","bound_import":BACK})
    );
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    let moving = bind(&restarted, 2, AGENT);
    assert_moved(&restarted, 2).await;
    assert!(restarted.private_content.export_agent(AGENT).is_empty());
    call(&restarted, "agent_data.activate", restore).await;
    assert!(admitted(&restarted, &moving));
    assert_eq!(restarted.private_content.export_agent(AGENT), sources);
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
async fn an_activation_time_marker_cannot_prove_a_binding_at_import() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, back) = pending_return(&scratch, &door).await;
    drop(planes);

    // Keep the real parked import and release receipt. A marker written at
    // activation cannot prove which release was current when the import ran.
    let record = released_file(&scratch);
    let earlier = json!({"v":1,"agents":{(AGENT):{
        "cut":CUT,"to":"computer","pending_activation":BACK
    }}});
    std::fs::write(&record, serde_json::to_vec(&earlier).unwrap()).unwrap();
    let restarted = durable_planes(&scratch, &door);
    bind(&restarted, 2, AGENT);
    assert_unavailable(&restarted, "agent_data.activate", back).await;
    assert_moved(&restarted, 2).await;
    assert_eq!(stored(&record), earlier);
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

#[tokio::test(start_paused = true)]
async fn calls_retry_an_unreadable_released_list_after_the_cooldown() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let path = released_file(&scratch);
    cerebellum_core::private_fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"unreadable").unwrap();
    let planes = durable_planes(&scratch, &door);
    let other = bind(&planes, 2, OTHER);
    let moved = bind(&planes, 3, AGENT);
    assert!(!admitted(&planes, &other));
    let report = crate::control::health_report(&planes.health, &planes.routes, Some(&planes));
    let subc_protocol::session::ModuleControlResponse::HealthCheck { detail, .. } = report else {
        panic!("expected a health report");
    };
    assert!(detail
        .unwrap()
        .contains("can't read which Fonsos have moved"));
    let repaired = json!({"v":1,"agents":{(AGENT):{"cut":CUT,"to":"computer"}}});
    std::fs::write(&path, serde_json::to_vec(&repaired).unwrap()).unwrap();
    assert!(!admitted(&planes, &other));
    tokio::time::advance(std::time::Duration::from_secs(3)).await;
    assert!(admitted(&planes, &other));
    assert!(!admitted(&planes, &moved));
    assert_eq!(planes.agent_data.released_health_message(), None);
}
