use super::*;
use crate::{
    ability::IncomingMail,
    mail_address::{fake::Question, State},
    test_support::HANG_GUARD,
};

const OWNER: &str = IncomingMail::OWNER;
const HARDWARE: &str = "synthetic-hardware";

fn rig_with_saved_address(peer: Peer, hardware: bool, identity: Option<&str>) -> Rig {
    let home = Arc::new(ScratchDir::new("incoming-mail-address"));
    // The address was saved before the live reader opened. Drop the fixture
    // store before opening a fresh owner of the same files.
    IncomingMail::save_existing(&AbilityGrants::at_data_home(
        home.path(),
        hardware.then(|| HARDWARE.into()),
    ));
    Rig::at_home(home, peer, hardware, identity, None, true)
}

fn expected(reason: GuardRefusal) -> Value {
    if reason == UNKNOWN {
        json!({"outcome": reason.code(), "retryable": true})
    } else {
        json!({"outcome": reason.code()})
    }
}

#[tokio::test]
async fn b1_u2_incoming_mail_refuses_the_saved_limit_even_without_hardware() {
    let peer = Peer::default();
    // The true is only in the fresh access answer. A call that skips that
    // answer cannot give the limited outcome from its starting state.
    peer.inventory(inventory(1, &[]));
    peer.access(OWNER, access(1, 1, true, "here", 0));
    let rig = rig_with_saved_address(peer.clone(), false, Some(ID));
    let call = IncomingMail::new(rig.store.clone());
    assert_eq!(call.list().await, expected(LIMITED));
    assert!(call.source.questions().is_empty());
    assert_eq!(call.card_requests(), 0);
    rig.persist();
    peer.inventory(inventory(1, &[(OWNER, 1, true)]));
    peer.0.lock().unwrap().ack.insert(
        OWNER.into(),
        Reply::Body(json!({
            "acked": true, "restriction_revision": "1",
        })),
    );
    rig.refresh(Update::MarkerChanged).await.unwrap();
    let stamp = *rig.reader.lease.borrow();
    rig.reader.confirm_owner(stamp, OWNER, cutoff()).await;
    rig.reader.confirm_owner(stamp, OWNER, cutoff()).await;
    assert_eq!(peer.count(ACK), 1);
    let path = rig.home.clone();
    drop(call);
    drop(rig);
    let restarted = Arc::new(AbilityGrants::at_data_home(path.path(), None));
    let call = IncomingMail::new(restarted);
    assert_eq!(call.list().await, expected(LIMITED));
    assert!(call.source.questions().is_empty());
}

#[tokio::test(start_paused = true)]
async fn o2_a_silent_authority_read_uses_the_call_cutoff_not_the_registry_budget() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.0
        .lock()
        .unwrap()
        .access
        .insert(OWNER.into(), Reply::Silent);
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    assert!(rig.snapshot().await.is_some());
    let started = Instant::now();
    let end = started + Duration::from_secs(1);
    let cutoff = crate::ability_grants::mail_limit::hold_cutoff(started, Some(end));
    let task = tokio::spawn({
        let store = rig.store.clone();
        async move { store.admit_mail(OWNER, cutoff).await }
    });
    let hangs = std::time::Instant::now() + HANG_GUARD;
    while peer.count(ACCESS) == 0 {
        assert!(
            std::time::Instant::now() < hangs,
            "the request never reached the peer"
        );
        tokio::task::yield_now().await;
    }
    assert!(!task.is_finished());
    assert_eq!(task.await.unwrap().err(), Some(UNKNOWN));
    assert_eq!(Instant::now() - started, Duration::from_millis(500));
    assert_eq!(peer.count(ACCESS), 1);
}

#[tokio::test]
async fn u1_b3_incoming_entries_refuse_uncertain_mail_but_not_calendar() {
    for (hardware, id, residence, reason) in [
        (true, Some(ID), "moving", UNKNOWN),
        (true, Some(ID), "unknown", UNKNOWN),
        (true, Some(ID), "elsewhere", HARD),
        (false, Some(ID), "here", UNKNOWN),
        (true, None, "here", HARD),
    ] {
        let peer = Peer::default();
        peer.inventory(inventory(0, &[]));
        peer.access(OWNER, access(0, 0, false, residence, 0));
        let rig = rig_with_saved_address(peer.clone(), hardware, id);
        let call = IncomingMail::new(rig.store.clone());
        assert_eq!(
            call.list().await,
            expected(reason),
            "{residence}, {hardware}, {id:?}"
        );
        assert!(call.source.questions().is_empty());
        assert_eq!(call.card_requests(), 0);
        let reads = peer.count(ACCESS);
        call.calendar_and_withdraw().await;
        assert_eq!(peer.count(ACCESS), reads);
    }
}

