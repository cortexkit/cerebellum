use super::*;
use crate::private_content_marks_tests::head_stamp;
use cerebellum_core::format_floor::FORMAT_FLOOR_FILE;
use std::fs;

mod capacity;

const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "agent-y";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

fn request(cut: &str, owner: &str) -> Value {
    json!({"cutId":cut,"refs":[{"ref_kind":"agent","ref":owner}]})
}

fn checkpoint(planes: &Planes) -> PathBuf {
    planes.agent_data.path.as_ref().unwrap().clone()
}

pub(super) fn marks_path(home: &Scratch) -> PathBuf {
    home.0.join("private-content/marks.json")
}

pub(super) fn open(home: &Scratch, door: &Arc<FakeDoor>, now: u64) -> Planes {
    let mut receiver = durable_planes(home, door);
    receiver.private_content = Arc::new(PrivateContent::open_at(marks_path(home), now));
    receiver
        .private_content
        .set_write_deadline(crate::test_support::HANG_GUARD);
    receiver
        .agent_data
        .publish_view_at_start(&receiver.private_content);
    receiver
}

fn image(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

async fn refused(planes: &Planes, op: Op, params: Value) -> ErrorBody {
    let (ty, reply) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":op.method(),"params":params}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{}: {reply}", op.method());
    serde_json::from_value(reply).unwrap()
}

pub(super) async fn seed(planes: &Planes, owner: &str, source: Source) {
    assert!(
        planes
            .private_content
            .import_agent(owner, &BTreeSet::from([source]))
            .await
    );
}

async fn publish(door: &Arc<FakeDoor>, owners: &[&str]) -> Value {
    let source = planes(door);
    let input = json!({"cutId":CUT,"refs":owners.iter().map(|owner| {
        json!({"ref_kind":"agent","ref":owner})
    }).collect::<Vec<_>>()});
    for owner in owners {
        seed(&source, owner, Source::PersonBrowser).await;
    }
    let prepared = call(&source, "agent_data.prepare", input.clone()).await;
    seal(door, CUT, &prepared);
    input
}

fn assert_no_door(door: &FakeDoor) {
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn shared_merged_divergence_allows_a_cut_with_different_labels() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    seed(&source, AGENT, Source::DesktopApp).await;
    let prepared = call(&source, Op::Prepare.method(), params()).await;
    seal(&door, CUT, &prepared);

    let receiver = open(&home, &door, crate::wall_clock_ms());
    seed(&receiver, AGENT, Source::SignedInSite).await;
    // Agent-data CONTRACT.md §7.6, Merged stores: a shared_merged union
    // import loses neither the local signed-in label nor the cut's desktop label.
    assert_eq!(
        call(&receiver, Op::Diverged.method(), params()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    call(&receiver, Op::Import.method(), params()).await;
    call(&receiver, Op::Activate.method(), params()).await;
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp, Source::SignedInSite])
    );
}

