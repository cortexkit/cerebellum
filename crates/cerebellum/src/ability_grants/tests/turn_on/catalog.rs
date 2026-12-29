use std::{
    sync::{mpsc, TryLockError},
    thread,
};

use super::*;
use crate::ability_catalog::reconcile::{
    resolve::ReadOffers,
    tests::{
        apply_card_version, before_next_commit_lock, fail_marker_writes, fixture_io::catalog_io,
        grant_store, mark_withdrawn, reports_queued, Home, ROOT,
    },
};

async fn offer_then_change(version: &str, incarnation: &str, revoked: bool) {
    let home = Home::new();
    let catalog = home.load();
    let store = grant_store(&catalog);
    apply_card_version(&catalog, 1, "1.0.0", "first", false).await;
    let selected = catalog.select(ROOT).unwrap().unwrap();
    let package = &selected.copy.package;
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let call = live("first");
    let mut session = desk.session(&call).await.unwrap();
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let old = store
        .file_turn_on_with_identity(
            &mut session,
            package,
            offer(package, &["a"]).await,
            None,
            Some(&selected.identity),
        )
        .await
        .unwrap();
    // Keep the phase-one subject stable by changing neither reach nor acts.
    let (subject, built_in_style) =
        crate::cingulate_client::card::ability_turn_on(AGENT, None, package, &old.offered);
    assert_eq!(built_in_style.params["dedup_key"], subject);
    assert_eq!(
        service
            .calls()
            .iter()
            .find(|call| call.0 == wire::CONSENT_REQUEST)
            .unwrap()
            .1["dedup_key"],
        format!("{subject}#1.0.0#first")
    );

    apply_card_version(&catalog, 2, version, incarnation, revoked).await;
    let newer = if revoked {
        None
    } else {
        let selected = catalog.select(ROOT).unwrap().unwrap();
        let package = &selected.copy.package;
        service.then(wire::CONSENT_REQUEST, raised("el_new"));
        let filed = store
            .file_turn_on_with_identity(
                &mut session,
                package,
                offer(package, &["a"]).await,
                None,
                Some(&selected.identity),
            )
            .await
            .unwrap();
        assert_eq!(
            service
                .calls()
                .iter()
                .rfind(|call| call.0 == wire::CONSENT_REQUEST)
                .unwrap()
                .1["dedup_key"],
            format!("{subject}#{version}#{incarnation}")
        );
        assert_ne!(old.ask_id(), filed.ask_id());
        Some(filed)
    };

    let published = Mutex::new(Vec::new());
    let settle = TurnOnSettlement {
        grants: store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(AbilityVersion::from_package(package))
        }),
        choices: &sources(&["a"]),
        publish: &|change| published.lock().unwrap().push(change),
        catalog: Some(&catalog),
    };
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&old.offered, first(&old.offered))),
    );
    let answer = settle
        .await_filed(&mut session, &old, PARK, pending())
        .await;
    let reason = if revoked {
        "ability_version_revoked"
    } else {
        "ability_changed"
    };
    assert_eq!(answer.denial_reply().unwrap()["detail"]["reason"], reason);
    assert!(store.snapshot(AGENT, ROOT).unwrap().row.is_none());
    assert!(published.lock().unwrap().is_empty());
    assert_eq!(reports_queued(&catalog), 0);

    if let Some(newer) = newer {
        mark_withdrawn(&catalog, AGENT);
        let mut answer = allow(&newer.offered, first(&newer.offered));
        answer["elicitation_id"] = json!(newer.ask_id());
        service.then(wire::CONSENT_AWAIT, Reply::Result(answer));
        assert!(matches!(
            settle
                .await_filed(&mut session, &newer, PARK, pending())
                .await,
            CallAnswer::Covered { .. }
        ));
        assert!(store.snapshot(AGENT, ROOT).unwrap().row.is_some());
        assert_eq!(published.lock().unwrap().len(), 1);
        assert_eq!(reports_queued(&catalog), 1);
        assert!(!catalog.withdrawn(AGENT, ROOT).unwrap());
    }
}

