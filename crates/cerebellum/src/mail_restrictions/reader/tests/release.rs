use super::*;
use crate::{ability::IncomingMail, test_support::HANG_GUARD};

const OWNER: &str = IncomingMail::OWNER;
const KEY: &str = "synthetic-notice";

fn release_rig(peer: &Peer, residence: u64) -> (Rig, Arc<IncomingMail>) {
    let home = Arc::new(ScratchDir::new("incoming-mail-release"));
    IncomingMail::save_existing(&AbilityGrants::at_data_home(
        home.path(),
        Some("synthetic-hardware".into()),
    ));
    peer.inventory(inventory(1, &[]));
    peer.access(OWNER, access(1, 0, false, "here", residence));
    let rig = Rig::at_home(home, peer.clone(), true, Some(ID), None, true);
    let incoming = Arc::new(IncomingMail::new(rig.store.clone()));
    (rig, incoming)
}

async fn notice(incoming: &IncomingMail, key: &str) -> Value {
    incoming
        .keyed_notice(key, Instant::now() + HANG_GUARD)
        .await
}

async fn wait_for_access(peer: &Peer, previous: usize) {
    timeout_at(Instant::now() + HANG_GUARD, async {
        while peer.count(ACCESS) == previous {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn mail_release_c10_a_silent_replay_uses_its_own_cutoff() {
    let peer = Peer::default();
    let (rig, incoming) = release_rig(&peer, 0);
    let first = notice(&incoming, KEY).await;
    assert!(first["cursor"].is_string(), "{first}");
    let questions = incoming.source.questions();
    let before = peer.count(ACCESS);
    let routes_closed = peer.0.lock().unwrap().dropped_routes;
    peer.0
        .lock()
        .unwrap()
        .access
        .insert(OWNER.into(), Reply::Silent);
    let started = Instant::now();
    let deadline = started + Duration::from_secs(2);
    let cutoff = crate::ability_grants::mail_limit::hold_cutoff(started, Some(deadline));
    let replay = tokio::spawn({
        let incoming = incoming.clone();
        async move { incoming.keyed_notice(KEY, deadline).await }
    });
    wait_for_access(&peer, before).await;
    // Neither refreshing inventory nor a silent access reply moves the cutoff.
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert!(!replay.is_finished());
    let reply = timeout_at(deadline, replay).await.unwrap().unwrap();
    assert_eq!(reply, json!({"outcome": UNKNOWN.code(), "retryable": true}));
    assert!(Instant::now() >= cutoff);
    assert!(peer.0.lock().unwrap().dropped_routes > routes_closed);
    assert_eq!(incoming.source.questions(), questions);
    peer.access(OWNER, access(1, 0, false, "here", 0));
    assert_eq!(notice(&incoming, KEY).await, reply);
    assert!(notice(&incoming, "new-after-silence").await["cursor"].is_string());
}

#[tokio::test]
async fn mail_release_o6_late_lower_residence_ends_the_old_reply_but_not_new_calls() {
    let peer = Peer::default();
    let (rig, incoming) = release_rig(&peer, 2);
    assert!(notice(&incoming, KEY).await["cursor"].is_string());
    let (answered, resume) = incoming.pause_release_after_answer();
    let replay = tokio::spawn({
        let incoming = incoming.clone();
        async move { notice(&incoming, KEY).await }
    });
    let old = timeout_at(cutoff(), answered).await.unwrap().unwrap();
    assert_eq!(old.flights_for_test(), 1);
    peer.access(OWNER, access(1, 0, false, "here", 0));
    assert_eq!(rig.result(OWNER).await.err(), Some(UNKNOWN));
    resume.send(()).unwrap();
    let refused = timeout_at(cutoff(), replay).await.unwrap().unwrap();
    assert_eq!(
        refused,
        json!({"outcome": UNKNOWN.code(), "retryable": true})
    );
    for (revision, key) in [(2, "here-again"), (3, "higher-here")] {
        peer.access(OWNER, access(1, 0, false, "here", revision));
        assert!(notice(&incoming, key).await["cursor"].is_string());
        assert_eq!(notice(&incoming, KEY).await, refused);
    }
    assert_eq!(old.flights_for_test(), 0);
}

#[tokio::test]
async fn mail_release_k7_a_saved_true_waits_for_the_paused_replay_before_confirmation() {
    let peer = Peer::default();
    let (rig, incoming) = release_rig(&peer, 0);
    let writer = tokio::spawn({
        let reader = rig.reader.clone();
        async move { reader.drive_writer().await }
    });
    assert!(notice(&incoming, KEY).await["cursor"].is_string());
    let (answered, resume) = incoming.pause_release_after_answer();
    let replay = tokio::spawn({
        let incoming = incoming.clone();
        async move { notice(&incoming, KEY).await }
    });
    let old = timeout_at(cutoff(), answered).await.unwrap().unwrap();
    assert_eq!(old.flights_for_test(), 1);
    let questions = incoming.source.questions();
    peer.inventory(inventory(2, &[(OWNER, 1, true)]));
    peer.access(OWNER, access(2, 1, true, "here", 0));
    peer.0.lock().unwrap().ack.insert(
        OWNER.into(),
        Reply::Body(json!({"acked": true, "restriction_revision": "1"})),
    );
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert_eq!(rig.result(OWNER).await.err(), Some(LIMITED));
    timeout_at(cutoff(), async {
        while !rig.files().join("limits.json").is_file() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let stamp = *rig.reader.lease.borrow();
    rig.reader.confirm_owner(stamp, OWNER, cutoff()).await;
    assert_eq!(
        rig.saved()["decisions"],
        json!([{"agent_id": OWNER, "restriction_revision": "1", "restricted": true}])
    );
    assert_eq!(peer.count(ACK), 0);
    let limited = json!({"outcome": LIMITED.code()});
    // The generation is retired. A concurrent repeat chooses safe without
    // adding to the draining count or fetching a reading.
    assert_eq!(notice(&incoming, KEY).await, limited);
    assert_eq!(old.flights_for_test(), 1);
    resume.send(()).unwrap();
    assert_eq!(
        timeout_at(cutoff(), replay).await.unwrap().unwrap(),
        limited
    );
    assert_eq!(old.flights_for_test(), 0);
    rig.reader.confirm_owner(stamp, OWNER, cutoff()).await;
    assert_eq!(peer.count(ACK), 1);
    assert_eq!(notice(&incoming, KEY).await, limited);
    assert_eq!(old.flights_for_test(), 0);
    assert_eq!(incoming.source.questions(), questions);
    writer.abort();
}
