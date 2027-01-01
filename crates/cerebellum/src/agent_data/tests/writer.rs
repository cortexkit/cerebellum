use super::*;
use crate::{
    egress::request_id,
    terminal_arbiter::{run_arbitrated_route, TerminalArbiter},
};
use cerebellum_agent_data::for_tests::checkpoint_faults::{self as faults, Point};
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};
use std::{fs, io, time::Duration};
use tokio::{sync::mpsc, time::Instant};

const OTHER_CUT: &str = "dddddddddddddddddddddddddddddddd";

fn floor(path: &Path) -> PathBuf {
    path.with_file_name(FORMAT_FLOOR_FILE)
}

fn image(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn empty_cut(door: &FakeDoor, cut: &str) {
    door.sealed.lock().unwrap().insert(cut.into(), json!([]));
}

async fn run_on_connection(
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    corr: u64,
    method: &str,
    params: Value,
    budget: Duration,
) -> Instant {
    let (task, _, connection_end) =
        start_on_connection(planes, writer, corr, method, params, budget);
    task.await.unwrap();
    connection_end
}

fn start_on_connection(
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    corr: u64,
    method: &str,
    params: Value,
    budget: Duration,
) -> (tokio::task::JoinHandle<()>, Arc<TerminalArbiter>, Instant) {
    planes.routes.insert(10, 1, facts("entorhinal"));
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        10,
        1,
        corr,
        serde_json::to_vec(&json!({"method":method,"params":params})).unwrap(),
    )
    .unwrap();
    let id = request_id(&frame);
    let end = Instant::now() + budget;
    let connection_end = end + Duration::from_secs(1);
    let delivery = planes.egress_deadlines.arm(id, connection_end);
    let terminal = Arc::new(TerminalArbiter::new(frame.clone()).with_delivery(Some(delivery)));
    let (proxy, outgoing) = mpsc::channel(4);
    let worker_planes = planes.clone();
    let task = tokio::spawn(run_arbitrated_route(
        async move { crate::handle_route_request(frame, &proxy, &worker_planes).await },
        outgoing,
        writer.clone(),
        planes.clone(),
        planes.cancellations.register(id),
        Arc::new(planes.health.enter_request()),
        terminal.clone(),
        end,
        connection_end,
    ));
    (task, terminal, connection_end)
}

#[tokio::test]
async fn empty_import_bootstraps_v2_then_stages_and_only_activation_sets_last() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    empty_cut(&door, CUT);
    let planes = durable_planes(&home, &door);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let checked = path.clone();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let points = Arc::clone(&observed);
    let _installed = faults::install(path, move |point| {
        if point == Point::FloorRaise {
            assert_eq!(
                fs::read(&checked).unwrap(),
                br#"{"format_version":2,"cuts":{}}"#
            );
            assert!(!floor(&checked).exists());
        }
        if point == Point::BeforeReplace {
            points.lock().unwrap().push(
                read_floors(&floor(&checked))
                    .unwrap()
                    .get("agent-data-cuts")
                    .copied(),
            );
        }
        Ok(())
    });
    // The test observes the first bootstrap too, when there is no floor file.
    call(&planes, "agent_data.import", params()).await;
    assert_eq!(*observed.lock().unwrap(), vec![None, Some(3)]);
    drop(_installed);
    assert_eq!(read_floors(&floor(path)).unwrap()["agent-data-cuts"], 3);
    let document = image(path);
    assert_eq!(document["format_version"], 3);
    assert_eq!(document["activated"], json!({}));
    assert!(document.get("last").is_none());
    assert_eq!(document["cuts"][CUT]["step"], "imported");
    let staged = &document["cuts"][CUT];
    assert_eq!(staged["payloads"][AGENT]["sources"], json!([]));
    let proof = staged["stage"]["proof"].as_str().unwrap();
    assert_eq!(proof.len(), 64);
    assert!(door::is_lower_hex(proof));
    assert_eq!(
        staged["replies"]["agent_data.import"]["reply"],
        json!({"items":[]})
    );
    assert_eq!(answer_for(&planes, AGENT)["private_content"], false);

    drop(planes);
    let reopened = durable_planes(&home, &door);
    call(&reopened, "agent_data.activate", params()).await;
    let saved = image(
        reopened
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap(),
    );
    assert_eq!(saved["activated"], json!({}));
    assert_eq!(saved["last"], json!({(AGENT):[]}));
    assert_eq!(saved["cuts"][CUT]["step"], "activated");
    assert!(saved["cuts"][CUT].get("stage").is_none());
    assert_eq!(saved["cuts"][CUT]["payloads"], json!({}));
    let path = reopened
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap()
        .clone();
    let expected = include_bytes!("fixtures/v3/empty-activation.json");
    assert_eq!(fs::read(&path).unwrap(), expected);
    drop(reopened);
    let reopened = durable_planes(&home, &door);
    assert_eq!(
        call(&reopened, "agent_data.activate", params()).await,
        json!({})
    );
    assert_eq!(fs::read(&path).unwrap(), expected);
}

