use super::*;

fn receipt(revision: u64) -> Value {
    json!({"acked": true, "restriction_revision": revision.to_string()})
}

impl Peer {
    fn ack(&self, owner: &str, reply: Reply) {
        self.0.lock().unwrap().ack.insert(owner.to_owned(), reply);
    }

    fn sent(&self, owner: &str) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(method, params)| *method == ACK && params["agent_id"] == owner)
            .map(|(_, params)| params["restriction_revision"].clone())
            .collect()
    }
}

pub(super) struct Jobs(Vec<tokio::task::JoinHandle<()>>);

impl Drop for Jobs {
    fn drop(&mut self) {
        for job in &self.0 {
            job.abort();
        }
    }
}

impl Jobs {
    async fn stop(mut self) {
        for job in &self.0 {
            job.abort();
        }
        for job in self.0.drain(..) {
            let _ = job.await;
        }
    }
}

impl Rig {
    pub(super) fn background(&self) -> Jobs {
        let reader = Arc::clone(&self.reader);
        let writer = tokio::spawn(async move { reader.drive_writer().await });
        let reader = Arc::clone(&self.reader);
        let confirms = tokio::spawn(async move { reader.retry_owners().await });
        Jobs(vec![writer, confirms])
    }

    async fn attempt(&self, owner: &str) {
        let stamp = *self.reader.lease.borrow();
        self.reader
            .confirm_owner(stamp, owner, Instant::now() + CHECK_READ_BUDGET)
            .await;
    }

    async fn confirmed(&self, owner: &str, revision: u64) {
        reached(|| self.store.mail_ack_confirmed_for_test(owner, revision)).await;
    }
}

/// Sleeps between looks: on a paused clock the test then looks only while the
/// reader has nothing to do. A look can take the store's lock, and the reader
/// answers a lock that is taken with a retry, which a clock that never moves
/// would hold back for good.
pub(super) async fn reached(mut predicate: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while !predicate() {
        assert!(
            std::time::Instant::now() < deadline,
            "Mail reader did not reach the expected state"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test]
async fn k1_r1_pending_and_restrict_only_confirm_exact_durable_rows_after_their_own_drains() {
    let peer = Peer::default();
    peer.inventory(inventory(4, &[]));
    peer.access(A, access(4, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    let held_a = rig
        .store
        .admit_registry_test(rig.result(A).await.ok().unwrap())
        .ok()
        .unwrap();
    let recorded_ack = recorded("ack");
    assert_eq!(recorded_ack["caller"], "reserved:cerebellum");
    peer.ack(A, Reply::Envelope(recorded_ack["reply"].clone()));
    peer.ack(B, Reply::Body(receipt(7)));
    peer.inventory(inventory(11, &[(A, 1, true), (B, 7, true)]));
    let mut pending = access(11, 1, true, "here", 0);
    pending["assignments"] = json!([{"state":"pending","revision":"2"}]);
    peer.access(A, pending);
    peer.access(B, access(11, 7, true, "moving", 0));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    assert_eq!(rig.result(B).await.err(), Some(LIMITED));
    let _jobs = rig.background();
    rig.confirmed(B, 7).await;
    assert_eq!(
        rig.saved()["decisions"],
        json!([
            {"agent_id":A,"restriction_revision":"1","restricted":true},
            {"agent_id":B,"restriction_revision":"7","restricted":true}
        ])
    );
    assert!(peer.sent(A).is_empty());
    drop(held_a);
    rig.confirmed(A, 1).await;
    assert_eq!(
        peer.sent(A),
        [recorded_ack["request"]["params"]["restriction_revision"].clone()]
    );
    assert_eq!(peer.sent(B), [json!("7")]);
}

#[tokio::test(start_paused = true)]
async fn k4_quiet_retries_recover_a_failed_first_write_and_a_failed_access() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true), (B, 1, true)]));
    peer.access(A, access(1, 1, true, "here", 0));
    peer.ack(A, Reply::Body(receipt(1)));
    peer.ack(B, Reply::Body(receipt(1)));
    let rig = Rig::new(peer.clone(), false, Some(ID), None);
    rig.store.fail_first_mail_limits_write(true);
    rig.snapshot().await.unwrap();
    let _jobs = rig.background();
    reached(|| {
        *rig.reader.writes_done.borrow() > 0
            && rig.reader.attempts_done.load(Ordering::Relaxed) >= 2
    })
    .await;
    // While the retry holds the store, the refusal says that the limit isn't known.
    reached(|| [A, B].map(|owner| rig.store.mail_refusal(owner)) == [LIMITED, LIMITED]).await;
    assert!(!rig.files().join("limits.json").exists());
    assert_eq!(peer.count(ACK), 0);
    rig.store.fail_first_mail_limits_write(false);
    peer.access(B, access(1, 1, true, "unknown", 0));
    // A failed try is counted before its next one is planned. If the time moves in
    // between, that next one lies ahead again, so move the time until both are done.
    let end = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while ![A, B]
        .iter()
        .all(|owner| rig.store.mail_ack_confirmed_for_test(owner, 1))
    {
        assert!(std::time::Instant::now() < end, "no retry succeeded");
        tokio::time::advance(RETRY_DELAY + CHECK_READ_BUDGET).await;
        let tried = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < tried
            && ![A, B]
                .iter()
                .all(|owner| rig.store.mail_ack_confirmed_for_test(owner, 1))
        {
            tokio::task::yield_now().await;
        }
    }
    assert_eq!(peer.count(RESTRICTIONS), 1);
    assert_eq!(peer.count(ACK), 2);
}