#[tokio::test]
async fn structural_damage_closes_the_store_but_stale_proof_only_blocks_finalization() {
    for damage in ["refs", "payload", "proof"] {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let input = publish(&door, &[AGENT, OTHER]).await;
        let now = crate::wall_clock_ms();
        let receiver = open(&home, &door, now);
        seed(&receiver, AGENT, Source::DesktopApp).await;
        let private = fs::read(marks_path(&home)).unwrap();
        let path = checkpoint(&receiver);
        let imported = call(&receiver, "agent_data.import", input.clone()).await;
        let original = fs::read(&path).unwrap();
        let mut damaged = image(&path);
        receiver.private_content.shut_down_cleanly_at(now);
        drop(receiver);
        match damage {
            "refs" => {
                damaged["cuts"][CUT]["refs"]
                    .as_array_mut()
                    .unwrap()
                    .pop()
                    .unwrap();
            }
            "payload" => {
                damaged["cuts"][CUT]["payloads"]
                    .as_object_mut()
                    .unwrap()
                    .remove(OTHER)
                    .unwrap();
            }
            _ => damaged["cuts"][CUT]["payloads"][OTHER]["sources"] = json!(["signed_in_site"]),
        }
        let damaged = serde_json::to_vec(&damaged).unwrap();
        fs::write(&path, &damaged).unwrap();
        door.calls.lock().unwrap().clear();
        let receiver = open(&home, &door, now);
        for _ in 0..2 {
            if damage == "proof" {
                for op in [Op::Activate, Op::Abort] {
                    let error = refused(&receiver, op, input.clone()).await;
                    assert_eq!(error.code, RefusalCode::DigestMismatch);
                    assert_eq!(error.detail.unwrap()["reason"], "staging_digest_mismatch");
                }
                assert_eq!(
                    call(&receiver, "agent_data.status", input.clone()).await,
                    json!({"step":"imported"})
                );
                assert_eq!(
                    answer_for(&receiver, AGENT)["sources"],
                    json!(["desktop_app"])
                );
                assert_eq!(answer_for(&receiver, OTHER)["private_content"], false);
            } else {
                for op in Op::ALL {
                    let args = match op {
                        Op::Describe => json!({}),
                        Op::Busy => json!({"refs":input["refs"]}),
                        Op::Release => {
                            let mut release = input.clone();
                            release["holder"] = json!("0".repeat(32));
                            release
                        }
                        _ => input.clone(),
                    };
                    assert_eq!(
                        refused(&receiver, op, args).await.code,
                        RefusalCode::Unavailable,
                        "{damage}: {op:?}"
                    );
                }
                assert_eq!(answer_for(&receiver, AGENT), closed_answer());
                assert_eq!(answer_for(&receiver, OTHER), closed_answer());
            }
            assert_eq!(fs::read(&path).unwrap(), damaged);
            assert_eq!(fs::read(marks_path(&home)).unwrap(), private);
            assert_no_door(&door);
        }
        receiver.private_content.shut_down_cleanly_at(now);
        drop(receiver);
        fs::write(&path, original).unwrap();
        let receiver = open(&home, &door, now);
        assert_eq!(
            call(&receiver, "agent_data.import", input.clone()).await,
            imported
        );
        call(&receiver, "agent_data.activate", input).await;
        assert_eq!(
            image(&path)["last"],
            json!({(AGENT):["person_browser","desktop_app"],(OTHER):["person_browser"]})
        );
        assert_no_door(&door);
    }
}

#[tokio::test]
async fn load_failure_between_staging_and_activation_precedes_proof_and_reopen_restores_comparison()
{
    for stale_proof in [false, true] {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let input = publish(&door, &[AGENT]).await;
        let now = crate::wall_clock_ms();
        let receiver = open(&home, &door, now);
        seed(&receiver, AGENT, Source::DesktopApp).await;
        call(&receiver, "agent_data.import", input.clone()).await;
        let marks = marks_path(&home);
        let private = fs::read(&marks).unwrap();
        let path = checkpoint(&receiver);
        receiver.private_content.shut_down_cleanly_at(now);
        drop(receiver);

        if stale_proof {
            let mut changed = image(&path);
            changed["cuts"][CUT]["payloads"][AGENT]["sources"] = json!(["signed_in_site"]);
            fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        }
        let staged = fs::read(&path).unwrap();
        fs::write(&marks, b"unreadable marks").unwrap();
        door.calls.lock().unwrap().clear();
        let receiver = open(&home, &door, now);
        assert_eq!(receiver.private_content.health(), "unreadable");
        for carried in [false, true] {
            let mut comparison = request(SECOND, AGENT);
            if carried {
                comparison["carried"] = json!({"kind":"move","agent_id":AGENT,"streams":[]});
            }
            assert_eq!(
                call(&receiver, "agent_data.diverged", comparison).await,
                json!({"refs":[{"state":"unknown"}]})
            );
        }
        assert_eq!(
            op_refusal(&receiver, Op::Activate).await.code,
            RefusalCode::Unavailable
        );
        assert_eq!(answer_for(&receiver, AGENT), closed_answer());
        assert_eq!(fs::read(&path).unwrap(), staged);
        assert_eq!(fs::read(&marks).unwrap(), b"unreadable marks");
        assert_no_door(&door);
        drop(receiver);

        // Recreate the clean, repaired home without the failed process's
        // running marker. Both original stores are opened from disk again.
        let repaired = Scratch::new();
        let repaired_marks = marks_path(&repaired);
        fs::create_dir_all(repaired_marks.parent().unwrap()).unwrap();
        fs::write(&repaired_marks, &private).unwrap();
        let participant = Participant::with_data_home(Some(&repaired.0));
        let repaired_path = participant.path.as_ref().unwrap().clone();
        drop(participant);
        fs::write(&repaired_path, &staged).unwrap();
        fs::copy(
            path.with_file_name(FORMAT_FLOOR_FILE),
            repaired_path.with_file_name(FORMAT_FLOOR_FILE),
        )
        .unwrap();
        let receiver = open(&repaired, &door, now);
        assert_eq!(receiver.private_content.health(), "loaded");
        if stale_proof {
            let error = op_refusal(&receiver, Op::Activate).await;
            assert_eq!(error.code, RefusalCode::DigestMismatch);
            assert_eq!(error.detail.unwrap()["reason"], "staging_digest_mismatch");
            assert_eq!(fs::read(&repaired_path).unwrap(), staged);
            assert_eq!(
                answer_for(&receiver, AGENT)["sources"],
                json!(["desktop_app"])
            );
        } else {
            assert_eq!(
                call(&receiver, "agent_data.activate", input).await,
                json!({})
            );
            assert_eq!(
                image(&repaired_path)["last"],
                json!({(AGENT):["person_browser","desktop_app"]})
            );
        }
        assert_eq!(fs::read(&repaired_marks).unwrap(), private);
        assert_no_door(&door);
    }
}

