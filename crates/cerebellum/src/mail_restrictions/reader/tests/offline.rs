use super::{
    confirmations::reached,
    list_mark::{mark_file, marked_rig, marked_rig_at, membership, MEMBER},
    startup::seed_read,
    *,
};
use crate::{
    ability_grants::{mail_limit::ReleaseStep, turn_on::AbilityVersion, InvocationGuard},
    fleet_permissions::tests::Desk,
};
use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin},
    tokens::Token,
};

pub(super) fn offline(position: u64, rows: &[(&str, u64, bool)]) -> Value {
    let mut list = inventory(position, rows);
    list["sync_state"] = json!("offline");
    list
}

pub(super) fn live_reply(peer: &Peer, owner: &str, reply: Reply) {
    peer.0
        .lock()
        .unwrap()
        .access
        .insert(owner.to_owned(), reply);
}

async fn after_current(desk: &Desk, peer: &Peer) -> Rig {
    membership(desk, Some(MEMBER)).await;
    let home = Arc::new(ScratchDir::new("ordinary-mail"));
    seed_read(home.path(), A, "hardware");
    peer.inventory(inventory(1, &[]));
    let rig = marked_rig_at(desk, home, peer.clone(), true, None);
    reached(|| mark_file(&rig).exists()).await;
    rig
}

async fn guard(rig: &Rig) -> Result<Arc<InvocationGuard>, GuardRefusal> {
    let cutoff = cutoff();
    let mail = rig.store.admit_mail(A, cutoff).await?;
    let version =
        AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Mail)).unwrap());
    let grant = rig.store.snapshot(A, &version.ability).unwrap();
    InvocationGuard::bind_call(
        &rig.store,
        &grant.row.unwrap(),
        grant.stamp,
        version,
        Some(cutoff),
        None,
        Some(mail),
    )
    .await
}

async fn emit_read(guard: &Arc<InvocationGuard>, events: &mut usize) -> Result<(), GuardRefusal> {
    let _reservation = guard.reserve_read(None).await?;
    *events += 1;
    Ok(())
}

async fn release(rig: &Rig, guard: &Arc<InvocationGuard>) -> Result<&'static str, GuardRefusal> {
    let call = guard.mail_call().unwrap().recorded();
    let end = cutoff();
    let answer = rig.store.mail_release_answer(&call, end, true).await?;
    match rig
        .store
        .try_recorded_mail_release(&call, &answer, None, end, true, || "mail data")?
    {
        ReleaseStep::Sent(data) => Ok(data),
        _ => panic!("a quiet release must use the current answer"),
    }
}