#[tokio::test]
async fn k5_only_pre_lift_work_delays_application_or_a_fresh_connection_receipt() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.access(A, access(1, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    let old = rig
        .store
        .admit_registry_test(rig.result(A).await.ok().unwrap())
        .ok()
        .unwrap();
    peer.inventory(inventory(2, &[(A, 2, false)]));
    peer.access(A, access(2, 2, false, "here", 0));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    assert!(!rig.files().exists());
    let gate = Arc::new(Notify::new());
    peer.ack(A, Reply::Held(Arc::clone(&gate), receipt(2)));
    let _jobs = rig.background();
    drop(old);
    reached(|| peer.sent(A).len() == 1).await;
    let new = rig
        .store
        .admit_registry_test(rig.result(A).await.ok().unwrap())
        .ok()
        .unwrap();
    assert_eq!(rig.saved()["decisions"][0]["restricted"], false);

    peer.ack(A, Reply::Body(receipt(2)));
    rig.lease.update(Update::Closed);
    rig.refresh(Update::Opened).await.unwrap();
    // The old reply is outstanding across the reopen; it cannot settle the new connection.
    assert!(!rig.store.mail_ack_confirmed_for_test(A, 2));
    assert_eq!(peer.sent(A), [json!("2")]);
    gate.notify_one();
    rig.confirmed(A, 2).await;
    assert_eq!(peer.sent(A), [json!("2"), json!("2")]);
    assert_eq!(new.in_flight_for_test(), 1);
}

#[tokio::test(start_paused = true)]
async fn k4_saving_a_lift_does_not_skip_the_retry_delay_for_its_failed_receipt() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 2, false)]));
    peer.access(A, access(1, 2, false, "here", 0));
    peer.ack(A, Reply::Refused);
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    let _jobs = rig.background();
    reached(|| rig.reader.attempts_done.load(Ordering::Relaxed) == 1).await;
    assert_eq!(peer.sent(A), [json!("2")]);
    assert_eq!(rig.saved()["decisions"][0]["restricted"], false);

    tokio::time::advance(RETRY_DELAY / 2).await;
    assert!(rig.result(A).await.is_ok());
    assert_eq!(peer.sent(A), [json!("2")]);
    peer.ack(A, Reply::Body(receipt(2)));
    tokio::time::advance(RETRY_DELAY / 2).await;
    rig.confirmed(A, 2).await;
    assert_eq!(peer.sent(A), [json!("2"), json!("2")]);
}