#[tokio::test]
async fn unreadable_queries_do_not_block_activation_when_legacy_labels_were_loaded() {
    for cause in ["unclean_shutdown", "write_failed"] {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let input = publish(&door, &[AGENT]).await;
        let now = crate::wall_clock_ms();
        let mut receiver = open(&home, &door, now);
        seed(&receiver, AGENT, Source::DesktopApp).await;
        call(&receiver, "agent_data.import", input.clone()).await;
        let marks = marks_path(&home);
        let private = fs::read(&marks).unwrap();
        if cause == "unclean_shutdown" {
            drop(receiver);
            receiver = open(&home, &door, now);
            assert_eq!(receiver.private_content.health(), cause);
        } else {
            let floor = marks.with_file_name(FORMAT_FLOOR_FILE);
            fs::write(floor, b"unreadable floor").unwrap();
            let stamp = head_stamp("write-fails", AGENT);
            receiver
                .private_content
                .mark_exact_at(&stamp, Retention::Run, Source::SignedInSite, now)
                .await;
            assert_eq!(receiver.private_content.health(), "unreadable");
        }
        assert_eq!(answer_for(&receiver, AGENT), closed_answer());
        door.calls.lock().unwrap().clear();
        assert_eq!(
            call(&receiver, "agent_data.diverged", input.clone()).await,
            json!({"refs":[{"state":"at_cut"}]})
        );
        call(&receiver, "agent_data.activate", input).await;
        let saved = image(&checkpoint(&receiver));
        assert_eq!(saved["activated"], json!({(AGENT):["person_browser"]}));
        assert_eq!(
            saved["last"],
            json!({(AGENT):["person_browser","desktop_app"]})
        );
        assert_eq!(fs::read(&marks).unwrap(), private);
        assert_no_door(&door);
    }
}

