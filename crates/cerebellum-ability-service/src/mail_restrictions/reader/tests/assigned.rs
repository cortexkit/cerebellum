use super::*;
use crate::{
    ability_grants::mail_limit::{AssignedMail, AssignedRefusal},
    mail_address::source::index::Lookup,
};

const FIRST: &str = "00000000000000000000000000000004";
const UNKNOWN: AssignedRefusal = AssignedRefusal::Unknown { retryable: true };

pub(super) fn row(owner: &str, id: &str) -> Value {
    json!({
        "agent_id": owner, "assignment_id": id, "revision": "2", "address_id": "address-1",
        "address": "route@example.test", "rule": {"all_new": true}, "effective_ms": 1700,
        "history": [], "state": "active", "source": "apple_mail", "module_id": "cerebellum",
        "computer_id": ID
    })
}

fn with_rows(position: u64, limit: u64, residence: &str, counter: u64, rows: Vec<Value>) -> Value {
    let mut reply = access(position, limit, true, residence, counter);
    reply["assignments"] = json!(rows);
    reply
}

async fn assigned(rig: &Rig) -> Result<AssignedMail, AssignedRefusal> {
    rig.store.assigned_mail(A, cutoff()).await
}

async fn current(peer: &Peer, applied: bool, machine: Option<&str>) -> Rig {
    peer.inventory(inventory(1, &[(A, 1, true)]));
    peer.access(A, with_rows(1, 1, "here", 0, vec![row(A, FIRST)]));
    let rig = Rig::new(peer.clone(), true, machine, None);
    rig.snapshot().await.unwrap();
    if applied {
        rig.persist();
    }
    rig
}

#[cfg(not(mail_source_reviewed))]
pub(crate) async fn delivery_store() -> (Arc<AbilityGrants>, Arc<AssignedMail>, AssignedMail) {
    let rig = current(&Peer::default(), true, Some(ID)).await;
    let before = Arc::new(assigned(&rig).await.unwrap());
    let after = assigned(&rig).await.unwrap();
    (rig.store.clone(), before, after)
}

#[tokio::test]
async fn assignment_requires_agreement_disk_residence_watch_and_a_service_machine() {
    let peer = Peer::default();
    let rig = current(&peer, false, Some(ID)).await;
    assert_eq!(assigned(&rig).await.err(), Some(AssignedRefusal::Pending));
    rig.persist();
    assert!(assigned(&rig).await.is_ok());

    peer.access(A, with_rows(1, 2, "here", 0, vec![row(A, FIRST)]));
    assert_eq!(assigned(&rig).await.err(), Some(AssignedRefusal::Pending));
    peer.access(A, access(1, 0, false, "here", 0));
    assert_eq!(assigned(&rig).await.err(), Some(AssignedRefusal::Pending));

    let peer = Peer::default();
    let rig = current(&peer, true, Some(ID)).await;
    peer.access(A, with_rows(1, 1, "elsewhere", 1, vec![row(A, FIRST)]));
    assert_eq!(assigned(&rig).await.err(), Some(AssignedRefusal::Elsewhere));
    for (counter, residence) in [(2, "moving"), (3, "unknown")] {
        peer.access(A, with_rows(1, 1, residence, counter, vec![row(A, FIRST)]));
        assert_eq!(assigned(&rig).await.err(), Some(UNKNOWN));
    }
    rig.lease.update(Update::Closed);
    assert_eq!(assigned(&rig).await.err(), Some(UNKNOWN));

    let rig = current(&Peer::default(), true, None).await;
    assert_eq!(
        assigned(&rig).await.err(),
        Some(AssignedRefusal::Unknown { retryable: false })
    );
}