#[tokio::test(start_paused = true)]
async fn w1_marked_read_works_with_open_and_closed_watch_without_waiting_for_live() {
    for closed in [false, true] {
        let desk = Desk::new();
        let peer = Peer::default();
        let rig = after_current(&desk, &peer).await;
        peer.inventory(offline(2, &[]));
        live_reply(&peer, A, Reply::Silent);
        if closed {
            rig.lease.update(Update::Closed);
        }
        let began = Instant::now();
        let mut events = 0;
        let guard = guard(&rig).await.unwrap();
        emit_read(&guard, &mut events).await.unwrap();
        assert_eq!(release(&rig, &guard).await, Ok("mail data"));
        assert_eq!(events, 1);
        assert!(began.elapsed() < Duration::from_secs(1));
        if closed {
            assert_eq!(peer.count(ACCESS), 0);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn w2_unmarked_and_unsettled_residence_are_unknown_and_dispatch_nothing() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    for residence in ["moving", "unknown", "here"] {
        peer.inventory(inventory(2, &[]));
        peer.access(A, access(2, 0, false, residence, 1));
        rig.refresh(Update::MarkerChanged).await.unwrap();
        assert_eq!(rig.result(A).await.is_ok(), residence == "here");

        peer.inventory(offline(2, &[]));
        live_reply(&peer, A, Reply::HubNotReady);
        let began = Instant::now();
        let result = guard(&rig).await;
        if residence == "here" {
            assert!(result.is_ok());
        } else {
            assert_eq!(result.err(), Some(UNKNOWN));
        }
        assert!(began.elapsed() < Duration::from_millis(400));
    }

    std::fs::remove_file(mark_file(&rig)).unwrap();
    let mut events = 0;
    let result = match guard(&rig).await {
        Ok(guard) => emit_read(&guard, &mut events).await,
        Err(reason) => Err(reason),
    };
    assert_eq!(result, Err(UNKNOWN));
    assert_eq!(UNKNOWN.code(), "ability_mail_limit_unknown");
    assert_eq!(events, 0);
}

#[tokio::test]
async fn w2_another_live_error_asks_for_the_list_but_cannot_replace_it() {
    for offline_available in [true, false] {
        let desk = Desk::new();
        let peer = Peer::default();
        let rig = after_current(&desk, &peer).await;
        live_reply(&peer, A, Reply::Refused); // unknown_method rather than hub_not_ready
        peer.0.lock().unwrap().default_inventory = Some(if offline_available {
            Reply::Body(offline(2, &[]))
        } else {
            Reply::Lost
        });
        let answer = rig.result(A).await;
        if offline_available {
            assert!(answer.is_ok());
        } else {
            assert_eq!(answer.err(), Some(UNKNOWN));
        }
        assert_eq!(peer.count(RESTRICTIONS), 2);
    }
}

#[tokio::test]
async fn w3_wrong_damaged_newer_or_unverifiable_mark_is_unknown() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    let path = mark_file(&rig);
    let original = std::fs::read(&path).unwrap();
    peer.inventory(offline(2, &[]));
    live_reply(&peer, A, Reply::HubNotReady);
    for (field, value) in [
        ("machine", json!("different computer")),
        ("group", json!("different group")),
        ("membership", json!("different membership")),
        ("version", json!(2)),
    ] {
        let mut mark: Value = serde_json::from_slice(&original).unwrap();
        mark[field] = value;
        std::fs::write(&path, serde_json::to_vec(&mark).unwrap()).unwrap();
        assert_eq!(rig.result(A).await.err(), Some(UNKNOWN), "{field}");
    }
    std::fs::write(&path, b"{").unwrap();
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    std::fs::write(&path, original).unwrap();
    let home = rig.home.clone();
    drop(rig);
    let book_not_known = Desk::new();
    let restarted = marked_rig_at(&book_not_known, home, peer, true, None);
    assert_eq!(restarted.result(A).await.err(), Some(UNKNOWN));
}

#[tokio::test]
async fn w4_local_and_offline_limits_hold_and_offline_true_survives_restart() {
    for local in [false, true] {
        let desk = Desk::new();
        let peer = Peer::default();
        let rig = after_current(&desk, &peer).await;
        let jobs = rig.background();
        if local {
            peer.inventory(inventory(2, &[(A, 1, true)]));
            rig.refresh(Update::MarkerChanged).await.unwrap();
            reached(|| rig.files().join("limits.json").exists()).await;
        }
        let rows: &[(&str, u64, bool)] = if local { &[] } else { &[(A, 1, true)] };
        peer.inventory(offline(3, rows));
        live_reply(&peer, A, Reply::HubNotReady);
        assert_eq!(rig.result(A).await.err(), Some(LIMITED));
        reached(|| rig.files().join("limits.json").exists()).await;
        assert_eq!(
            rig.saved()["decisions"],
            json!([{"agent_id":A,"restriction_revision":"1","restricted":true}])
        );
        let home = rig.home.clone();
        drop(jobs);
        drop(rig);
        peer.inventory(offline(4, &[]));
        let restarted = marked_rig_at(&desk, home, peer, true, None);
        assert_eq!(restarted.result(A).await.err(), Some(LIMITED));
    }
}

#[tokio::test]
async fn w5_damaged_record_and_newer_floor_remain_hard_refusals() {
    for (name, contents) in [
        ("limits.json", b"{".as_slice()),
        (
            "format-floor.json",
            br#"{"version":1,"floors":{"mail-restriction":2}}"#.as_slice(),
        ),
    ] {
        let desk = Desk::new();
        let peer = Peer::default();
        let rig = after_current(&desk, &peer).await;
        peer.inventory(inventory(2, &[(B, 1, true)]));
        rig.refresh(Update::MarkerChanged).await.unwrap();
        rig.persist();
        std::fs::write(rig.files().join(name), contents).unwrap();
        peer.inventory(offline(3, &[]));
        live_reply(&peer, A, Reply::HubNotReady);
        assert_eq!(rig.result(A).await.err(), Some(HARD), "{name}");
    }
}

#[tokio::test]
async fn w6_only_a_complete_offline_list_can_authorize_mail() {
    let desk = Desk::new();
    membership(&desk, Some(MEMBER)).await;
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    let rig = marked_rig(&desk, peer.clone(), true, Some(1));
    reached(|| mark_file(&rig).exists()).await;
    rig.lease.update(Update::Closed);
    let mut stale = offline(2, &[]);
    stale["sync_state"] = json!("stale");
    peer.0.lock().unwrap().default_inventory = Some(Reply::Body(offline(2, &[])));
    for reply in [Reply::Body(stale), Reply::Lost, Reply::HubNotReady] {
        peer.0
            .lock()
            .unwrap()
            .inventory
            .push_back((json!({"limit":1}), reply));
        assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    }
    let mut first = offline(2, &[(A, 1, true)]);
    first["next_cursor"] = json!("more");
    for final_page in [
        Reply::Body(offline(3, &[])),
        Reply::Lost,
        Reply::Body(inventory(2, &[])),
    ] {
        peer.0.lock().unwrap().inventory.extend([
            (json!({"limit":1}), Reply::Body(first.clone())),
            (json!({"limit":1,"cursor":"more"}), final_page),
        ]);
        assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
        assert!(
            !rig.files().exists(),
            "rows of a partial list count for nothing"
        );
    }
}

#[tokio::test]
async fn w7_returned_hub_with_a_limit_stops_both_the_next_step_and_the_reply() {
    for closed in [false, true] {
        for at_reply in [false, true] {
            let desk = Desk::new();
            let peer = Peer::default();
            let rig = after_current(&desk, &peer).await;
            peer.inventory(offline(2, &[]));
            live_reply(&peer, A, Reply::HubNotReady);
            if closed {
                rig.lease.update(Update::Closed);
            }
            let guard = guard(&rig).await.unwrap();
            let mut events = 0;
            emit_read(&guard, &mut events).await.unwrap();
            peer.inventory(inventory(3, &[(A, 1, true)]));
            peer.access(A, access(3, 1, true, "here", 0));
            rig.lease.update(if closed {
                Update::Opened
            } else {
                Update::MarkerChanged
            });
            if at_reply {
                assert_eq!(release(&rig, &guard).await, Err(LIMITED));
            } else {
                assert_eq!(emit_read(&guard, &mut events).await, Err(LIMITED));
                assert_eq!(release(&rig, &guard).await, Err(LIMITED));
            }
            assert_eq!(events, 1);
        }
    }
}

#[tokio::test]
async fn w8_returned_hub_without_a_limit_keeps_the_call_and_releases_with_a_pair() {
    for closed in [false, true] {
        for at_reply in [false, true] {
            let desk = Desk::new();
            let peer = Peer::default();
            let rig = after_current(&desk, &peer).await;
            peer.inventory(offline(2, &[]));
            live_reply(&peer, A, Reply::HubNotReady);
            if closed {
                rig.lease.update(Update::Closed);
            }
            let guard = guard(&rig).await.unwrap();
            let mut events = 0;
            emit_read(&guard, &mut events).await.unwrap();
            let access_count = peer.count(ACCESS);
            peer.inventory(inventory(3, &[]));
            peer.access(A, access(3, 0, false, "here", 0));
            if closed {
                rig.lease.update(Update::Opened);
            }
            if !at_reply {
                emit_read(&guard, &mut events).await.unwrap();
                assert_eq!(peer.count(ACCESS) - access_count, usize::from(closed));
            }
            assert_eq!(release(&rig, &guard).await, Ok("mail data"));
            assert_eq!(
                peer.count(ACCESS) - access_count,
                1 + usize::from(closed && !at_reply)
            );
        }
    }
}

#[tokio::test]
async fn w9_offline_list_never_authorizes_assigned_mail_notices_confirmations_or_lifts() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    peer.inventory(offline(2, &[(A, 1, true)]));
    live_reply(&peer, A, Reply::HubNotReady);
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    rig.persist();

    let mut assignment = access(2, 1, true, "here", 0);
    assignment["assignments"] =
        json!([super::assigned::row(A, "00000000000000000000000000000004")]);
    peer.access(A, assignment);
    assert!(
        rig.store.assigned_mail(A, cutoff()).await.is_err(),
        "listing or opening assigned mail requires a current list"
    );
    assert!(
        rig.reader.assignment_index(cutoff()).await.is_none(),
        "no notice route"
    );
    let stamp = *rig.reader.lease.borrow();
    let list = rig.reader.inventory.borrow().inventory.clone().unwrap();
    assert!(list.offline());
    let live = rig.reader.live(stamp, A, cutoff()).await.unwrap();
    let (proof, _) = rig.store.mail_file_proof(A).unwrap();
    assert!(rig
        .store
        .verify_assigned_mail(A, (stamp, &list, &live), proof, cutoff())
        .is_err());
    assert!(!rig.store.mail_confirmation_ready(A, (stamp, &list, &live)));
    assert!(matches!(
        rig.reader.confirm_owner(stamp, A, cutoff()).await,
        confirmation::Outcome::Retry
    ));
    assert_eq!(peer.count(ACK), 0);

    peer.inventory(offline(3, &[(A, 2, false)]));
    peer.access(A, access(3, 2, false, "here", 0));
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
    let list = rig.reader.inventory.borrow().inventory.clone().unwrap();
    let live = rig.reader.live(stamp, A, cutoff()).await.unwrap();
    assert!(!rig
        .store
        .prepare_mail_lift(A, (stamp, &list, &live), cutoff()));
    rig.persist();
    assert_eq!(
        rig.saved()["decisions"],
        json!([{"agent_id":A,"restriction_revision":"1","restricted":true}])
    );
    assert_eq!(peer.count(ACK), 0);
}