#[cfg(unix)]
#[tokio::test]
async fn migration_retries_parent_sync_and_syncs_a_surviving_bootstrap_before_floor_raise() {
    use crate::private_content::directory_faults;
    let door = Arc::new(FakeDoor::default());
    empty_cut(&door, CUT);
    let home = Scratch::new();
    let planes = durable_planes(&home, &door);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap()
        .clone();
    let parent = home.0.join("cortexkit");
    directory_faults::fail(&parent, io::ErrorKind::Other);
    assert_eq!(
        op_refusal(&planes, Op::Import).await.code,
        RefusalCode::Unavailable
    );
    assert!(!path.exists());
    assert!(!floor(&path).exists());
    drop(planes);
    let planes = durable_planes(&home, &door);
    assert_eq!(
        op_refusal(&planes, Op::Import).await.code,
        RefusalCode::Unavailable,
        "reopening does not make the pre-existing parent durable"
    );
    assert!(!path.exists());
    assert!(!floor(&path).exists());
    directory_faults::clear(&parent);

    let bootstrap = faults::install(&path, |point| {
        if point == Point::AfterRename {
            Err(io::Error::other("bootstrap sync fault"))
        } else {
            Ok(())
        }
    });
    assert_eq!(
        op_refusal(&planes, Op::Import).await.code,
        RefusalCode::Unavailable
    );
    assert_eq!(image(&path), json!({"format_version":2,"cuts":{}}));
    assert!(!floor(&path).exists());
    drop(bootstrap);

    let pre_raise = faults::install(&path, |point| match point {
        Point::Sync => Err(io::Error::other("entry not durable")),
        Point::FloorRaise | Point::BeforeReplace => panic!("a replacement preceded the entry sync"),
        _ => Ok(()),
    });
    assert_eq!(
        op_refusal(&planes, Op::Import).await.code,
        RefusalCode::Unavailable
    );
    assert!(!floor(&path).exists());
    drop(pre_raise);

    let raised = std::sync::atomic::AtomicBool::new(false);
    let after_raise = faults::install(&path, move |point| match point {
        Point::FloorRaise => {
            raised.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        Point::Sync if raised.load(std::sync::atomic::Ordering::SeqCst) => Err(io::Error::other(
            "directory not synced after the floor raise",
        )),
        Point::BeforeReplace => panic!("a v3 replacement preceded the post-raise sync"),
        _ => Ok(()),
    });
    assert_eq!(
        op_refusal(&planes, Op::Import).await.code,
        RefusalCode::Unavailable
    );
    assert_eq!(read_floors(&floor(&path)).unwrap()["agent-data-cuts"], 3);
    assert_eq!(image(&path), json!({"format_version":2,"cuts":{}}));
    drop(after_raise);
    call(&planes, "agent_data.import", params()).await;
    assert_eq!(read_floors(&floor(&path)).unwrap()["agent-data-cuts"], 3);
    assert_eq!(image(&path)["cuts"][CUT]["step"], "imported");
}

#[tokio::test]
async fn legacy_abort_stays_v2_and_otherwise_first_legacy_activation_checks_permanent_labels() {
    for (finish, seeded, refusal) in [
        (Op::Abort, false, None),
        (Op::Activate, false, Some(RefusalCode::DigestMismatch)),
        (Op::Activate, true, None),
    ] {
        let door = Arc::new(FakeDoor::default());
        let home = Scratch::new();
        let planes = durable_planes(&home, &door);
        let path = planes
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap();
        let old = serde_json::to_vec(&json!({"format_version":2,"cuts":{
            (CUT):{"step":"imported","refs":params()["refs"],
                "payloads":{(AGENT):{"v":1,"agent_id":AGENT,"sources":["desktop_app"]}},
                "replies":{"agent_data.import":{"request":params(),"reply":{"items":[]}}}},
        },"last":{(AGENT):["desktop_app"]}}))
        .unwrap();
        fs::write(path, &old).unwrap();
        // A live run and a legacy baseline are not legacy permanent evidence.
        let stamp = crate::private_content_marks_tests::head_stamp("receiver-run", AGENT);
        planes
            .private_content
            .mark_exact_at(
                &stamp,
                Retention::Run,
                Source::DesktopApp,
                crate::wall_clock_ms(),
            )
            .await;
        if seeded {
            planes
                .private_content
                .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
                .await;
        }
        if let Some(code) = refusal {
            assert_eq!(op_refusal(&planes, finish).await.code, code);
            assert_eq!(fs::read(path).unwrap(), old);
            continue;
        }
        call(&planes, finish.method(), params()).await;
        let saved = image(path);
        assert!(saved["cuts"][CUT].get("stage").is_none());
        if seeded {
            assert_eq!(saved["format_version"], 3);
            assert_eq!(saved["activated"], json!({(AGENT):["desktop_app"]}));
        } else {
            assert_eq!(saved["format_version"], 2);
            assert!(saved.get("activated").is_none());
        }
        assert_eq!(saved["last"], json!({(AGENT):["desktop_app"]}));
        assert!(door.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn uncertain_final_save_and_its_replay_are_silent_without_closing_the_connection() {
    let door = Arc::new(FakeDoor::default());
    let home = Scratch::new();
    let planes = durable_planes(&home, &door);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let (writer, mut frames) = mpsc::channel(8);
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&attempts);
    let installed = faults::install(path, move |point| match point {
        Point::AfterRename => Err(io::Error::other("final directory sync fault")),
        Point::Sync => {
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(io::Error::other("persistent re-sync fault"))
        }
        _ => Ok(()),
    });
    let method = "agent_data.abort";
    let within_cutoff = write_context::SYNC_RETRY_CUTOFF / 2;
    let end = run_on_connection(&planes, &writer, 1, method, params(), within_cutoff).await;
    assert!(frames.try_recv().is_err());
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(image(path)["cuts"][CUT]["step"], "aborted");
    planes.agent_data.retry_view(&planes.private_content).await;
    assert_eq!(answer_for(&planes, AGENT), closed_answer());
    assert!(tokio::time::timeout_at(
        end + Duration::from_secs(1),
        planes.egress_deadlines.expired()
    )
    .await
    .is_err());

    run_on_connection(
        &planes,
        &writer,
        2,
        method,
        params(),
        Duration::from_secs(1),
    )
    .await;
    assert!(
        frames.try_recv().is_err(),
        "exact replay must also be silent"
    );
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    run_on_connection(
        &planes,
        &writer,
        3,
        "agent_data.status",
        params(),
        Duration::from_secs(1),
    )
    .await;
    let refused = frames.try_recv().unwrap();
    assert_eq!(refused.header.ty, FrameType::Error);
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.body).unwrap()["code"],
        "unavailable"
    );
    let saved = fs::read(path).unwrap();
    drop(installed);
    run_on_connection(
        &planes,
        &writer,
        4,
        method,
        params(),
        Duration::from_secs(1),
    )
    .await;
    let replay = frames.try_recv().unwrap();
    assert_eq!(replay.header.ty, FrameType::Response);
    assert_eq!(replay.header.corr, 4);
    assert_eq!(fs::read(path).unwrap(), saved);
    assert_eq!(answer_for(&planes, AGENT)["private_content"], false);

    let _transient = faults::install(path, |point| {
        if point == Point::AfterRename {
            Err(io::Error::other("transient directory sync fault"))
        } else {
            Ok(())
        }
    });
    let mut other = params();
    other["cutId"] = json!(OTHER_CUT);
    run_on_connection(&planes, &writer, 5, method, other, Duration::from_secs(1)).await;
    assert_eq!(frames.try_recv().unwrap().header.ty, FrameType::Response);
    assert_eq!(answer_for(&planes, AGENT)["private_content"], false);
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn activation_is_atomic_for_two_agents_and_before_rename_failure_reopens_the_old_view() {
    const OTHER: &str = "agent-y";
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    let mut request = params();
    request["refs"] = json!([{"ref_kind":"agent","ref":OTHER},{"ref_kind":"agent","ref":AGENT}]);
    let now = crate::wall_clock_ms();
    let source_run = crate::private_content_marks_tests::head_stamp("source-run", AGENT);
    source
        .private_content
        .mark_exact_at(&source_run, Retention::Run, Source::PersonBrowser, now)
        .await;
    source
        .private_content
        .import_agent(OTHER, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, "agent_data.prepare", request.clone()).await;
    seal(&door, CUT, &prepared);

    let home = Scratch::new();
    let mut receiver = durable_planes(&home, &door);
    let marks = home.0.join("private-content/marks.json");
    receiver.private_content = Arc::new(PrivateContent::open_at(marks.clone(), now));
    receiver
        .private_content
        .set_write_deadline(crate::test_support::HANG_GUARD);
    assert!(
        receiver
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::SignedInSite]))
            .await
    );
    let private = fs::read(&marks).unwrap();
    let path = receiver
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap()
        .clone();
    let imported = call(&receiver, "agent_data.import", request.clone()).await;
    assert_eq!(imported["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        answer_for(&receiver, AGENT)["sources"],
        json!(["signed_in_site"])
    );
    assert_eq!(answer_for(&receiver, OTHER)["private_content"], false);
    assert_eq!(fs::read(&marks).unwrap(), private);
    assert!(image(&path).get("last").is_none());

    // The failed first call is already authorized. While the filesystem is
    // still working, both queries must close, even for an unrelated agent.
    let (notify, entered) = tokio::sync::oneshot::channel();
    let (finish, held) = std::sync::mpsc::channel();
    let pause = Mutex::new(Some((notify, held)));
    let hook = faults::install(&path, move |point| {
        if point == Point::BeforeReplace {
            let (notify, held) = pause.lock().unwrap().take().unwrap();
            notify.send(()).unwrap();
            held.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
            return Err(io::Error::other("replace failed before rename"));
        }
        Ok(())
    });
    let old = fs::read(&path).unwrap();
    let mut reordered = request.clone();
    reordered["refs"].as_array_mut().unwrap().reverse();
    let (writer, mut frames) = mpsc::channel(8);
    let first = tokio::spawn({
        let receiver = receiver.clone();
        let writer = writer.clone();
        let reordered = reordered.clone();
        async move {
            run_on_connection(
                &receiver,
                &writer,
                1,
                "agent_data.activate",
                reordered,
                crate::test_support::HANG_GUARD,
            )
            .await
        }
    });
    tokio::time::timeout(crate::test_support::HANG_GUARD, entered)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer_for(&receiver, AGENT), closed_answer());
    assert_eq!(answer_for(&receiver, OTHER), closed_answer());
    assert!(frames.try_recv().is_err());
    // Poll a second authenticated request through another clone while the
    // first clone's worker owns the checkpoint lock.
    let private = {
        let another_route = receiver.clone();
        let mut status = std::pin::pin!(call(&another_route, "agent_data.status", request.clone()));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(std::future::Future::poll(status.as_mut(), &mut context).is_pending());
        let late_run = crate::private_content_marks_tests::head_stamp("receiver-run", AGENT);
        receiver
            .private_content
            .mark_exact_at(&late_run, Retention::Run, Source::DesktopApp, now)
            .await;
        assert_eq!(answer_for(&receiver, AGENT), closed_answer());
        let private = fs::read(&marks).unwrap();
        finish.send(()).unwrap();
        first.await.unwrap();
        assert_eq!(frames.try_recv().unwrap().header.ty, FrameType::Error);
        assert_eq!(status.await, json!({"step":"imported"}));
        private
    };
    drop(hook);
    assert_eq!(fs::read(&path).unwrap(), old);
    assert_eq!(
        answer_for(&receiver, AGENT)["sources"],
        json!(["signed_in_site"])
    );
    assert_eq!(answer_for(&receiver, OTHER)["private_content"], false);

    call(&receiver, "agent_data.activate", reordered).await;
    assert_eq!(
        call(&receiver, "agent_data.activate", request.clone()).await,
        json!({})
    );
    assert_eq!(
        call(&receiver, "agent_data.status", request).await,
        json!({"step":"activated"})
    );
    let saved = image(&path);
    assert_eq!(
        saved["activated"],
        json!({(AGENT):["person_browser"], (OTHER):["desktop_app"]})
    );
    assert_eq!(
        saved["last"],
        json!({(AGENT):["person_browser","signed_in_site"], (OTHER):["desktop_app"]})
    );
    assert_eq!(saved["cuts"][CUT]["payloads"], json!({}));
    assert_eq!(fs::read(&marks).unwrap(), private);
    assert!(receiver
        .private_content
        .export_agent(AGENT)
        .contains(&Source::DesktopApp));
    assert_eq!(
        receiver
            .private_content
            .export_agent_at(AGENT, now + 24 * 60 * 60 * 1000),
        BTreeSet::from([Source::PersonBrowser, Source::SignedInSite])
    );
    receiver.private_content.shut_down_cleanly();
    drop(receiver);
    let mut reopened = durable_planes(&home, &door);
    reopened.private_content = Arc::new(PrivateContent::open_at(marks, now + 24 * 60 * 60 * 1000));
    reopened
        .private_content
        .set_write_deadline(crate::test_support::HANG_GUARD);
    reopened
        .agent_data
        .publish_view_at_start(&reopened.private_content);
    assert_eq!(
        answer_for(&reopened, AGENT)["sources"],
        json!(["person_browser", "signed_in_site"])
    );
    assert_eq!(
        answer_for(&reopened, OTHER)["sources"],
        json!(["desktop_app"])
    );
}