#[tokio::test]
async fn foreign_routes_and_inactive_revisions_do_not_authorize_an_assigned_read() {
    let peer = Peer::default();
    let rig = current(&peer, true, Some(ID)).await;
    for (field, value) in [
        ("source", "gmail"),
        ("module_id", "elsewhere"),
        ("computer_id", "02020202020202020202020202020202"),
    ] {
        let mut foreign = row(A, FIRST);
        foreign[field] = json!(value);
        peer.access(A, with_rows(1, 1, "here", 0, vec![foreign]));
        let mail = assigned(&rig).await.ok().unwrap();
        assert_eq!(mail.assignments().count(), 0);
        assert_eq!(
            mail.assignment(FIRST, 2).err(),
            Some(AssignedRefusal::NotCurrent)
        );
    }
    for (state, time) in [
        ("pending", None),
        ("pending", Some(json!(null))),
        ("pending", Some(json!(1_700))),
        ("future-state", None),
    ] {
        let mut pending = row(A, FIRST);
        pending["state"] = json!(state);
        if let Some(time) = time {
            pending["effective_ms"] = time;
        } else {
            pending.as_object_mut().unwrap().remove("effective_ms");
        }
        peer.access(A, with_rows(1, 1, "here", 0, vec![pending]));
        let mail = assigned(&rig).await.ok().unwrap();
        assert_eq!(
            mail.assignment(FIRST, 2).err(),
            Some(AssignedRefusal::Pending)
        );
        assert_eq!(
            mail.assignment(FIRST, 3).err(),
            Some(AssignedRefusal::NotCurrent)
        );
    }

    peer.access(
        A,
        with_rows(1, 1, "here", 0, vec![row(A, FIRST), row(B, "second")]),
    );
    assert_eq!(assigned(&rig).await.err(), Some(UNKNOWN));

    for (field, invalid_container) in [("rule", json!([])), ("history", json!({}))] {
        let mut broken = row(A, FIRST);
        broken[field] = invalid_container;
        peer.access(A, with_rows(1, 1, "here", 0, vec![broken]));
        assert_eq!(assigned(&rig).await.err(), Some(UNKNOWN));
    }
}