#[tokio::test]
async fn converted_legacy_stage_only_confirms_permanent_evidence_but_can_always_abort() {
    for (state, expected) in [
        ("present", None),
        ("absent", Some(RefusalCode::DigestMismatch)),
        ("unreadable", Some(RefusalCode::Unavailable)),
    ] {
        for finish in [Op::Activate, Op::Abort] {
            let home = Scratch::new();
            let door = Arc::new(FakeDoor::default());
            let now = crate::wall_clock_ms();
            let receiver = open(&home, &door, now);
            let path = checkpoint(&receiver);
            let marks = marks_path(&home);
            let baseline = json!({(AGENT):["signed_in_site"]});
            fs::write(
                &path,
                serde_json::to_vec(&json!({"format_version":2,"cuts":{
                (CUT):{"step":"imported","refs":params()["refs"],
                    "payloads":{(AGENT):{"v":1,"agent_id":AGENT,"sources":["desktop_app"]}},
                    "replies":{"agent_data.import":{"request":params(),"reply":{"items":[]}}}},
            },"last":baseline}))
                .unwrap(),
            )
            .unwrap();
            seed(&receiver, AGENT, Source::SignedInSite).await;
            if state != "absent" {
                seed(&receiver, AGENT, Source::DesktopApp).await;
            }
            door.sealed.lock().unwrap().insert(SECOND.into(), json!([]));
            call(&receiver, "agent_data.import", request(SECOND, OTHER)).await;
            let staged = fs::read(&path).unwrap();
            let document = image(&path);
            assert_eq!(
                document["cuts"][CUT]["stage"],
                json!({"legacy_applied":true})
            );
            assert!(document["cuts"][SECOND]["stage"]["proof"].is_string());
            assert_eq!(document["activated"], json!({}));
            assert_eq!(document["last"], baseline);
            receiver.private_content.shut_down_cleanly_at(now);
            drop(receiver);
            if state == "unreadable" {
                fs::write(&marks, b"damaged labels").unwrap();
            }
            door.calls.lock().unwrap().clear();
            let receiver = open(&home, &door, now);
            let private = fs::read(&marks).unwrap();
            if let Some(code) = expected.as_ref().filter(|_| finish == Op::Activate) {
                let error = op_refusal(&receiver, finish).await;
                assert_eq!(&error.code, code);
                if *code == RefusalCode::DigestMismatch {
                    assert_eq!(error.detail.unwrap()["reason"], "staging_digest_mismatch");
                }
                assert_eq!(fs::read(&path).unwrap(), staged);
            } else {
                for _ in 0..2 {
                    assert_eq!(call(&receiver, finish.method(), params()).await, json!({}));
                }
                let saved = image(&path);
                assert_eq!(saved["cuts"][SECOND], document["cuts"][SECOND]);
                assert!(saved["cuts"][CUT].get("stage").is_none());
                if finish == Op::Activate {
                    assert_eq!(saved["cuts"][CUT]["step"], "activated");
                    assert_eq!(saved["activated"], json!({(AGENT):["desktop_app"]}));
                    assert_eq!(
                        saved["last"],
                        json!({(AGENT):["desktop_app","signed_in_site"]})
                    );
                } else {
                    assert_eq!(saved["cuts"][CUT]["step"], "aborted");
                    assert_eq!(saved["activated"], json!({}));
                    assert_eq!(saved["last"], baseline);
                }
            }
            assert_eq!(fs::read(&marks).unwrap(), private);
            assert_no_door(&door);
        }
    }
}

#[tokio::test]
async fn abort_outside_staging_replays_as_v2_and_prevents_delayed_import() {
    for step in ["unseen", "none", "prepared", "exported"] {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let now = crate::wall_clock_ms();
        let receiver = open(&home, &door, now);
        seed(&receiver, AGENT, Source::DesktopApp).await;
        let marks = fs::read(marks_path(&home)).unwrap();
        match step {
            "none" => {
                door.lose_admit_reply
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                assert_eq!(
                    op_refusal(&receiver, Op::Prepare).await.code,
                    RefusalCode::Unavailable
                );
                assert_eq!(image(&checkpoint(&receiver))["cuts"][CUT]["step"], "none");
            }
            "prepared" | "exported" => {
                call(&receiver, "agent_data.prepare", params()).await;
                if step == "exported" {
                    call(&receiver, "agent_data.export", params()).await;
                }
                assert_eq!(image(&checkpoint(&receiver))["cuts"][CUT]["step"], step);
            }
            _ => assert!(!checkpoint(&receiver).exists()),
        }
        let path = checkpoint(&receiver);
        let baseline = path
            .exists()
            .then(|| image(&path).get("last").cloned())
            .flatten();
        door.calls.lock().unwrap().clear();
        let mut abort = params();
        abort["sourceCutId"] = json!(SECOND);
        assert_eq!(
            call(&receiver, "agent_data.abort", abort.clone()).await,
            json!({})
        );
        let bytes = fs::read(&path).unwrap();
        let saved = image(&path);
        assert_eq!(saved["format_version"], 2);
        assert_eq!(saved.get("last"), baseline.as_ref());
        assert_eq!(saved["cuts"][CUT]["step"], "aborted");
        assert_eq!(saved["cuts"][CUT]["refs"], Value::Null);
        assert_eq!(saved["cuts"][CUT]["payloads"], json!({}));
        assert!(saved["cuts"][CUT].get("stage").is_none());
        receiver.private_content.shut_down_cleanly_at(now);
        drop(receiver);
        let receiver = open(&home, &door, now);
        assert_eq!(call(&receiver, "agent_data.abort", abort).await, json!({}));
        assert_eq!(
            op_refusal(&receiver, Op::Import).await.code,
            RefusalCode::InvalidState
        );
        assert_eq!(
            answer_for(&receiver, AGENT)["sources"],
            json!(["desktop_app"])
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(marks_path(&home)).unwrap(), marks);
        assert_no_door(&door);
    }
}