#[tokio::test]
async fn w10_rejoining_the_same_group_does_not_inherit_the_previous_mark() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    let first = std::fs::read(mark_file(&rig)).unwrap();
    peer.inventory(offline(2, &[]));
    live_reply(&peer, A, Reply::HubNotReady);
    membership(&desk, None).await;
    membership(&desk, Some("00000000000000000000000000000002")).await;
    assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
    assert_eq!(std::fs::read(mark_file(&rig)).unwrap(), first);
}

#[tokio::test(start_paused = true)]
async fn w13_restarting_with_the_hub_away_uses_the_durable_mark() {
    for open in [true, false] {
        let desk = Desk::new();
        let peer = Peer::default();
        let rig = after_current(&desk, &peer).await;
        let home = rig.home.clone();
        drop(rig);
        let restarted_book = Desk::new();
        membership(&restarted_book, Some(MEMBER)).await;
        peer.inventory(offline(2, &[]));
        live_reply(&peer, A, Reply::Silent);
        let restarted = marked_rig_at(&restarted_book, home, peer, open, None);
        let began = Instant::now();
        let guard = guard(&restarted).await.unwrap();
        let mut events = 0;
        emit_read(&guard, &mut events).await.unwrap();
        assert_eq!(events, 1);
        assert_eq!(release(&restarted, &guard).await, Ok("mail data"));
        assert!(began.elapsed() < Duration::from_secs(1));
    }
}