#[tokio::test]
async fn catalog_card_cannot_grant_after_same_version_reinstall() {
    catalog_io!(offer_then_change("1.0.0", "second", false)).await;
}

#[tokio::test]
async fn catalog_v2_card_cannot_join_v1_and_only_the_current_card_can_grant() {
    catalog_io!(offer_then_change("2.0.0", "first", false)).await;
}

#[tokio::test]
async fn catalog_card_cannot_grant_after_publisher_revocation() {
    catalog_io!(offer_then_change("1.0.0", "first", true)).await;
}

#[tokio::test]
async fn catalog_card_cannot_grant_after_copy_alteration() {
    let home = Home::new();
    let catalog = home.load();
    let store = grant_store(&catalog);
    catalog_io!(apply_card_version(&catalog, 1, "1.0.0", "first", false)).await;
    let selected = catalog.select(ROOT).unwrap().unwrap();
    let package = &selected.copy.package;
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let call = live("first");
    let mut session = desk.session(&call).await.unwrap();
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let filing = store
        .file_turn_on_with_identity(
            &mut session,
            package,
            offer(package, &["a"]).await,
            None,
            Some(&selected.identity),
        )
        .await
        .unwrap();

    home.corrupt_applied_module(&catalog);
    let settle = TurnOnSettlement {
        grants: store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            panic!("the offer has a catalog identity")
        }),
        choices: &sources(&["a"]),
        publish: &|_| panic!("an altered copy cannot save a grant"),
        catalog: Some(&catalog),
    };
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&filing.offered, first(&filing.offered))),
    );
    let answer = settle
        .await_filed(&mut session, &filing, PARK, pending())
        .await;
    assert_eq!(
        answer.denial_reply().unwrap()["detail"]["reason"],
        "ability_copy_invalid"
    );
    assert!(store.snapshot(AGENT, ROOT).unwrap().row.is_none());
    assert_eq!(reports_queued(&catalog), 0);
}

#[tokio::test]
async fn a_card_grant_whose_marker_write_fails_still_covers_the_call_and_publishes() {
    let home = Home::new();
    let catalog = home.load();
    let store = grant_store(&catalog);
    catalog_io!(apply_card_version(&catalog, 1, "1.0.0", "first", false)).await;
    mark_withdrawn(&catalog, AGENT);
    fail_marker_writes(&catalog);
    let selected = catalog.select(ROOT).unwrap().unwrap();
    let package = &selected.copy.package;
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let call = live("first");
    let mut session = desk.session(&call).await.unwrap();
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let filing = store
        .file_turn_on_with_identity(
            &mut session,
            package,
            offer(package, &["a"]).await,
            None,
            Some(&selected.identity),
        )
        .await
        .unwrap();

    let published = Mutex::new(Vec::new());
    let settle = TurnOnSettlement {
        grants: store,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            panic!("the offer has a catalog identity")
        }),
        choices: &sources(&["a"]),
        publish: &|change| published.lock().unwrap().push(change),
        catalog: Some(&catalog),
    };
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&filing.offered, first(&filing.offered))),
    );
    let answer = settle
        .await_filed(&mut session, &filing, PARK, pending())
        .await;
    assert!(
        matches!(answer, CallAnswer::Covered { .. }),
        "the saved card grant must cover the call"
    );
    assert!(store.snapshot(AGENT, ROOT).unwrap().row.is_some());
    assert_eq!(published.lock().unwrap().len(), 1);
    // The write really failed: the marker is still there.
    assert!(catalog.withdrawn(AGENT, ROOT).unwrap());
}