#[tokio::test]
async fn a_broken_assignment_does_not_wait_for_inventory_to_stop_wider_mail() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    peer.access(A, access(1, 0, false, "here", 0));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    assert!(rig.result(A).await.is_ok());

    let mut broken = row(A, FIRST);
    broken["effective_ms"] = json!(null);
    peer.access(A, with_rows(2, 1, "here", 0, vec![broken]));
    let hold = Arc::new(Notify::new());
    peer.0.lock().unwrap().default_inventory = Some(Reply::Held(
        Arc::clone(&hold),
        inventory(2, &[(A, 1, true)]),
    ));
    rig.lease.update(Update::MarkerChanged);
    let read = tokio::spawn({
        let store = rig.store.clone();
        async move { store.assigned_mail(A, cutoff()).await }
    });
    timeout_at(cutoff(), async {
        while rig.store.mail_refusal(A) != LIMITED {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!read.is_finished());
    hold.notify_one();
    assert_eq!(read.await.unwrap().err(), Some(UNKNOWN));
    assert_eq!(rig.result(A).await.err(), Some(LIMITED));
}

#[tokio::test]
async fn release_rechecks_edits_limits_moves_lost_watches_and_unrelated_markers() {
    for changed in ["edit", "limit", "move", "closed", "unrelated"] {
        let peer = Peer::default();
        let rig = current(&peer, true, Some(ID)).await;
        let first = assigned(&rig).await.ok().unwrap();
        assert!(first.assignment(FIRST, 2).is_ok());
        let second = assigned(&rig).await.ok().unwrap();
        assert!(first.unchanged(&second, FIRST));
        assert_eq!(second.check(&rig.store, || 1), Ok(1));

        let mut changed_row = row(A, FIRST);
        let mut rows = vec![(A, 1, true)];
        let mut residence = "here";
        let mut counter = 0;
        let mut restriction = 1;
        match changed {
            "edit" => changed_row["rule"] = json!({"subject_contains": "invoice"}),
            "limit" => {
                restriction = 2;
                rows[0].1 = restriction;
            }
            "move" => {
                residence = "elsewhere";
                counter = 1;
            }
            "closed" => rig.lease.update(Update::Closed),
            "unrelated" => rows.push((B, 1, true)),
            _ => unreachable!(),
        }
        peer.inventory(inventory(2, &rows));
        peer.access(
            A,
            with_rows(2, restriction, residence, counter, vec![changed_row]),
        );
        if changed != "closed" {
            rig.lease.update(Update::MarkerChanged);
        }
        assert_eq!(
            second.check(&rig.store, || panic!("a stale answer was queued")),
            Err(UNKNOWN)
        );
        if changed == "closed" {
            assert_eq!(assigned(&rig).await.err(), Some(UNKNOWN));
            rig.lease.update(Update::Opened);
        }
        rig.snapshot().await.unwrap();
        rig.persist();

        let later = assigned(&rig).await;
        if changed == "move" {
            assert_eq!(later.err(), Some(AssignedRefusal::Elsewhere));
        } else {
            let later = later.ok().unwrap();
            assert_eq!(
                first.unchanged(&later, FIRST),
                changed == "unrelated",
                "{changed}"
            );
            if first.unchanged(&later, FIRST) {
                assert_eq!(later.check(&rig.store, || 2), Ok(2));
            }
        }
    }
}

#[tokio::test]
async fn index_only_reports_removal_from_a_current_complete_inventory() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true), (B, 1, true), (C, 2, false)]));
    peer.access(A, with_rows(1, 1, "elsewhere", 1, vec![row(A, FIRST)]));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    let partial = rig.reader.assignment_index(cutoff()).await.unwrap();
    assert_eq!(partial.lookup(FIRST), Lookup::Owner(A));
    assert_eq!(partial.lookup("gone"), Lookup::Unknown);
    assert!(!partial.complete());
    assert_eq!(peer.count(ACCESS), 2);

    peer.access(B, access(1, 1, true, "moving", 1));
    let complete = rig.reader.assignment_index(cutoff()).await.unwrap();
    assert!(complete.complete());
    assert_eq!(complete.lookup("gone"), Lookup::NotCurrent);
    assert_eq!(complete.lookup(FIRST), Lookup::Owner(A));
    let cached = rig.reader.assignment_index(cutoff()).await.unwrap();
    assert!(Arc::ptr_eq(&complete, &cached));
    assert_eq!(peer.count(ACCESS), 4);

    peer.inventory(inventory(2, &[(A, 1, true)]));
    peer.access(A, access(2, 1, true, "elsewhere", 1));
    rig.lease.update(Update::MarkerChanged);
    assert!(!complete.complete());
    assert_eq!(complete.lookup(FIRST), Lookup::Unknown);
    let replacement = rig.reader.assignment_index(cutoff()).await.unwrap();
    assert_eq!(replacement.lookup(FIRST), Lookup::NotCurrent);
}

#[tokio::test]
async fn a_store_that_is_busy_does_not_make_the_index_outdated() {
    let peer = Peer::default();
    let rig = current(&peer, true, Some(ID)).await;
    let index = rig.reader.assignment_index(cutoff()).await.unwrap();
    let mail = assigned(&rig).await.ok().unwrap();
    // The closure runs under the store's lock, as another operation would.
    let seen = mail.check(&rig.store, || (index.complete(), index.lookup("gone")));
    assert_eq!(seen, Ok((true, Lookup::NotCurrent)));
}

#[tokio::test]
async fn index_never_routes_a_duplicated_id_or_treats_a_mixed_snapshot_as_complete() {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true), (B, 1, true)]));
    peer.access(A, with_rows(1, 1, "here", 0, vec![row(A, FIRST)]));
    peer.access(B, with_rows(1, 1, "here", 0, vec![row(B, FIRST)]));
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    let duplicated = rig.reader.assignment_index(cutoff()).await.unwrap();
    assert!(!duplicated.complete());
    assert_eq!(duplicated.lookup(FIRST), Lookup::Unknown);
    peer.access(B, access(2, 1, true, "here", 0));
    let mixed = rig.reader.assignment_index(cutoff()).await.unwrap();
    assert!(!mixed.complete());
    assert_eq!(mixed.lookup("gone"), Lookup::Unknown);
}