#[tokio::test]
async fn l1_u2_a_lift_is_local_at_every_residence_even_when_its_receipt_is_lost() {
    for residence in ["here", "elsewhere", "moving", "unknown"] {
        let peer = Peer::default();
        peer.inventory(inventory(11, &[(A, 1, true)]));
        let mut restricted = recorded_result("access");
        let mut lift = recorded_result("access-lift");
        if residence != "here" {
            // Only here uses the actual recorded readings. The other residences are synthetic.
            restricted = access(11, 1, true, residence, 0);
            lift = access(8, 2, false, residence, 0);
        }
        peer.access(A, restricted.clone());
        peer.ack(A, Reply::Envelope(recorded("ack")["reply"].clone()));
        let rig = Rig::new(peer.clone(), false, Some(ID), None);
        rig.snapshot().await.unwrap();
        rig.persist();
        rig.attempt(A).await;
        assert!(rig.store.mail_ack_confirmed_for_test(A, 1));

        peer.inventory(recorded_result("lift"));
        peer.access(A, lift);
        peer.ack(A, Reply::Lost);
        rig.refresh(Update::MarkerChanged).await.unwrap();
        assert_ne!(rig.result(A).await.err(), Some(LIMITED));
        rig.attempt(A).await;
        assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "2");
        assert_ne!(rig.result(A).await.err(), Some(LIMITED));
        assert!(!rig.store.mail_ack_confirmed_for_test(A, 2));
        assert_eq!(peer.sent(A), [json!("1"), json!("2")]);

        peer.inventory(recorded_result("re-restricted"));
        peer.access(A, restricted);
        rig.refresh(Update::MarkerChanged).await.unwrap();
        rig.persist();
        rig.attempt(A).await;
        assert_eq!(rig.store.mail_refusal(A), LIMITED);
        assert_eq!(peer.sent(A), [json!("1"), json!("2")]);
        peer.access(A, access(11, 3, true, residence, 0));
        peer.ack(A, Reply::Body(receipt(3)));
        rig.attempt(A).await;
        assert!(rig.store.mail_ack_confirmed_for_test(A, 3));
    }
}

#[tokio::test]
async fn k5_a_late_success_does_not_settle_a_new_revision_or_the_other_verdict_at_a_tie() {
    for next in [2, 3] {
        let peer = Peer::default();
        peer.inventory(inventory(1, &[(A, 2, false)]));
        peer.access(A, access(1, 2, false, "here", 0));
        let gate = Arc::new(Notify::new());
        peer.ack(A, Reply::Held(Arc::clone(&gate), receipt(2)));
        let rig = Rig::new(peer.clone(), true, Some(ID), None);
        assert!(rig.result(A).await.is_ok());
        let ((), ()) = tokio::join!(rig.attempt(A), async {
            reached(|| peer.sent(A).len() == 1).await;
            peer.inventory(inventory(2, &[(A, next, true)]));
            peer.access(A, access(2, next, true, "here", 0));
            rig.refresh(Update::MarkerChanged).await.unwrap();
            rig.persist();
            gate.notify_one();
        });
        assert!(!rig.store.mail_ack_confirmed_for_test(A, next));
        peer.ack(A, Reply::Body(receipt(next)));
        rig.attempt(A).await;
        assert!(rig.store.mail_ack_confirmed_for_test(A, next));
        assert_eq!(peer.sent(A), [json!("2"), json!(next.to_string())]);
    }
}

