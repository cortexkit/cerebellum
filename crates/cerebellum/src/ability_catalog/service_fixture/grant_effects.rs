//! Exercise real access notifications and calls across catalog changes.

use super::calls::{invoke, invoke_with_args, reply, settings, tool_facts};
use super::{consumer, Home};
use crate::ability_catalog::reconcile::tests::{
    assert_no_pending, copy_store,
    grant_effects::{self, added_site, commit_refusals, committing, row, seed, ReplayStop},
    grant_store, install_card_version, mark_withdrawn, next, publish_fixture, run, ROOT,
};
use crate::ability_grants::{
    card_picks::{self, PickError, Surface},
    turn_on::{CallAnswer, FreshChoices, TurnOnSettlement},
};
use crate::ability_grants::{turn_on::AbilityVersion, StoreError};
use crate::cingulate_client::{
    desk::ConsentDesk, features::CingulateFeatures, route::BoxFuture, wire, Reply,
    ScriptedCingulate,
};
use crate::event_publish::Publisher;
use crate::test_support::{cause_samples, live_call::inbound_call};
use cerebellum_ability::{page::ScopeChoice, Platform, Token};
use serde_json::json;
use std::{fs, sync::Arc, time::Duration};
use subc_protocol::FrameType;

#[tokio::test]
async fn an_install_without_its_old_record_asks_again_before_it_can_act() {
    for missing_directory in [true, false] {
        let home = Home::new();
        let install = grant_effects::restore_without_record(&home, missing_directory).await;
        assert_eq!(
            install.events.drain_queued_access_changes(),
            ["agent", "other"].map(|agent| json!({"agent_id":agent,"ability":ROOT,"state":"none"}))
        );
        let planes = super::planes(&install);
        let answer =
            reply(&invoke_with_args(&planes, ROOT, "sample.delete", json!({}), true).await);
        if !cfg!(ability_package_host_reviewed) {
            assert_eq!(answer["outcome"], "ability_host_unavailable");
            continue;
        }
        assert_eq!(answer["outcome"], "ability_off");
        assert_eq!(answer["message"], "This ability is off for this Fonso.");
        assert_eq!(
            answer["remedy"],
            "Turn on this ability in this Fonso's settings."
        );
    }
}

#[tokio::test]
async fn commit_uses_rows_held_after_ack_including_a_new_checked_grant() {
    grant_effects::check_commit(Publisher::drain_queued_access_changes).await;
}

#[tokio::test]
async fn removal_withdraws_all_rows_retires_the_last_held_copy_and_does_not_report_clear() {
    grant_effects::check_removal(Publisher::drain_queued_access_changes).await;
}

#[tokio::test]
async fn startup_replays_after_saving_grants_before_withdrawn_markers() {
    grant_effects::replay_after_interruption(
        ReplayStop::Rows,
        Publisher::drain_queued_access_changes,
    )
    .await;
}

#[tokio::test]
async fn startup_replays_all_notices_after_publishing_applied() {
    grant_effects::replay_after_interruption(
        ReplayStop::Applied,
        Publisher::drain_queued_access_changes,
    )
    .await;
}

#[tokio::test]
async fn startup_replays_all_three_notices_after_the_first_was_delivered() {
    grant_effects::replay_after_interruption(
        ReplayStop::Notices,
        Publisher::drain_queued_access_changes,
    )
    .await;
}

/// A crash after saving a grant can leave the marker of an earlier withdrawal
/// behind. Startup keeps the marker, and it must not turn the new grant off.
#[tokio::test]
async fn a_marker_left_beside_a_saved_grant_does_not_turn_it_off_after_a_restart() {
    let home = Home::new();
    let install = home.load();
    install_card_version(&install, 1, "1.0.0", "inc", false).await;
    mark_withdrawn(&install, "agent");
    let saved = row(&install, "agent").0;
    seed(&install, saved.clone());
    drop(install);

    let reopened = home.load();
    assert!(reopened.withdrawn("agent", ROOT).unwrap());
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    planes.catalog = Some(consumer(&reopened));
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(grant_store(&reopened).clone());
    // The enabled host sees the invalid input only after checking the marker.
    // A build without the host must stop before either check.
    assert_eq!(
        reply(&invoke(&planes, ROOT, false).await)["outcome"],
        if cfg!(ability_package_host_reviewed) {
            "ability_input_invalid"
        } else {
            "ability_host_unavailable"
        }
    );
    let stored = grant_store(&reopened)
        .snapshot("agent", ROOT)
        .unwrap()
        .row
        .unwrap();
    assert_eq!(stored.picks, saved.picks);

    // Without the row, the marker blocks the enabled host before validation.
    grant_store(&reopened).revoke("agent", ROOT).unwrap();
    assert_eq!(
        reply(&invoke(&planes, ROOT, false).await)["outcome"],
        if cfg!(ability_package_host_reviewed) {
            "ability_off"
        } else {
            "ability_host_unavailable"
        }
    );
}

struct MustNotReadPicks;
impl FreshChoices for MustNotReadPicks {
    fn list(&self, _: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        panic!("a settling install must refuse before reading fresh picks")
    }
}