#[tokio::test]
async fn w14_two_waiters_share_one_offline_list_but_the_next_call_reads_its_own() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    let baseline = peer.count(RESTRICTIONS);
    let release_list = Arc::new(Notify::new());
    peer.0.lock().unwrap().inventory.push_back((
        json!({}),
        Reply::Held(release_list.clone(), offline(2, &[])),
    ));
    peer.inventory(offline(2, &[]));
    live_reply(&peer, A, Reply::HubNotReady);
    live_reply(&peer, B, Reply::HubNotReady);
    let release = async {
        reached(|| peer.count(ACCESS) == 2 && peer.count(RESTRICTIONS) == baseline + 1).await;
        release_list.notify_one();
    };
    let (a, b, ()) = tokio::join!(rig.result(A), rig.result(B), release);
    assert!(a.is_ok() && b.is_ok());
    assert_eq!(peer.count(RESTRICTIONS), baseline + 1);
    assert!(rig.result(C).await.is_ok());
    assert_eq!(peer.count(RESTRICTIONS), baseline + 2);
}

#[tokio::test]
async fn w15_hard_close_ends_an_offline_call_but_not_the_next_one() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    peer.inventory(offline(2, &[]));
    live_reply(&peer, A, Reply::HubNotReady);
    let old = guard(&rig).await.unwrap();
    let mut events = 0;
    emit_read(&old, &mut events).await.unwrap();
    rig.lease.update(Update::Closed);
    assert_eq!(emit_read(&old, &mut events).await, Err(UNKNOWN));
    assert_eq!(release(&rig, &old).await, Err(UNKNOWN));
    assert_eq!(events, 1);
    let next = guard(&rig).await.unwrap();
    emit_read(&next, &mut events).await.unwrap();
    assert_eq!(release(&rig, &next).await, Ok("mail data"));
    assert_eq!(events, 2);
}

