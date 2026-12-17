use super::*;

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
    let path = receiver.agent_data.path.clone().unwrap();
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
