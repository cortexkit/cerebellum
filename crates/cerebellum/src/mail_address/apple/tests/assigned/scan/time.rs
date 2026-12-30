use super::*;

fn budget() -> Instant {
    Instant::now() + Duration::from_millis(2_900)
}

#[tokio::test]
async fn early_stop_releases_progress_over_slow_excluded_mail_but_not_if_nothing_fits() {
    const LAST: u64 = 20;
    let trial = trial_with(
        (1..=LAST)
            .map(|id| {
                if id == LAST {
                    sample("a", id, id as i64)
                } else {
                    junk(id, id as i64)
                }
            })
            .collect(),
    );
    trial.hook(|event, mail| {
        let delay = match event {
            Event::Fact(1, Fact::Junk) => 130,
            Event::Fact(_, Fact::Junk) => 50,
            Event::Inboxes | Event::Numbers(_) | Event::Dates(_) => 15,
            _ => 0,
        };
        *mail.scan_clock.as_mut().unwrap() += Duration::from_millis(delay);
        None
    });
    let deadline_for = |millis| {
        let deadline = soon();
        trial.change(|mail| mail.scan_clock = Some(deadline - Duration::from_millis(millis)));
        deadline
    };
    let scan = trial.scan(None, all);
    let start = scan.start().unwrap();
    let first = trial
        .worker
        .assigned_page(scan, Loopback::Refuse, deadline_for(2_420))
        .await
        .unwrap()
        .unwrap();
    let skipped = incomplete(first, Failure::Deadline);
    assert!(skipped.continuation == start);
    assert!(fact_numbers(&trial.events(), Fact::Junk).is_empty());

    let mut continuation = skipped.continuation;
    let mut asked = Vec::new();
    let mut advanced = false;
    for pass in 0..LAST {
        let answer = trial
            .worker
            .assigned_page(
                trial.scan(Some(continuation.clone()), all),
                Loopback::Refuse,
                deadline_for(2_900),
            )
            .await
            .unwrap()
            .unwrap();
        let events = trial.events();
        let reads = fact_numbers(&events, Fact::Junk);
        if pass == 0 {
            // The first slow read raises the estimate. The fourth candidate
            // would fit one facts read at that estimate but not two.
            assert_eq!(reads, [1, 2, 3]);
        }
        asked.extend(reads);
        match answer {
            ScanPage::Complete(released) => {
                assert!(advanced);
                assert_eq!(row_numbers(&released.rows), [LAST]);
                assert_eq!(asked, (1..=LAST).chain([LAST]).collect::<Vec<_>>());
                let limits = trial.raw.limits.lock().unwrap();
                assert!(limits
                    .iter()
                    .filter(|(event, _)| matches!(
                        event,
                        Event::Inboxes | Event::Numbers(_) | Event::Dates(_)
                    ))
                    .all(|(_, limit)| *limit >= Duration::from_secs(2)));
                return;
            }
            page => {
                let stopped = incomplete(page, Failure::Deadline);
                assert!(stopped.adapter_checked_rows().is_empty());
                assert!(stopped.continuation != continuation);
                continuation = stopped.continuation;
                advanced = true;
            }
        }
    }
    panic!("the match was never reached through the continuations");
}

#[tokio::test]
async fn hard_expiry_of_release_returns_only_deadline_and_can_retry_the_original_cursor() {
    let trial = trial();
    let (release, stalled) = std::sync::mpsc::channel();
    let mut reads = 0;
    trial.hook(move |event, _| {
        if *event == Event::Fact(1, Fact::Junk) {
            reads += 1;
            if reads == 2 {
                stalled.recv_timeout(HANG_GUARD).unwrap();
            }
        }
        None
    });
    let start = trial.scan(None, all).start().unwrap();
    let expired = trial
        .worker
        .assigned_page(
            trial.scan(Some(start.clone()), all),
            Loopback::Refuse,
            budget(),
        )
        .await;
    assert_eq!(expired.err(), Some(SourceError::Deadline));
    release.send(()).unwrap();

    let rows = complete(trial.pass(trial.scan(Some(start), all)).await);
    assert_eq!(row_numbers(&rows), [1]);
    let events = trial.events();
    let before_retry = account_events().len() + lists().len() + facts().len();
    assert_eq!(events[before_retry], Event::Fact(1, Fact::Junk));
    assert_eq!(fact_numbers(&events, Fact::Junk), [1, 1, 1, 1]);
}

#[tokio::test]
async fn cancelled_and_expired_waiters_send_nothing_and_a_started_scan_keeps_the_permit() {
    let trial = Arc::new(trial());
    let (release, stalled) = std::sync::mpsc::channel();
    let (signal, entered) = tokio::sync::oneshot::channel();
    let mut signal = Some(signal);
    trial.hook(move |event, _| {
        if *event != Event::Fact(1, Fact::Junk) {
            return None;
        }
        if let Some(signal) = signal.take() {
            signal.send(()).unwrap();
            stalled.recv_timeout(HANG_GUARD).unwrap();
        }
        None
    });
    let spawn = || {
        let trial = Arc::clone(&trial);
        tokio::spawn(async move { trial.pass(trial.scan(None, all)).await })
    };
    let first = spawn();
    tokio::time::timeout(HANG_GUARD, entered)
        .await
        .unwrap()
        .unwrap();
    let cancelled_waiter = spawn();
    trial.worker.wait_for_queued(2).await;
    cancelled_waiter.abort();
    assert!(cancelled_waiter.await.err().unwrap().is_cancelled());

    let short = Instant::now() + Duration::from_millis(25);
    let expired = trial
        .worker
        .assigned_page(trial.scan(None, all), Loopback::Refuse, short)
        .await;
    assert_eq!(expired.err(), Some(SourceError::Deadline));

    first.abort();
    assert!(first.await.err().unwrap().is_cancelled());
    let next = spawn();
    trial.worker.wait_for_queued(4).await;
    assert!(!next.is_finished());
    release.send(()).unwrap();
    let rows = complete(next.await.ok().unwrap());
    assert_eq!(row_numbers(&rows), [1]);

    let once = [
        account_events().as_slice(),
        &lists(),
        &facts(),
        &facts(),
        &account_events(),
        &lists(),
    ]
    .concat();
    assert_eq!(trial.events(), [once.as_slice(), once.as_slice()].concat());
}
