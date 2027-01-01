use super::*;

async fn staged_activation() -> (Scratch, Arc<FakeDoor>, Planes) {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, Op::Prepare.method(), params()).await;
    seal(&door, CUT, &prepared);
    let home = Scratch::new();
    let receiver = durable_planes(&home, &door);
    call(&receiver, Op::Import.method(), params()).await;
    (home, door, receiver)
}

#[tokio::test(start_paused = true)]
async fn a_stalled_image_read_does_not_block_activation_or_publish_its_old_view() {
    let (_home, _door, receiver) = staged_activation().await;
    let mut route = Route::new(receiver).await;
    let (mut reading, hold) = pause();
    let (finished, read_finished) = oneshot::channel();
    *route
        .planes
        .agent_data
        .read_hook_for_test(cerebellum_agent_data::for_tests::ReadPoint::AfterLoad)
        .lock()
        .unwrap() = Some(Box::new(move || {
        hold();
        finished.send(()).unwrap();
    }));
    let stalled = route.start(1, Op::Status, params()).await;
    reading.wait().await;
    Stop::Deadline.trigger(&route, &stalled, 1).await;
    assert_eq!(
        route.body(1, FrameType::Response).await,
        Stop::Deadline.reply()
    );

    let activation = route.start(2, Op::Activate, params()).await;
    assert_eq!(
        route.body(2, FrameType::Response).await,
        json!({"result":{}})
    );
    assert!(Instant::now() < activation.deadline);
    route.status(3, "activated").await;
    reading.resume();
    read_finished.await.unwrap();
    route.ping(4).await;
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn a_live_status_discards_an_image_read_before_activation() {
    let (_home, _door, receiver) = staged_activation().await;
    let mut route = Route::new(receiver).await;
    let (mut reading, hold) = pause();
    *route
        .planes
        .agent_data
        .read_hook_for_test(cerebellum_agent_data::for_tests::ReadPoint::AfterLoad)
        .lock()
        .unwrap() = Some(Box::new(hold));
    let status = route.start(1, Op::Status, params()).await;
    reading.wait().await;

    route.start(2, Op::Activate, params()).await;
    assert_eq!(
        route.body(2, FrameType::Response).await,
        json!({"result":{}})
    );
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );

    assert!(Instant::now() < status.deadline);
    reading.resume();
    let reply = route.body(1, FrameType::Response).await;
    assert!(Instant::now() < status.deadline);
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"]),
        "live status republished the view from before activation"
    );
    assert_eq!(reply, json!({"result":{"step":"activated"}}));
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn goodbye_after_readback_keeps_the_view_closed_without_a_generation_change() {
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };

    let (_home, _door, receiver) = staged_activation().await;
    call(&receiver, Op::Activate.method(), params()).await;
    assert_eq!(
        answer_for(&receiver, AGENT)["sources"],
        json!(["desktop_app"])
    );
    receiver.private_content.invalidate_activated_for_test();

    let mut route = Route::new(receiver).await;
    let running = route.start(1, Op::Status, params()).await;
    let terminal = running.terminal.clone();
    let writer = route.writer.clone();
    let planes = route.planes.clone();
    let (closed, route_closed) = oneshot::channel();
    *route
        .planes
        .agent_data
        .read_hook_for_test(cerebellum_agent_data::for_tests::ReadPoint::BeforePublication)
        .lock()
        .unwrap() = Some(Box::new(move || {
        // Close the route after the off-lock read returned, in the same poll
        // as publication. The stop watcher cannot get another turn first.
        let goodbye = frame(FrameType::Goodbye, CHANNEL, EPOCH, 0, Value::Null);
        let mut dispatch = std::pin::pin!(crate::handle_frame(goodbye, &writer, &planes));
        assert!(matches!(
            dispatch
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(true))
        ));
        assert_eq!(terminal.watch_reply().try_recv(), Ok(true));
        closed.send(()).unwrap();
    }));
    tokio::time::timeout(HANG_GUARD, route_closed)
        .await
        .unwrap()
        .unwrap();
    assert!(route.planes.routes.get(CHANNEL, EPOCH).is_none());

    // Let publication finish, but prevent this query from recovering the view
    // independently. No other request has read or changed the checkpoint.
    let guard = route.planes.agent_data.lock_checkpoint_for_test().await;
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    drop(guard);
    wait_for_delivery_retirement(&route, &running).await;
    route.ping(2).await;
    route.finish().await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_stalled_post_rename_sync_allows_durable_replay_and_status_before_it_finishes() {
    let (_home, _door, receiver) = staged_activation().await;
    let mut route = Route::new(receiver).await;
    let path = path(&route);
    let (mut syncing, _hook, points) = at_point(&path, Point::Sync, 1);
    let stalled = route.start(1, Op::Activate, params()).await;
    syncing.wait().await;
    let renamed = fs::read(&path).unwrap();
    assert_eq!(image(&path)["cuts"][CUT]["step"], "activated");
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    Stop::Deadline.trigger(&route, &stalled, 1).await;
    assert_silent(&route, &stalled).await;
    let mut confirmation = route
        .planes
        .agent_data
        .state
        .lock()
        .await
        .confirming
        .clone()
        .unwrap();

    let replay = route.start(2, Op::Activate, params()).await;
    assert_eq!(
        route.body(2, FrameType::Response).await,
        json!({"result":{}})
    );
    assert!(Instant::now() < replay.deadline);
    let status = route.start(3, Op::Status, params()).await;
    assert_eq!(
        route.body(3, FrameType::Response).await,
        json!({"result":{"step":"activated"}})
    );
    assert!(Instant::now() < status.deadline);
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );

    assert_eq!(fs::read(&path).unwrap(), renamed);
    assert_eq!(
        *points.lock().unwrap(),
        vec![
            Point::BeforeFinalAuthorization,
            Point::BeforeReplace,
            Point::AfterRename,
            Point::Sync,
            Point::Sync
        ]
    );

    assert!(confirmation.has_changed().is_ok());
    syncing.resume();
    assert!(confirmation.changed().await.is_err());
    route.status(4, "activated").await;
    assert_eq!(fs::read(&path).unwrap(), renamed);
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );
    route.finish().await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn status_recovery_admits_new_mutations_only_after_resync_succeeds() {
    use crate::private_content::directory_faults;

    const OTHER_CUT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let (_home, _door, receiver) = staged_activation().await;
    let mut route = Route::new(receiver).await;
    let path = path(&route);
    let (mut syncing, _hook, _) = at_point(&path, Point::Sync, 1);
    let stalled = route.start(1, Op::Activate, params()).await;
    syncing.wait().await;
    Stop::Deadline.trigger(&route, &stalled, 1).await;
    assert_silent(&route, &stalled).await;
    let renamed = fs::read(&path).unwrap();

    let mut other = params();
    other["cutId"] = json!(OTHER_CUT);
    let dir = path.parent().unwrap();
    directory_faults::fail(dir, io::ErrorKind::PermissionDenied);
    route.start(2, Op::Status, params()).await;
    assert_eq!(route.body(2, FrameType::Error).await["code"], "unavailable");
    route.start(3, Op::Abort, other.clone()).await;
    assert_eq!(route.body(3, FrameType::Error).await["code"], "unavailable");
    directory_faults::clear(dir);
    assert_eq!(fs::read(&path).unwrap(), renamed);
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    let mut confirmation = route
        .planes
        .agent_data
        .state
        .lock()
        .await
        .confirming
        .clone()
        .unwrap();

    route.status(4, "activated").await;
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );
    route.start(5, Op::Abort, other).await;
    assert_eq!(
        route.body(5, FrameType::Response).await,
        json!({"result":{}})
    );
    assert_eq!(image(&path)["cuts"][OTHER_CUT]["step"], "aborted");
    assert!(confirmation.has_changed().is_ok());
    syncing.resume();
    assert!(confirmation.changed().await.is_err());
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn a_stalled_replacement_refuses_a_second_mutation_until_the_first_finishes() {
    let (_home, _door, receiver) = staged_activation().await;
    let mut route = Route::new(receiver).await;
    let path = path(&route);
    let staged = fs::read(&path).unwrap();
    let (mut replacing, _hook, points) = at_point(&path, Point::BeforeReplace, 1);
    let stalled = route.start(1, Op::Activate, params()).await;
    replacing.wait().await;
    Stop::Deadline.trigger(&route, &stalled, 1).await;
    assert_silent(&route, &stalled).await;

    let attempt = route.start(2, Op::Activate, params()).await;
    assert_eq!(route.body(2, FrameType::Error).await["code"], "unavailable");
    assert!(Instant::now() < attempt.deadline);
    assert_eq!(fs::read(&path).unwrap(), staged);
    assert_eq!(
        *points.lock().unwrap(),
        vec![Point::BeforeFinalAuthorization, Point::BeforeReplace]
    );
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());

    replacing.resume();
    route.status(3, "activated").await;
    route.start(4, Op::Activate, params()).await;
    assert_eq!(
        route.body(4, FrameType::Response).await,
        json!({"result":{}})
    );
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );
    route.finish().await;
}