#[tokio::test]
async fn catalog_refresh_waits_for_the_card_grant_and_withdrawn_marker_clear() {
    let home = Home::new();
    let catalog = home.load();
    let store = grant_store(&catalog);
    catalog_io!(apply_card_version(&catalog, 1, "1.0.0", "first", false)).await;
    mark_withdrawn(&catalog, AGENT);
    assert!(catalog.withdrawn(AGENT, ROOT).unwrap());
    assert!(store.snapshot(AGENT, ROOT).unwrap().row.is_none());

    let selected = catalog.select(ROOT).unwrap().unwrap();
    let package = &selected.copy.package;
    let service = cingulate();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let call = live("first");
    let mut session = desk.session(&call).await.unwrap();
    service.then(wire::CONSENT_REQUEST, raised(ASK));
    let filing = store
        .file_turn_on_with_identity(
            &mut session,
            package,
            offer(package, &["a"]).await,
            None,
            Some(&selected.identity),
        )
        .await
        .unwrap();

    let (publishing, in_publication) = mpsc::channel();
    let (release_write, wait_for_refresh) = mpsc::channel();
    let (grant_published, check_grant) = mpsc::channel();
    let (checked_grant, grant_checked) = mpsc::channel();
    let grant_checked = Mutex::new(grant_checked);
    let (resume_refresh, answer_checked) = mpsc::channel();
    let (refreshed, refresh_done) = mpsc::channel();
    store
        .grants
        .pause_next_publication(publishing, wait_for_refresh);
    let refresh = {
        let catalog = Arc::clone(&catalog);
        thread::spawn(move || {
            in_publication
                .recv_timeout(HANG_GUARD)
                .expect("the verified grant reached its permission write");
            let check = Arc::clone(&catalog);
            before_next_commit_lock(&catalog, move |lock| {
                assert!(
                    matches!(lock.try_lock(), Err(TryLockError::WouldBlock)),
                    "the refresh must contend with the grant before the permission write"
                );
                assert!(check.withdrawn(AGENT, ROOT).unwrap());
                drop(release_write);

                check_grant.recv_timeout(HANG_GUARD).unwrap();
                let saved = grant_store(&check).snapshot(AGENT, ROOT).unwrap().row;
                assert!(saved.unwrap().durable());
                assert!(!check.withdrawn(AGENT, ROOT).unwrap());
                assert_eq!(reports_queued(&check), 1);
                assert!(
                    matches!(lock.try_lock(), Err(TryLockError::WouldBlock)),
                    "the refresh must still contend after the row and marker are saved"
                );
                checked_grant.send(()).unwrap();

                // Let the held call re-read its grant before the refresh changes its offer.
                answer_checked.recv_timeout(HANG_GUARD).unwrap();
            });
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(catalog_io!(apply_card_version(
                    &catalog, 2, "2.0.0", "first", false
                )));
            // Keep the scratch home alive until the test has checked the update.
            let _ = refreshed.send(home);
        })
    };

    let settle = TurnOnSettlement {
        grants: store,
        resolve: OfferLookup::Live(ReadOffers::new(
            &[],
            crate::ability_catalog::reconcile::resolve::platform(),
        )),
        choices: &sources(&["a"]),
        publish: &|change| {
            assert_eq!(change.agent_id, AGENT);
            assert_eq!(change.ability, ROOT);
            assert_eq!(change.state, AccessState::Granted);
            grant_published.send(()).unwrap();
            grant_checked
                .lock()
                .unwrap()
                .recv_timeout(HANG_GUARD)
                .unwrap();
        },
        catalog: Some(&catalog),
    };
    service.then(
        wire::CONSENT_AWAIT,
        Reply::Result(allow(&filing.offered, first(&filing.offered))),
    );
    let answer = settle
        .await_filed(&mut session, &filing, PARK, pending())
        .await;
    let CallAnswer::Covered { row, .. } = answer else {
        panic!("the saved card grant must cover the call: {answer:?}");
    };

    resume_refresh.send(()).unwrap();
    let _home = refresh_done.recv_timeout(HANG_GUARD).unwrap();
    refresh.join().unwrap();
    let updated = catalog.select(ROOT).unwrap().unwrap();
    assert_eq!(updated.identity.version, "2.0.0");
    assert_eq!(updated.identity.incarnation, selected.identity.incarnation);
    assert_eq!(
        store.snapshot(AGENT, ROOT).unwrap().row.as_ref(),
        Some(row.as_ref())
    );
    assert!(!catalog.withdrawn(AGENT, ROOT).unwrap());
}