#[tokio::test(start_paused = true)]
async fn w19_a_700ms_live_answer_still_uses_a_current_pair_with_one_extra_list() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    std::fs::remove_file(mark_file(&rig)).unwrap();
    let baseline = peer.count(RESTRICTIONS);
    let live = Arc::new(Notify::new());
    live_reply(
        &peer,
        A,
        Reply::Held(live.clone(), access(1, 0, false, "here", 0)),
    );
    let wait = async {
        reached(|| peer.count(ACCESS) == 1).await;
        sleep(Duration::from_millis(700)).await;
        live.notify_one();
    };
    let (answer, ()) = tokio::join!(
        async {
            let began = Instant::now();
            let answer = rig.result(A).await;
            assert!(began.elapsed() >= Duration::from_millis(700));
            answer
        },
        wait
    );
    assert!(answer.is_ok(), "a current pair needs no offline mark");
    assert_eq!(peer.count(RESTRICTIONS), baseline + 1);
    assert_eq!(peer.count(ACCESS), 1);
}

#[tokio::test]
async fn offline_list_leaves_an_in_flight_live_true_able_to_take_effect() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    let _jobs = rig.background();
    peer.inventory(offline(2, &[]));
    let live = Arc::new(Notify::new());
    live_reply(
        &peer,
        A,
        Reply::Held(live.clone(), access(2, 1, true, "here", 0)),
    );
    let original = guard(&rig).await.unwrap();
    live.notify_one();
    reached(|| rig.store.mail_refusal(A) == LIMITED).await;
    let mut events = 0;
    assert_eq!(emit_read(&original, &mut events).await, Err(LIMITED));
    assert_eq!(events, 0);
    reached(|| rig.files().join("limits.json").exists()).await;
}

#[tokio::test]
async fn ready_live_access_cannot_be_substituted_by_an_offline_list() {
    let desk = Desk::new();
    let peer = Peer::default();
    let rig = after_current(&desk, &peer).await;
    let home = rig.home.clone();
    drop(rig);
    let list = Arc::new(Notify::new());
    peer.0.lock().unwrap().default_inventory = Some(Reply::Held(list.clone(), offline(2, &[])));
    peer.access(A, access(2, 0, false, "here", 0));
    let restarted = marked_rig_at(&desk, home, peer, true, None);
    let make_list_ready = async {
        reached(|| restarted.reader.live_completed.load(Ordering::Relaxed) == 1).await;
        list.notify_one();
    };
    let (answer, ()) = tokio::join!(restarted.result(A), make_list_ready);
    assert_eq!(answer.err(), Some(UNKNOWN));
}

#[tokio::test(start_paused = true)]
async fn w20_quiet_watch_retries_offline_lists_without_a_mail_call() {
    use crate::mail_address::source::index::Lookup;

    const ASSIGNMENT: &str = "00000000000000000000000000000004";
    for replaced_current in [false, true] {
        let desk = Desk::new();
        let peer = Peer::default();
        let rig = if replaced_current {
            let rig = after_current(&desk, &peer).await;
            peer.inventory(offline(2, &[(A, 1, true)]));
            live_reply(&peer, B, Reply::HubNotReady);
            assert!(rig.result(B).await.is_ok());
            std::fs::remove_file(mark_file(&rig)).unwrap();
            rig
        } else {
            membership(&desk, Some(MEMBER)).await;
            peer.inventory(offline(2, &[(A, 1, true)]));
            marked_rig(&desk, peer.clone(), true, None)
        };
        reached(|| {
            rig.reader
                .inventory
                .borrow()
                .inventory
                .as_ref()
                .is_some_and(|list| list.offline())
        })
        .await;
        assert!(rig.reader.assignment_index(cutoff()).await.is_none());
        assert!(!mark_file(&rig).exists());
        let _jobs = rig.background();

        let mut active = access(3, 1, true, "here", 0);
        active["assignments"] = json!([super::assigned::row(A, ASSIGNMENT)]);
        peer.access(A, active);
        peer.0.lock().unwrap().ack.insert(
            A.into(),
            Reply::Body(json!({
                "acked": true, "restriction_revision": "1"
            })),
        );
        peer.inventory(inventory(3, &[(A, 1, true)]));
        let before = peer.count(RESTRICTIONS);
        sleep(RETRY_DELAY - Duration::from_secs(1)).await;
        assert_eq!(peer.count(RESTRICTIONS), before);
        assert_eq!(peer.count(ACK), 0);
        assert!(!mark_file(&rig).exists());

        reached(|| rig.store.mail_ack_confirmed_for_test(A, 1)).await;
        reached(|| mark_file(&rig).exists()).await;
        assert_eq!(peer.count(RESTRICTIONS), before + 1);
        assert_eq!(peer.count(ACK), 1);
        let index = rig.reader.assignment_index(cutoff()).await.unwrap();
        assert!(index.complete());
        assert_eq!(index.lookup(ASSIGNMENT), Lookup::Owner(A));
    }
}