#[cfg(windows)]
#[tokio::test(start_paused = true)]
async fn windows_uncertain_activation_stays_closed_until_replay_rewrites_the_survivor() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, Op::Prepare.method(), params()).await;
    seal(&door, CUT, &prepared);
    let receiver = durable_planes(&home, &door);
    call(&receiver, Op::Import.method(), params()).await;
    let mut route = Route::new(receiver).await;
    let path = path(&route);
    let (mut renamed, hold) = pause();
    let hold = Mutex::new(Some(hold));
    let fault = faults::install(&path, move |point| {
        if point == Point::AfterRename {
            hold.lock().unwrap().take().unwrap()();
            return Err(io::Error::other("write-through failed after the move"));
        }
        Ok(())
    });
    let running = route.start(1, Op::Activate, params()).await;
    renamed.wait().await;
    assert_eq!(image(&path)["cuts"][CUT]["step"], "activated");
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    tokio::time::advance(running.deadline - Instant::now() - write_context::SYNC_RETRY_CUTOFF / 2)
        .await;
    renamed.resume();
    assert_silent(&route, &running).await;
    drop(fault);

    let saved = fs::read(&path).unwrap();
    fs::write(&path, b"undecodable survivor").unwrap();
    let replay = route.start(2, Op::Activate, params()).await;
    assert_silent(&route, &replay).await;
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());

    fs::write(&path, &saved).unwrap();
    let previous_entry = home.0.join("previous-checkpoint.json");
    fs::hard_link(&path, &previous_entry).unwrap();
    route.start(3, Op::Activate, params()).await;
    assert_eq!(
        route.body(3, FrameType::Response).await,
        json!({"result":{}})
    );
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(fs::read(&previous_entry).unwrap(), saved);
    fs::write(previous_entry, b"old entry").unwrap();
    assert_eq!(fs::read(&path).unwrap(), saved);
    route.finish().await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn exact_replay_remains_silent_when_resync_succeeds_but_checkpoint_decode_fails() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let mut route = Route::new(durable_planes(&home, &door)).await;
    let path = path(&route);
    let (mut renamed, hold) = pause();
    let hold = Mutex::new(Some(hold));
    let fault = faults::install(&path, move |point| {
        if point == Point::AfterRename {
            hold.lock().unwrap().take().unwrap()();
            return Err(io::Error::other("post-rename sync fault"));
        }
        Ok(())
    });
    let running = route.start(1, Op::Abort, params()).await;
    renamed.wait().await;
    tokio::time::advance(running.deadline - Instant::now() - write_context::SYNC_RETRY_CUTOFF / 2)
        .await;
    renamed.resume();
    assert_silent(&route, &running).await;
    drop(fault);

    let saved = fs::read(&path).unwrap();
    fs::write(&path, b"undecodable checkpoint").unwrap();
    // Both repeats must still use the pending key to attempt a resync.
    for corr in [2, 3] {
        let (mut resync, hook, points) = at_point(&path, Point::Sync, 1);
        let replay = route.start(corr, Op::Abort, params()).await;
        resync.wait().await;
        resync.resume();
        assert_silent(&route, &replay).await;
        assert_eq!(*points.lock().unwrap(), vec![Point::Sync]);
        assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
        drop(hook);
    }

    fs::write(&path, &saved).unwrap();
    route.start(4, Op::Abort, params()).await;
    assert_eq!(
        route.body(4, FrameType::Response).await,
        json!({"result":{}})
    );
    route.status(5, "aborted").await;
    assert_eq!(answer_for(&route.planes, AGENT)["private_content"], false);
    assert_eq!(fs::read(&path).unwrap(), saved);
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn persistent_sync_fault_stops_retries_at_the_cutoff_and_exact_replays_stay_silent() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let mut route = Route::new(durable_planes(&home, &door)).await;
    let path = path(&route);
    let (mut second_retry, hold) = pause();
    let hold = Mutex::new(Some(hold));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let starts = Arc::clone(&attempts);
    let fault = faults::install(&path, move |point| match point {
        Point::AfterRename => Err(io::Error::other("final directory sync fault")),
        Point::Sync => {
            let mut attempts = starts.lock().unwrap();
            attempts.push(Instant::now());
            let second = attempts.len() == 2;
            drop(attempts);
            if second {
                hold.lock().unwrap().take().unwrap()();
            }
            Err(io::Error::other("retry sync fault"))
        }
        _ => Ok(()),
    });
    let running = route.start(1, Op::Abort, params()).await;
    second_retry.wait().await;
    assert_eq!(image(&path)["cuts"][CUT]["step"], "aborted");
    // Aborting changed no labels, but uncertainty still closes every answer.
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    let margin = write_context::SYNC_RETRY_CUTOFF;
    tokio::time::advance(running.deadline - margin / 2 - Instant::now()).await;
    second_retry.resume();
    assert_silent(&route, &running).await;
    {
        let attempts = attempts.lock().unwrap();
        assert_eq!(attempts.len(), 2, "another retry started inside the cutoff");
        assert!(attempts
            .iter()
            .all(|&start| running.deadline - start > margin));
    }
    drop(fault);
    let after_rename = fs::read(&path).unwrap();
    tokio::time::advance(running.connection_end - Instant::now() + Duration::from_millis(1)).await;
    route.ping(2).await;

    for (corr, stop) in (3..).zip(STOPS) {
        let (mut resync, hold) = pause();
        let hold = Mutex::new(Some(hold));
        let attempted = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&attempted);
        let fault = faults::install(&path, move |point| {
            seen.lock().unwrap().push(point);
            if point == Point::Sync {
                if let Some(hold) = hold.lock().unwrap().take() {
                    hold();
                }
            }
            Err(io::Error::other("recovery sync fault"))
        });
        let replay = route.start(corr, Op::Abort, params()).await;
        resync.wait().await;
        stop.trigger(&route, &replay, corr).await;
        assert_silent(&route, &replay).await;
        resync.resume();
        route.planes.drain_signal.send_replace(false);
        let mut other_request = params();
        other_request["cutId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        for (i, op, args) in [
            (0, Op::Status, params()),
            (1, Op::Describe, json!({})),
            (2, Op::Diverged, params()),
            (3, Op::Busy, json!({"refs":params()["refs"]})),
            (4, Op::Abort, other_request),
        ] {
            let control = 20 + corr * 10 + i;
            route.start(control, op, args).await;
            assert_eq!(
                route.body(control, FrameType::Error).await["code"],
                "unavailable"
            );
        }
        assert_eq!(*attempted.lock().unwrap(), vec![Point::Sync; 6]);
        assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
        assert_eq!(fs::read(&path).unwrap(), after_rename);
        drop(fault);
    }

    route.status(9, "aborted").await;
    assert_eq!(answer_for(&route.planes, AGENT)["private_content"], false);
    route.start(10, Op::Abort, params()).await;
    assert_eq!(
        route.body(10, FrameType::Response).await,
        json!({"result":{}})
    );
    assert_eq!(fs::read(&path).unwrap(), after_rename);

    let _transient = faults::install(&path, |point| {
        if point == Point::AfterRename {
            Err(io::Error::other("transient post-rename sync fault"))
        } else {
            Ok(())
        }
    });
    let mut other = params();
    other["cutId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    route.start(11, Op::Abort, other).await;
    assert_eq!(
        route.body(11, FrameType::Response).await,
        json!({"result":{}})
    );
    assert_eq!(answer_for(&route.planes, AGENT)["private_content"], false);
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn uncertain_exact_replay_on_a_surviving_prior_image_runs_as_a_fresh_write() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&home, &door);
    let mut other = params();
    other["cutId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    call(&planes, Op::Abort.method(), other).await;
    let mut route = Route::new(planes).await;
    let path = path(&route);
    let prior = fs::read(&path).unwrap();
    let (mut renamed, hold) = pause();
    let hold = Mutex::new(Some(hold));
    let attempts = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&attempts);
    let fault = faults::install(&path, move |point| match point {
        Point::AfterRename => {
            hold.lock().unwrap().take().unwrap()();
            Err(io::Error::other("post-rename sync fault"))
        }
        Point::Sync => {
            *seen.lock().unwrap() += 1;
            Err(io::Error::other("retry sync fault"))
        }
        _ => Ok(()),
    });
    let running = route.start(1, Op::Abort, params()).await;
    renamed.wait().await;
    // Drive to the retry cutoff without selecting a competing stop.
    tokio::time::advance(running.deadline - Instant::now() - write_context::SYNC_RETRY_CUTOFF / 2)
        .await;
    renamed.resume();
    assert_silent(&route, &running).await;
    assert_eq!(*attempts.lock().unwrap(), 0);
    assert_eq!(image(&path)["cuts"][CUT]["step"], "aborted");
    drop(fault);

    // Present the prior image as if the unconfirmed rename had not survived.
    fs::write(&path, prior).unwrap();
    let (mut new_write, _hook, _) = at_point(&path, Point::BeforeReplace, 1);
    route.start(2, Op::Abort, params()).await;
    new_write.wait().await;
    assert!(image(&path)["cuts"].get(CUT).is_none());
    new_write.resume();
    assert_eq!(
        route.body(2, FrameType::Response).await,
        json!({"result":{}})
    );
    route.status(3, "aborted").await;
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn cold_start_refuses_until_it_can_publish_the_surviving_activated_image() {
    use crate::private_content::directory_faults;

    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, Op::Prepare.method(), params()).await;
    seal(&door, CUT, &prepared);
    let receiver = durable_planes(&home, &door);
    call(&receiver, Op::Import.method(), params()).await;
    call(&receiver, Op::Activate.method(), params()).await;
    let path = receiver
        .agent_data
        .checkpoint_path_for_test()
        .clone()
        .unwrap();
    let saved = fs::read(&path).unwrap();
    drop(receiver);
    door.calls.lock().unwrap().clear();

    let dir = path.parent().unwrap();
    directory_faults::fail(dir, io::ErrorKind::PermissionDenied);
    let mut route = Route::new(durable_planes(&home, &door)).await;
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    for (corr, op, params) in [
        (1, Op::Describe, json!({})),
        (2, Op::Status, params()),
        (3, Op::Activate, params()),
    ] {
        route.start(corr, op, params).await;
        assert_eq!(
            route.body(corr, FrameType::Error).await["code"],
            "unavailable"
        );
    }
    assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    assert_eq!(fs::read(&path).unwrap(), saved);
    directory_faults::clear(dir);
    #[cfg(windows)]
    {
        route
            .planes
            .agent_data
            .retry_view(&route.planes.private_content)
            .await;
        assert_eq!(answer_for(&route.planes, AGENT), closed_answer());
    }
    route.status(4, "activated").await;
    assert_eq!(
        answer_for(&route.planes, AGENT)["sources"],
        json!(["desktop_app"])
    );
    route.start(5, Op::Activate, params()).await;
    assert_eq!(
        route.body(5, FrameType::Response).await,
        json!({"result":{}})
    );
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert!(door.calls.lock().unwrap().is_empty());
    route.finish().await;
}