#[tokio::test]
async fn live_applied_write_failure_blocks_catalog_use_and_list_until_detached_retry() {
    let home = Home::new();
    let install = home.load();
    install_card_version(&install, 1, "1.0.0", "inc", false).await;
    seed(&install, row(&install, "agent").0);
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    planes.catalog = Some(consumer(&install));
    let management = Arc::get_mut(&mut planes.management).unwrap();
    management.abilities.ability_grants = Some(grant_store(&install).clone());
    // Windows offers no built-in ability to ask for.
    management.abilities.abilities.pretend(Platform::Linux);

    let cingulate = ScriptedCingulate::new().accept_execution_reports();
    cingulate.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: true,
        ..Default::default()
    }));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _guard) = inbound_call(tool_facts(false).scope.as_ref());
    let mut session = desk.session(&live).await.unwrap();
    // A card can outlive the build that offered it. A disabled host still has
    // the original copy but cannot select it for execution.
    let installed = &install.applied_snapshot().packages[ROOT];
    let identity = crate::ability_catalog::reconcile::CatalogIdentity {
        name: ROOT.into(),
        version: installed.copy.pin.version.clone(),
        incarnation: installed.incarnation.clone(),
    };
    let copy = if cfg!(ability_package_host_reviewed) {
        let selected = install.select(ROOT).unwrap().unwrap();
        assert_eq!(selected.identity, identity);
        selected.copy
    } else {
        let error = install.select(ROOT).err().expect("host is disabled");
        assert_eq!(error.code(), "ability_host_unavailable");
        copy_store(&install).load(&installed.copy).unwrap()
    };
    let version = AbilityVersion::from_package(&copy.package);
    let offer = card_picks::build(
        &version.reach,
        Platform::Linux,
        Surface::Card,
        |_| None,
        |_| async {
            Ok(vec![ScopeChoice {
                id: "live".into(),
                label: "Live".into(),
                account: None,
                kind: None,
                detail: None,
            }])
        },
    )
    .await
    .unwrap();
    cingulate.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":"el_busy"})),
    );
    let filing = grant_store(&install)
        .file_turn_on_with_identity(
            &mut session,
            &copy.package,
            offer,
            None,
            Some(&identity),
        )
        .await
        .unwrap();

    let (bytes, entry) = publish_fixture(added_site(), ROOT, "2.0.0", "inc", true);
    let mut route = next(2, &[entry], vec![bytes]);
    let path = grant_effects::applied_file(&home);
    let obstacle = path.clone();
    route.before_ack = Some(Arc::new(move || {
        fs::remove_file(&obstacle).unwrap();
        fs::create_dir(&obstacle).unwrap();
    }));
    let waiter = tokio::spawn({
        let install = install.clone();
        async move { run(&install, &route, "2").await }
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        while grant_store(&install)
            .snapshot("agent", ROOT)
            .unwrap()
            .row
            .is_some()
            || !install.withdrawn("agent", ROOT).unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(path.is_dir());
    assert_eq!(install.applied_snapshot().revision, 1);
    assert!(install.withdrawn("agent", ROOT).unwrap());
    // Cancel the original waiter before the inbound calls start retrying.
    // Keep the write blocked until those calls have all been refused.
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    let refusals = commit_refusals();
    let listed = settings(&planes, "ability_access.list", json!({"agent_id":"agent"})).await;
    let granted = settings(
        &planes,
        "ability_access.grant",
        json!({"agent_id":"agent","ability":ROOT,"reach_digest":"sha256:test","picks":{}}),
    )
    .await;
    for (name, frame) in [("list", &listed), ("grant", &granted)] {
        let name = format!("ability_access.{name}.updating");
        cause_samples::sample(&name, frame.header.ty, &reply(frame));
    }
    for frame in [
        invoke(&planes, ROOT, false).await,
        invoke(&planes, ROOT, true).await,
        listed,
        granted,
    ] {
        assert_eq!(frame.header.ty, FrameType::Error, "{}", reply(&frame));
        assert_eq!(reply(&frame)["code"], "unavailable");
        assert_eq!(reply(&frame)["detail"]["retryable"], true);
    }
    assert!(commit_refusals() >= refusals + 4);
    let settlement = TurnOnSettlement {
        grants: grant_store(&install),
        resolve: crate::ability_grants::turn_on::OfferLookup::Live(
            planes.management.abilities.read_offers(),
        ),
        choices: &MustNotReadPicks,
        publish: &|_| panic!("a committing install cannot save a card grant"),
        catalog: Some(&install),
    };
    cingulate.then(
        wire::CONSENT_AWAIT,
        Reply::Result(json!({
            "elicitation_id": filing.ask_id(), "state":"answered", "answered_choice_id":"allow",
            "picks_digest":filing.offered.picks_digest, "presence":"verified",
            "selections":{"calendar":[filing.offered.card_picks.sections[0].options[0].id]},
        })),
    );
    assert!(matches!(
        settlement
            .await_filed(
                &mut session,
                &filing,
                Duration::from_secs(5),
                std::future::pending()
            )
            .await,
        CallAnswer::Store(StoreError::CatalogCommitting)
    ));
    let builtin = settings(
        &planes,
        "ability_access.get",
        json!({"agent_id":"agent","ability":"@cortexkit/ability-calendar"}),
    )
    .await;
    assert_eq!(builtin.header.ty, FrameType::Response);
    assert_eq!(reply(&builtin)["result"]["state"], "none");

    fs::remove_dir(&path).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while committing(&install) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_no_pending(&home);
    assert_eq!(install.applied_snapshot().revision, 2);
    assert_eq!(
        install.events.drain_queued_access_changes(),
        [json!({"agent_id":"agent","ability":ROOT,"state":"none"})]
    );
    assert_eq!(
        settings(&planes, "ability_access.list", json!({"agent_id":"agent"}))
            .await
            .header
            .ty,
        FrameType::Response
    );
    for flow in [false, true] {
        let frame = invoke(&planes, ROOT, flow).await;
        assert_eq!(frame.header.ty, FrameType::Response);
        if !cfg!(ability_package_host_reviewed) {
            assert_eq!(reply(&frame)["outcome"], "ability_host_unavailable");
            continue;
        }
        assert_eq!(reply(&frame)["outcome"], "ability_off");
        assert_eq!(
            reply(&frame)["remedy"],
            "Turn on this ability in this Fonso's settings."
        );
    }
}