#[tokio::test]
async fn l2_the_lift_owns_its_disk_publication_but_not_the_other_owners_verdict() {
    for lose_proof in [false, true] {
        let peer = Peer::default();
        peer.inventory(inventory(1, &[(A, 1, true)]));
        peer.access(A, access(1, 1, true, "here", 0));
        let rig = Rig::new(peer.clone(), true, Some(ID), None);
        rig.snapshot().await.unwrap();
        rig.persist();
        peer.inventory(inventory(2, &[(A, 2, false)]));
        peer.access(A, access(2, 2, false, "here", 0));
        rig.refresh(Update::MarkerChanged).await.unwrap();
        let (paused, synced) = tokio::sync::oneshot::channel();
        let (resume, wait) = std::sync::mpsc::channel();
        rig.store.after_mail_sync_for_test(move || {
            paused.send(()).unwrap();
            wait.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
        });
        let reader = Arc::clone(&rig.reader);
        let lift = tokio::spawn(async move { reader.lookup(A, cutoff()).await });
        timeout_at(cutoff(), synced).await.unwrap().unwrap();
        assert_eq!(
            rig.saved()["decisions"],
            json!([
                {"agent_id":A,"restriction_revision":"2","restricted":false}
            ])
        );
        assert_eq!(rig.store.mail_refusal(A), LIMITED);
        peer.access(B, access(2, 7, true, "here", 0));
        assert_eq!(rig.result(B).await.err(), Some(LIMITED));
        // A second writer queues behind the lift, even though B's restriction already took effect.
        let store = Arc::clone(&rig.store);
        let second_writer = spawn_blocking(move || store.write_mail_registry_state());
        if lose_proof {
            let limits = rig.files().join("limits.json");
            let bytes = std::fs::read(&limits).unwrap();
            std::fs::rename(&limits, rig.files().join("original-limits")).unwrap();
            std::fs::write(&limits, bytes).unwrap();
            assert!(rig.store.mail_file_proof(A).unwrap().0.is_none());
        }
        assert_eq!(rig.saved()["decisions"].as_array().unwrap().len(), 1);
        resume.send(()).unwrap();
        let result = lift.await.unwrap();
        if lose_proof {
            assert_eq!(result.err(), Some(LIMITED));
        }
        second_writer.await.unwrap().unwrap();
        let saved = rig.saved();
        assert_eq!(saved["decisions"][0]["restricted"], lose_proof);
        assert_eq!(
            saved["decisions"][1],
            json!({"agent_id":B,"restriction_revision":"7","restricted":true})
        );
        if !lose_proof {
            assert!(rig.result(A).await.is_ok());
        }
    }
}

#[tokio::test]
async fn l2_two_ready_lifts_both_publish_and_acknowledge() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true), (B, 1, true)]));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    peer.inventory(inventory(2, &[(A, 2, false), (B, 2, false)]));
    for owner in [A, B] {
        peer.access(owner, access(2, 2, false, "here", 0));
        peer.ack(owner, Reply::Body(receipt(2)));
    }
    let inventory = rig.refresh(Update::MarkerChanged).await.unwrap();
    let stamp = *rig.reader.lease.borrow();
    for owner in [A, B] {
        let access = rig.reader.live(stamp, owner, cutoff()).await.unwrap();
        assert!(rig
            .store
            .prepare_mail_lift(owner, (stamp, &inventory, &access), cutoff()));
    }
    rig.persist();
    assert_eq!(
        rig.saved()["decisions"],
        json!([
            {"agent_id":A,"restriction_revision":"2","restricted":false},
            {"agent_id":B,"restriction_revision":"2","restricted":false}
        ])
    );
    tokio::join!(rig.attempt(A), rig.attempt(B));
    for owner in [A, B] {
        assert!(rig.store.mail_ack_confirmed_for_test(owner, 2));
        assert_eq!(peer.sent(owner), [json!("2")]);
    }
}

#[tokio::test]
async fn k2_only_verified_positive_current_decisions_are_sent() {
    for (rows, mut live, identity, watch_open) in [
        (vec![], access(11, 0, false, "here", 0), Some(ID), true),
        (
            vec![(A, 3, true)],
            access(11, 2, true, "here", 0),
            Some(ID),
            true,
        ),
        (
            vec![(A, 3, true)],
            access(11, 3, false, "here", 0),
            Some(ID),
            true,
        ),
        (
            vec![(A, 3, true)],
            access(12, 3, true, "here", 0),
            Some(ID),
            true,
        ),
        (
            vec![(A, 3, true)],
            access(11, 3, true, "stale", 0),
            Some(ID),
            true,
        ),
        (
            vec![(A, 3, true)],
            access(11, 3, true, "here", 0),
            None,
            true,
        ),
        (
            vec![(A, 3, true)],
            access(11, 3, true, "here", 0),
            Some(ID),
            false,
        ),
    ] {
        if live["residence"] == "stale" {
            live["residence"] = json!("here");
            live["sync_state"] = json!("stale");
        }
        let peer = Peer::default();
        peer.inventory(inventory(11, &rows));
        peer.access(A, live);
        peer.ack(A, Reply::Body(receipt(3)));
        let rig = Rig::new(peer.clone(), false, identity, None);
        rig.snapshot().await.unwrap();
        rig.persist();
        if !watch_open {
            rig.lease.update(Update::Closed);
        }
        rig.attempt(A).await;
        assert!(peer.sent(A).is_empty());
        if !rows.is_empty() {
            assert_eq!(rig.saved()["decisions"][0]["restricted"], true);
        }
    }
}