#[tokio::test(start_paused = true)]
async fn exact_uncertain_replay_can_restart_if_the_prior_image_survived() {
    let door = Arc::new(FakeDoor::default());
    let home = Scratch::new();
    let planes = durable_planes(&home, &door);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let mut other = params();
    other["cutId"] = json!(OTHER_CUT);
    call(&planes, "agent_data.abort", other).await;
    let prior = fs::read(path).unwrap();
    let installed = faults::install(path, |point| {
        if point == Point::AfterRename {
            Err(io::Error::other("final directory sync fault"))
        } else {
            Ok(())
        }
    });
    let (writer, mut frames) = mpsc::channel(8);
    run_on_connection(
        &planes,
        &writer,
        1,
        "agent_data.abort",
        params(),
        write_context::SYNC_RETRY_CUTOFF / 2,
    )
    .await;
    assert!(frames.try_recv().is_err());
    drop(installed);

    // Present the image a crash may have left behind. The retry must not
    // mistake the remembered request for evidence that it committed.
    fs::write(path, prior).unwrap();
    run_on_connection(
        &planes,
        &writer,
        2,
        "agent_data.abort",
        params(),
        Duration::from_secs(1),
    )
    .await;
    let result = frames.try_recv().unwrap();
    assert_eq!(result.header.ty, FrameType::Response);
    assert_eq!(result.header.corr, 2);
    assert_eq!(image(path)["cuts"][CUT]["step"], "aborted");
    assert_eq!(image(path)["cuts"][OTHER_CUT]["step"], "aborted");
}