#[tokio::test]
async fn source_fail_closed_and_live_run_become_permanent_without_copying_sessions_or_expired_runs()
{
    use crate::private_content_marks_tests::{bind_tool_scope, query_scopes};
    let door = Arc::new(FakeDoor::default());
    let home = Scratch::new();
    let now = crate::wall_clock_ms();
    let source = open(&home, &door, now);
    let live = head_stamp("source-live-run", AGENT);
    let expired = head_stamp("source-expired-run", AGENT);
    let unrelated = head_stamp("unrelated-owner", OTHER);
    for (stamp, category, at) in [
        (&expired, Source::SignedInSite, now - DAY_MS - 1),
        (&live, Source::PersonBrowser, now),
    ] {
        source
            .private_content
            .mark_exact_at(stamp, Retention::Run, category, at)
            .await;
    }
    let floor = marks_path(&home).with_file_name(FORMAT_FLOOR_FILE);
    fs::write(floor, b"unreadable floor").unwrap();
    source
        .private_content
        .mark_exact_at(&unrelated, Retention::Run, Source::DesktopApp, now)
        .await;
    assert_eq!(source.private_content.health(), "unreadable");
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);
    assert_eq!(
        image(&checkpoint(&source))["cuts"][CUT]["payloads"],
        json!({
            (AGENT):{"v":1,"agent_id":AGENT,"sources":["person_browser","unattributed"]}
        })
    );

    let target = Scratch::new();
    let receiver = open(&target, &door, now);
    seed(&receiver, AGENT, Source::DesktopApp).await;
    let local_run = head_stamp("receiver-live-run", AGENT);
    receiver
        .private_content
        .mark_exact_at(&local_run, Retention::Run, Source::SignedInSite, now)
        .await;
    let private = fs::read(marks_path(&target)).unwrap();
    let probe = head_stamp("viewer-session", AGENT);
    receiver.routes.insert(2, 1, bind_tool_scope(&probe));
    let path = checkpoint(&receiver);
    call(&receiver, "agent_data.import", params()).await;
    assert_eq!(
        query_scopes(&receiver, &probe, None).await["sources"],
        json!(["desktop_app"])
    );
    assert!(image(&path).get("last").is_none());
    call(&receiver, "agent_data.activate", params()).await;
    assert_eq!(query_scopes(&receiver, &probe, None).await, closed_answer());
    let saved = image(&path);
    assert_eq!(
        saved["activated"],
        json!({(AGENT):["person_browser","unattributed"]})
    );
    assert_eq!(
        saved["last"],
        json!({(AGENT):["person_browser","desktop_app","unattributed"]})
    );
    assert_eq!(answer_for(&receiver, OTHER)["private_content"], false);
    assert_eq!(fs::read(marks_path(&target)).unwrap(), private);
    receiver.private_content.shut_down_cleanly_at(now);
    drop(receiver);

    let receiver = open(&target, &door, now + DAY_MS + 1);
    receiver.routes.insert(2, 1, bind_tool_scope(&probe));
    assert_eq!(query_scopes(&receiver, &probe, None).await, closed_answer());
    assert_eq!(
        receiver
            .private_content
            .export_agent_at(AGENT, now + DAY_MS + 1),
        BTreeSet::from([
            Source::PersonBrowser,
            Source::DesktopApp,
            Source::Unattributed
        ])
    );
    let later = request(SECOND, AGENT);
    let prepared = call(&receiver, "agent_data.prepare", later.clone()).await;
    call(&receiver, "agent_data.export", later).await;
    let session = prepared["items"][0]["sessionRef"].as_str().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&door.streams.lock().unwrap()[session]).unwrap(),
        json!({
            "v":1,"agent_id":AGENT,"sources":["person_browser","desktop_app","unattributed"]
        })
    );
}