#[tokio::test]
async fn r1_registry_refusing_the_undeclared_reader_never_receives_an_ack_from_it() {
    let peer = Peer::default(); // Both evidence methods are refused by this peer.
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    assert!(rig.snapshot().await.is_none());
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    rig.attempt(A).await;
    assert_eq!(peer.0.lock().unwrap().ack_opened, 0);
    assert_eq!(peer.count(ACK), 0);
}

#[tokio::test]
async fn k2_a_failed_records_open_or_command_write_never_becomes_a_clear_drain() {
    for records_opened in [false, true] {
        let peer = Peer::default();
        peer.inventory(inventory(1, &[]));
        peer.access(A, access(1, 0, false, "here", 0));
        let rig = Rig::with_records(peer.clone(), true, Some(ID), None, records_opened);
        let permit = rig.result(A).await.ok().unwrap();
        let command = rig.store.reserve_mail_registry_test(&permit).unwrap();
        peer.inventory(inventory(2, &[(A, 1, true), (B, 1, true)]));
        for owner in [A, B] {
            peer.access(owner, access(2, 1, true, "here", 0));
            peer.ack(owner, Reply::Body(receipt(1)));
        }
        rig.refresh(Update::MarkerChanged).await.unwrap();
        rig.persist();
        rig.attempt(A).await;
        assert!(peer.sent(A).is_empty());
        command.finish(false);
        rig.store.mail_call_records_opened(true).unwrap(); // not a recovery of a failed open
        rig.attempt(A).await;
        rig.attempt(B).await;
        assert!(peer.sent(A).is_empty());
        assert_eq!(peer.sent(B).len(), usize::from(records_opened));

        peer.inventory(inventory(3, &[(A, 2, false)]));
        peer.access(A, access(3, 2, false, "here", 0));
        rig.refresh(Update::MarkerChanged).await.unwrap();
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        assert_eq!(rig.saved()["decisions"][0]["restricted"], true);
    }
}