#[tokio::test(start_paused = true)]
async fn restart_after_lost_activation_reply_replays_new_image_or_finishes_prior_image() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);

    let home = Scratch::new();
    let receiver = durable_planes(&home, &door);
    let path = receiver
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    call(&receiver, "agent_data.import", params()).await;
    let prior = fs::read(path).unwrap();
    let installed = faults::install(path, |point| {
        if point == Point::AfterRename {
            Err(io::Error::other("could not confirm final sync"))
        } else {
            Ok(())
        }
    });
    let (writer, mut frames) = mpsc::channel(8);
    run_on_connection(
        &receiver,
        &writer,
        1,
        "agent_data.activate",
        params(),
        write_context::SYNC_RETRY_CUTOFF / 2,
    )
    .await;
    assert!(frames.try_recv().is_err());
    assert_eq!(answer_for(&receiver, AGENT), closed_answer());
    let new = fs::read(path).unwrap();
    assert_eq!(image(path)["cuts"][CUT]["step"], "activated");
    let saved_floor = fs::read(floor(path)).unwrap();
    drop(installed);
    drop(receiver);
    door.calls.lock().unwrap().clear();

    // Materialize each possible surviving image in its own home, with no
    // old participant or pending-write state left to influence the retry.
    for (bytes, committed) in [(&new, true), (&prior, false)] {
        let home = Scratch::new();
        let participant = Participant::at(&home.0);
        let path = participant
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap()
            .clone();
        drop(participant);
        fs::write(&path, bytes).unwrap();
        fs::write(floor(&path), &saved_floor).unwrap();
        let receiver = durable_planes(&home, &door);
        assert_eq!(answer_for(&receiver, AGENT)["private_content"], committed);
        assert_eq!(
            call(&receiver, "agent_data.status", params()).await["step"],
            if committed { "activated" } else { "imported" }
        );
        let replaces = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&replaces);
        let _installed = faults::install(&path, move |point| {
            if point == Point::BeforeReplace {
                count.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        });
        assert_eq!(
            call(&receiver, "agent_data.activate", params()).await,
            json!({})
        );
        assert_eq!(replaces.load(Ordering::SeqCst), usize::from(!committed));
        assert_eq!(fs::read(&path).unwrap(), new);
        assert_eq!(
            answer_for(&receiver, AGENT)["sources"],
            json!(["person_browser"])
        );
        assert!(door.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn deadline_during_final_sync_does_not_send_a_failure_and_leaves_the_result_replayable() {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);
    let home = Scratch::new();
    let planes = durable_planes(&home, &door);
    call(&planes, "agent_data.import", params()).await;
    assert_eq!(answer_for(&planes, AGENT)["private_content"], false);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let (notify, entered) = tokio::sync::oneshot::channel();
    let (finish, held) = std::sync::mpsc::channel();
    let pause = Mutex::new(Some((notify, held)));
    let installed = faults::install(path, move |point| {
        if point == Point::AfterRename {
            let (notify, held) = pause.lock().unwrap().take().unwrap();
            notify.send(()).unwrap();
            held.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
        }
        Ok(())
    });
    let (writer, mut frames) = mpsc::channel(8);
    let budget = Duration::from_secs(2);
    let task = tokio::spawn({
        let planes = planes.clone();
        let writer = writer.clone();
        async move {
            run_on_connection(&planes, &writer, 1, "agent_data.activate", params(), budget).await
        }
    });
    entered.await.unwrap();
    assert_eq!(answer_for(&planes, AGENT), closed_answer());
    tokio::time::advance(budget).await;
    let connection_end = task.await.unwrap();
    assert!(frames.try_recv().is_err());
    finish.send(()).unwrap();
    drop(installed);
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"activated"})
    );
    assert!(tokio::time::timeout_at(
        connection_end + Duration::from_secs(1),
        planes.egress_deadlines.expired()
    )
    .await
    .is_err());
    run_on_connection(
        &planes,
        &writer,
        2,
        "agent_data.activate",
        params(),
        Duration::from_secs(1),
    )
    .await;
    let frame = frames.try_recv().unwrap();
    assert_eq!(frame.header.corr, 2);
    assert_eq!(frame.header.ty, FrameType::Response);
    assert_eq!(image(path)["cuts"][CUT]["step"], "activated");
    assert_eq!(
        answer_for(&planes, AGENT)["sources"],
        json!(["desktop_app"])
    );
}