#[tokio::test]
async fn o2_o3_shared_marker_renews_a_read_without_restarting_it() {
    for update in [Update::MarkerChanged, Update::KeyDeleted, Update::Reset] {
        let peer = Peer::default();
        peer.inventory(inventory(1, &[]));
        peer.access(OWNER, access(1, 0, false, "here", 0));
        let rig = rig_with_saved_address(peer.clone(), true, Some(ID));
        let call = Arc::new(IncomingMail::new(rig.store.clone()));
        let held = call.source.hold_next(Question::State);
        let task = tokio::spawn({
            let call = call.clone();
            async move { call.list().await }
        });
        tokio::time::timeout(HANG_GUARD, held.started)
            .await
            .unwrap()
            .unwrap();
        peer.inventory(inventory(2, &[]));
        peer.access(OWNER, access(2, 0, false, "here", 0));
        assert!(rig.refresh(update).await.is_some());
        assert!(!task.is_finished());
        assert_eq!(call.source.questions(), [Question::State]);
        drop(held.release);
        let reply = tokio::time::timeout(HANG_GUARD, task)
            .await
            .unwrap()
            .unwrap();
        assert!(reply.get("result").is_some(), "{reply}");
        assert_eq!(
            call.source.questions(),
            [Question::State, Question::Page, Question::Details]
        );
        assert_eq!(
            peer.count(ACCESS),
            3,
            "admission, renewal and release each read authority"
        );
    }
}

#[tokio::test]
async fn o2_a_failed_refresh_refuses_the_held_call_without_another_question() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.access(OWNER, access(1, 0, false, "here", 0));
    let rig = rig_with_saved_address(peer.clone(), true, Some(ID));
    let call = Arc::new(IncomingMail::new(rig.store.clone()));
    let held = call.source.hold_next(Question::State);
    let task = tokio::spawn({
        let call = call.clone();
        async move { call.list().await }
    });
    tokio::time::timeout(HANG_GUARD, held.started)
        .await
        .unwrap()
        .unwrap();
    peer.0.lock().unwrap().default_inventory = Some(Reply::Refused);
    assert!(rig.refresh(Update::MarkerChanged).await.is_none());
    assert_eq!(
        tokio::time::timeout(HANG_GUARD, task)
            .await
            .unwrap()
            .unwrap(),
        expected(UNKNOWN)
    );
    drop(held.release);
    assert_eq!(call.source.questions(), [Question::State]);
}

#[tokio::test]
async fn o3_a_position_refresh_without_a_marker_keeps_existing_work_live() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.access(OWNER, access(1, 0, false, "here", 0));
    let rig = rig_with_saved_address(peer.clone(), true, Some(ID));
    let call = Arc::new(IncomingMail::new(rig.store.clone()));
    let held = call.source.hold_next(Question::State);
    let task = tokio::spawn({
        let call = call.clone();
        async move { call.list().await }
    });
    tokio::time::timeout(HANG_GUARD, held.started)
        .await
        .unwrap()
        .unwrap();
    peer.inventory(inventory(2, &[]));
    peer.access(OWNER, access(2, 0, false, "here", 0));
    assert!(rig.result(OWNER).await.is_ok());
    assert_eq!(peer.count(RESTRICTIONS), 2);
    assert_eq!(peer.count(ACCESS), 3);
    drop(held.release);
    let reply = tokio::time::timeout(HANG_GUARD, task)
        .await
        .unwrap()
        .unwrap();
    assert!(reply.get("result").is_some(), "{reply}");
    assert!(call.source.questions().contains(&Question::Details));
    assert_eq!(
        peer.count(ACCESS),
        4,
        "release uses a live answer even without a new marker"
    );
}