#[tokio::test]
async fn k3_invalidation_before_handoff_sends_no_frame() {
    let peer = Peer::default();
    peer.inventory(inventory(11, &[(A, 1, true)]));
    peer.access(A, recorded_result("access"));
    peer.ack(A, Reply::Body(receipt(1)));
    let rig = Rig::new(peer.clone(), false, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    let gate = Arc::new(Notify::new());
    peer.0.lock().unwrap().ack_open_gate = Some(Arc::clone(&gate));
    let ((), ()) = tokio::join!(rig.attempt(A), async {
        reached(|| peer.0.lock().unwrap().ack_opened == 1).await;
        rig.lease.update(Update::MarkerChanged);
        gate.notify_one();
    });
    assert!(peer.sent(A).is_empty());
    rig.snapshot().await.unwrap();
    rig.attempt(A).await;
    assert_eq!(peer.sent(A), [json!("1")]);
    assert!(rig.store.mail_ack_confirmed_for_test(A, 1));
}

#[tokio::test(start_paused = true)]
async fn k3_k4_o5_a_silent_ack_closes_at_budget_and_retries_without_delaying_other_owners() {
    let peer = Peer::default();
    peer.inventory(inventory(11, &[(A, 1, true), (C, 1, true)]));
    peer.access(A, recorded_result("access"));
    peer.access(B, access(11, 0, false, "here", 0));
    peer.access(C, access(11, 1, true, "here", 0));
    peer.ack(C, Reply::Body(receipt(1)));
    peer.ack(A, Reply::Silent);
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    let _jobs = rig.background();
    reached(|| peer.sent(A).len() == 1).await;
    rig.confirmed(C, 1).await;
    assert!(rig.result(B).await.is_ok());
    assert_eq!(rig.store.mail_refusal(A), LIMITED);
    let closed = peer.0.lock().unwrap().dropped_routes;
    tokio::time::advance(CHECK_READ_BUDGET).await;
    reached(|| peer.0.lock().unwrap().dropped_routes > closed).await;
    reached(|| rig.reader.attempts_done.load(Ordering::Relaxed) >= 2).await;
    assert!(!rig.store.mail_ack_confirmed_for_test(A, 1));
    peer.ack(A, Reply::Envelope(recorded("ack")["reply"].clone()));
    tokio::time::advance(RETRY_DELAY).await;
    rig.confirmed(A, 1).await;
    assert_eq!(peer.sent(A), [json!("1"), json!("1")]);
    assert_eq!(peer.sent(C), [json!("1")]);
}

#[tokio::test]
async fn r1_o5_lost_refused_and_malformed_replies_after_handoff_do_not_change_either_verdict() {
    let peer = Peer::default();
    peer.inventory(inventory(11, &[(A, 1, true)]));
    peer.access(A, recorded_result("access"));
    peer.access(B, access(11, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    for (index, bad) in [
        Reply::Lost,
        Reply::Refused,
        Reply::Envelope(json!({"result":receipt(1),"error":{}})),
        Reply::Body(json!({"acked":"true","restriction_revision":"1"})),
        Reply::Body(json!({"acked":true,"restriction_revision":"01"})),
        Reply::Body(receipt(2)),
    ]
    .into_iter()
    .enumerate()
    {
        peer.ack(A, bad);
        rig.attempt(A).await;
        assert_eq!(peer.sent(A).len(), index + 1);
        assert!(!rig.store.mail_ack_confirmed_for_test(A, 1));
        assert_eq!(rig.store.mail_refusal(A), LIMITED);
        assert!(rig.result(B).await.is_ok());
    }
    peer.ack(A, Reply::Envelope(recorded("ack")["reply"].clone()));
    rig.attempt(A).await;
    assert!(rig.store.mail_ack_confirmed_for_test(A, 1));
    assert_eq!(peer.sent(A), vec![json!("1"); 7]);
}

#[tokio::test(start_paused = true)]
async fn k5_r3_d3_a_settled_quiet_reader_only_runs_again_on_new_work() {
    let peer = Peer::default();
    peer.inventory(inventory(11, &[(A, 1, true)]));
    peer.access(A, recorded_result("access"));
    peer.ack(A, Reply::Envelope(recorded("ack")["reply"].clone()));
    let mut rig = Rig::new(peer.clone(), false, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    let jobs = rig.background();
    rig.confirmed(A, 1).await;
    reached(|| {
        *rig.reader.writes_done.borrow() > 0 && rig.reader.attempts_done.load(Ordering::Relaxed) > 0
    })
    .await;
    let scans = rig.store.mail_file_scans_for_test();
    assert_eq!(peer.count(ACCESS), 1);
    tokio::time::advance(Duration::from_secs(600)).await;
    // Let runnable tasks react to any timer made ready by the clock jump.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(peer.count(ACCESS), 1);
    assert_eq!(peer.count(RESTRICTIONS), 1);
    assert_eq!(rig.store.mail_file_scans_for_test(), scans);

    rig.refresh(Update::MarkerChanged).await.unwrap(); // New publisher; same connection.
    reached(|| rig.reader.attempts_done.load(Ordering::Relaxed) == 2).await;
    assert_eq!(peer.count(ACCESS), 2);
    assert_eq!(peer.sent(A), [json!("1")]);
    let floor = rig.files().join("format-floor.json");
    std::fs::remove_file(&floor).unwrap();
    // The discovering check starts the repair, without an inventory or another receipt.
    rig.store.mail_file_proof(B).unwrap();
    reached(|| floor.exists() && !rig.store.mail_write_pending()).await;
    reached(|| rig.reader.attempts_done.load(Ordering::Relaxed) == 3).await;
    assert_eq!(peer.count(ACCESS), 3);
    assert_eq!(peer.count(RESTRICTIONS), 2);
    assert_eq!(peer.sent(A), [json!("1")]);

    rig.refresh(Update::Reset).await.unwrap();
    rig.confirmed(A, 1).await;
    assert_eq!(peer.sent(A), [json!("1"), json!("1")]);
    jobs.stop().await;
    rig.task.abort();
    let _ = (&mut rig.task).await;
    let home = Arc::clone(&rig.home);
    drop(rig);
    let restarted = Arc::new(AbilityGrants::at_data_home(home.path(), None));
    restarted.mail_call_records_opened(true).unwrap();
    let (fresh, lease, inventory) = Reader::attach(
        &restarted,
        Arc::new(peer.clone()),
        Some("02020202020202020202020202020202"),
        None,
        None,
    )
    .unwrap();
    let _tasks = Jobs(vec![
        tokio::spawn({
            let fresh = Arc::clone(&fresh);
            async move { fresh.drive_inventory(inventory).await }
        }),
        tokio::spawn({
            let fresh = Arc::clone(&fresh);
            async move { fresh.drive_writer().await }
        }),
        tokio::spawn(async move { fresh.retry_owners().await }),
    ]);
    lease.update(Update::Opened);
    reached(|| restarted.mail_ack_confirmed_for_test(A, 1)).await;
    assert_eq!(peer.sent(A), [json!("1"), json!("1"), json!("1")]);
}

#[tokio::test]
async fn i2_an_outstanding_read_and_receipt_at_connection_end_are_not_evidence() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true)]));
    peer.access(A, access(1, 1, true, "here", 0));
    let read = Arc::new(Notify::new());
    let ack = Arc::new(Notify::new());
    peer.0.lock().unwrap().access.insert(
        B.into(),
        Reply::Held(Arc::clone(&read), access(1, 1, true, "here", 0)),
    );
    peer.ack(A, Reply::Held(Arc::clone(&ack), receipt(1)));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    let (_, (), ()) = tokio::join!(rig.result(B), rig.attempt(A), async {
        reached(|| peer.count(ACCESS) >= 2 && peer.count(ACK) == 1).await;
        rig.lease.update(Update::Closed);
        ack.notify_one();
        read.notify_one();
    });
    assert_eq!(rig.store.mail_refusal(B), UNKNOWN);
    peer.ack(A, Reply::Body(receipt(1)));
    rig.refresh(Update::Opened).await.unwrap();
    assert!(!rig.store.mail_ack_confirmed_for_test(A, 1));
    rig.attempt(A).await;
    assert_eq!(peer.sent(A), [json!("1"), json!("1")]);
    assert!(rig.store.mail_ack_confirmed_for_test(A, 1));
}

#[tokio::test]
async fn d15_a_foreign_high_false_keeps_frames_for_the_lower_applied_true_off_the_route() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 3, true)]));
    peer.access(A, access(1, 3, true, "here", 0));
    peer.ack(A, Reply::Body(receipt(3)));
    let rig = Rig::new(peer.clone(), false, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();
    std::fs::write(
        rig.files().join("limits.json"),
        AbilityGrants::test_mail_limits_bytes(vec![row(A, 5, false)]),
    )
    .unwrap();
    rig.store.mail_file_proof(A).unwrap();
    rig.persist();
    assert_eq!(rig.saved()["decisions"][0]["restriction_revision"], "3");
    for event in [Update::MarkerChanged, Update::Opened] {
        if matches!(event, Update::Opened) {
            rig.lease.update(Update::Closed);
        }
        rig.refresh(event).await.unwrap();
        rig.attempt(A).await;
        assert_eq!(peer.count(ACK), 0);
        assert_eq!(rig.store.mail_refusal(A), LIMITED);
    }
}