#[tokio::test]
async fn at_most_four_index_reads_can_be_in_flight() {
    let peer = Peer::default();
    let owners = [A, B, C, "owner_4", "owner_5", "owner_6"];
    peer.inventory(inventory(1, &owners.map(|owner| (owner, 1, true))));
    let gate = Arc::new(Notify::new());
    {
        let mut replies = peer.0.lock().unwrap();
        for (n, owner) in owners.into_iter().enumerate() {
            let value = access(1, 1, true, "here", 0);
            let reply = if n < 4 {
                Reply::Held(Arc::clone(&gate), value)
            } else {
                Reply::Body(value)
            };
            replies.access.insert(owner.to_owned(), reply);
        }
    }
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    let reads = tokio::spawn({
        let reader = rig.reader.clone();
        async move { reader.assignment_index(cutoff()).await }
    });
    timeout_at(cutoff(), async {
        while peer.count(ACCESS) < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(peer.count(ACCESS), 4);
    gate.notify_waiters();
    assert!(reads.await.unwrap().unwrap().complete());
    assert_eq!(peer.count(ACCESS), owners.len());
}

#[tokio::test]
async fn recorded_access_and_restrictions_route_here_and_elsewhere_without_exposing_rows() {
    let peer = Peer::default();
    let restrictions = recorded("restrictions");
    let here = recorded("access");
    let elsewhere = recorded("elsewhere");
    let other = restrictions["reply"]["result"]["restrictions"][1]["agent_id"]
        .as_str()
        .unwrap();
    peer.0.lock().unwrap().default_inventory = Some(Reply::Envelope(restrictions["reply"].clone()));
    peer.access(other, access(11, 1, true, "here", 0));
    let serve = |recording: &Value| {
        assert_eq!(recording["request"]["method"], ACCESS);
        assert_eq!(recording["request"]["params"]["fresh"], true);
        let owner = recording["request"]["params"]["agent_id"].as_str().unwrap();
        peer.0.lock().unwrap().access.insert(
            owner.to_owned(),
            Reply::Envelope(recording["reply"].clone()),
        );
    };
    serve(&here);
    let rig = Rig::new(peer.clone(), true, Some(ID), None);
    rig.snapshot().await.unwrap();
    rig.persist();

    let access = cerebellum_permissions::ability_grants::mail_limit::replies::Access::from_reply(
        here["reply"]["result"].clone(),
    )
    .unwrap();
    assert!(format!("{access:?}") == "Access { .. }");
    let mail = assigned(&rig).await.ok().unwrap();
    let row = mail.assignment(FIRST, 2).ok().unwrap();
    let expected = &here["reply"]["result"]["assignments"][0];
    assert!(row.address() == expected["address"].as_str().unwrap());
    assert!(row.rule() == &expected["rule"]);
    assert!(row.history() == &expected["history"]);
    assert_eq!(row.effective_ms(), Some(1700));
    assert_eq!(row.id(), FIRST);
    assert_eq!(row.address_id(), "address-1");
    let bytes = std::fs::read(rig.files().join("limits.json")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(row.address()));
    assert!(!String::from_utf8_lossy(&bytes).contains(row.rule()["from"][0].as_str().unwrap()));
    assert_eq!(
        rig.reader
            .assignment_index(cutoff())
            .await
            .unwrap()
            .lookup(FIRST),
        Lookup::Owner(A)
    );

    serve(&elsewhere);
    rig.refresh(Update::MarkerChanged).await.unwrap();
    let index = rig.reader.assignment_index(cutoff()).await.unwrap();
    assert!(index.complete());
    assert_eq!(index.lookup(FIRST), Lookup::Owner(A));
    assert_eq!(assigned(&rig).await.err(), Some(AssignedRefusal::Elsewhere));
}