#[tokio::test]
async fn o9_a_running_question_holds_confirmation_after_the_reply_is_refused() {
    for (revision, restricted, reason) in [(1, true, LIMITED), (2, false, UNKNOWN)] {
        let peer = Peer::default();
        peer.inventory(inventory(1, &[]));
        peer.access(OWNER, access(1, 0, false, "here", 0));
        peer.0.lock().unwrap().ack.insert(
            OWNER.into(),
            Reply::Body(json!({
                "acked": true, "restriction_revision": revision.to_string(),
            })),
        );
        let rig = rig_with_saved_address(peer.clone(), true, Some(ID));
        let call = Arc::new(IncomingMail::new(rig.store.clone()));
        let held = call.source.hold_next(Question::State);
        let task = tokio::spawn({
            let call = call.clone();
            async move { call.list().await }
        });
        tokio::time::timeout(HANG_GUARD, held.started)
            .await
            .unwrap()
            .unwrap();
        peer.inventory(inventory(2, &[(OWNER, revision, restricted)]));
        peer.access(OWNER, access(2, revision, restricted, "here", 0));
        assert!(rig.refresh(Update::MarkerChanged).await.is_some());
        assert_eq!(
            tokio::time::timeout(HANG_GUARD, task)
                .await
                .unwrap()
                .unwrap(),
            expected(reason)
        );
        assert_eq!(call.source.questions(), [Question::State]);

        let stamp = *rig.reader.lease.borrow();
        let writer = tokio::spawn({
            let reader = rig.reader.clone();
            async move { reader.drive_writer().await }
        });
        rig.reader.confirm_owner(stamp, OWNER, cutoff()).await;
        assert_eq!(peer.count(ACK), 0);
        drop(held.release);
        tokio::time::timeout(HANG_GUARD, async {
            while peer.count(ACK) == 0 {
                rig.reader.confirm_owner(stamp, OWNER, cutoff()).await;
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(peer.count(ACK), 1);
        assert_eq!(call.source.questions(), [Question::State]);
        writer.abort();
    }
}

#[tokio::test]
async fn o9_permission_wait_ends_without_another_source_question() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.access(OWNER, access(1, 0, false, "here", 0));
    let rig = rig_with_saved_address(peer.clone(), true, Some(ID));
    let call = Arc::new(IncomingMail::new(rig.store.clone()));
    call.source.set_state(State::NotAskedYet);
    let task = tokio::spawn({
        let call = call.clone();
        async move { call.list().await }
    });
    call.permission.wait_for_question(1).await;
    peer.inventory(inventory(2, &[(OWNER, 1, true)]));
    peer.access(OWNER, access(2, 1, true, "here", 0));
    assert!(rig.refresh(Update::MarkerChanged).await.is_some());
    assert_eq!(
        tokio::time::timeout(HANG_GUARD, task)
            .await
            .unwrap()
            .unwrap(),
        expected(LIMITED)
    );
    call.answer.send(State::Ready).unwrap();
    assert_eq!(call.source.questions(), [Question::State]);
    assert_eq!(call.card_requests(), 0);
}

#[tokio::test]
async fn u1_mail_address_new_sends_a_count_only_with_current_authority() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.access(OWNER, access(1, 0, false, "here", 0));
    let rig = rig_with_saved_address(peer.clone(), true, Some(ID));
    let call = IncomingMail::new(rig.store.clone());
    let reply = call.notice().await;
    assert_eq!(reply["count"], 0);
    assert!(reply["cursor"]
        .as_str()
        .is_some_and(|cursor| !cursor.is_empty()));
    assert_eq!(call.source.questions(), [Question::State, Question::Page]);
    peer.inventory(inventory(2, &[(OWNER, 1, true)]));
    peer.access(OWNER, access(2, 1, true, "here", 0));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert_eq!(call.notice().await, expected(LIMITED));
    assert_eq!(call.source.questions(), [Question::State, Question::Page]);
}

#[cfg(all(feature = "test-support", app_commands_reviewed))]
#[tokio::test]
async fn b4_reach_fields_block_a_limited_fonso_and_ask_for_one_with_a_registry_permit() {
    for (revision, restricted) in [(0, false), (1, true)] {
        let peer = Peer::default();
        let rows = [(OWNER, revision, restricted)];
        peer.inventory(inventory(1, if restricted { &rows } else { &[] }));
        peer.access(OWNER, access(1, revision, restricted, "here", 0));
        let rig = Rig::new(peer.clone(), true, Some(ID), None);
        let mut call = IncomingMail::new(rig.store.clone());
        if !restricted {
            call.refuse_cards(3);
        }
        let answers = call.package_calls().await;
        if restricted {
            assert_eq!(answers[..3], vec![expected(LIMITED); 3]);
            // The limit is said before anything about the call's input.
            assert_eq!(answers[3], expected(LIMITED));
        } else {
            // Nothing is turned on yet, so each of the three asks the person.
            assert_eq!(call.cards_filed(), 3);
            for answer in &answers[..3] {
                let outcome = answer["outcome"].as_str().unwrap();
                assert!(!GuardRefusal::is_mail_code(outcome), "{answer}");
            }
            assert_eq!(answers[3]["outcome"], "ability_input_invalid");
        }
        if restricted {
            assert_eq!(call.list().await, expected(LIMITED));
            let reads = peer.count(ACCESS);
            let choices = call.settings_choices().await;
            assert_eq!(
                choices["result"]["sections"][0]["key"], "address",
                "{choices}"
            );
            assert_eq!(peer.count(ACCESS), reads);
        }
        assert!(call.source.questions().is_empty());
        if restricted {
            assert_eq!(call.card_requests(), 0);
        }
        let reads = peer.count(ACCESS);
        call.calendar_and_withdraw().await;
        assert_eq!(peer.count(ACCESS), reads);
    }
}