#[tokio::test]
async fn draining_during_the_floor_raise_leaves_only_the_retryable_pre_migration_image() {
    let door = Arc::new(FakeDoor::default());
    empty_cut(&door, CUT);
    let home = Scratch::new();
    let planes = durable_planes(&home, &door);
    let path = planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap();
    let (notify, entered) = tokio::sync::oneshot::channel();
    let (finish, held) = std::sync::mpsc::channel();
    let pause = Mutex::new(Some((notify, held)));
    let installed = faults::install(path, move |point| {
        if point == Point::FloorRaise {
            let (notify, held) = pause.lock().unwrap().take().unwrap();
            notify.send(()).unwrap();
            held.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
        }
        Ok(())
    });
    let (writer, mut frames) = mpsc::channel(8);
    let (task, terminal, _) = start_on_connection(
        &planes,
        &writer,
        1,
        "agent_data.import",
        params(),
        crate::test_support::HANG_GUARD,
    );
    let watch = terminal.watch_reply();
    tokio::time::timeout(crate::test_support::HANG_GUARD, entered)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(image(path), json!({"format_version":2,"cuts":{}}));
    assert!(!floor(path).exists());
    planes.drain_signal.send_replace(true);
    assert!(
        watch.await.unwrap(),
        "an intermediate authorization must not silence the stop"
    );
    finish.send(()).unwrap();
    task.await.unwrap();
    let frame = frames.try_recv().unwrap();
    assert_eq!(frame.header.ty, FrameType::Response);
    assert_eq!(
        serde_json::from_slice::<Value>(&frame.body).unwrap(),
        json!({"outcome":"module_draining"})
    );
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"none"})
    );
    assert_eq!(read_floors(&floor(path)).unwrap()["agent-data-cuts"], 3);
    assert_eq!(image(path), json!({"format_version":2,"cuts":{}}));
    drop(installed);
    // A restart from the pre-migration image can make a new import attempt.
    drop(planes);
    let reopened = durable_planes(&home, &door);
    call(&reopened, "agent_data.import", params()).await;
    assert_eq!(
        image(
            reopened
                .agent_data
                .checkpoint_path_for_test()
                .as_ref()
                .unwrap()
        )["format_version"],
        3
    );
}
