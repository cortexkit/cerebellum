use super::*;
use crate::ability_grants::{
    card_picks::{OfferedPicks, PickRequest},
    turn_on::{AbilityVersion, CallAnswer, TurnOnSettlement},
};
use crate::test_support::live_call::inbound_call;

const SITE: &str = "https://example.com";

fn with_site() -> Fixture {
    let mut fixture = calendar_fixture();
    fixture.ability["reach"]["sites"] = json!([SITE]);
    fixture
}

#[tokio::test]
async fn growth_refuses_both_modes_settings_and_card_clear_markers_and_regrowth_needs_new_approval()
{
    let home = Home::new();
    let rig = Rig::new(&home);
    rig.publish(calendar_fixture(), VERSION, "first", 1).await;
    for agent in [ALICE, BOB] {
        rig.turn_on(agent, PACKAGE).await;
    }
    rig.install.events.drain_queued_access_changes();

    rig.publish(with_site(), "2.0.0", "first", 2).await;
    assert_withdrawn(&rig).await;
    rig.turn_on(ALICE, PACKAGE).await;
    let first_card = settle_current_card(&rig, BOB, "el_growth").await;
    assert_eq!(
        [ALICE, BOB].map(|agent| rig.install.withdrawn(agent, PACKAGE).unwrap()),
        [false, false],
        "settings confirmation and card settlement must both clear the marker"
    );
    for agent in [ALICE, BOB] {
        assert_eq!(rig.use_package(agent, true).await, success("2.0.0"));
    }

    rig.publish(calendar_fixture(), "3.0.0", "first", 3).await;
    for agent in [ALICE, BOB] {
        let row = rig
            .install
            .grants
            .snapshot(agent, PACKAGE)
            .unwrap()
            .row
            .unwrap();
        assert!(row.reach.sites.is_empty() && row.picks.sites.is_empty());
        assert_eq!(rig.use_package(agent, true).await, success("3.0.0"));
    }
    let _ = rig.install.events.drain_queued_access_changes();

    rig.publish(with_site(), "4.0.0", "first", 4).await;
    assert_withdrawn(&rig).await;
    let second_card = settle_current_card(&rig, BOB, "el_regrowth").await;
    assert_ne!(first_card["dedup_key"], second_card["dedup_key"]);
    assert!(second_card["dedup_key"]
        .as_str()
        .unwrap()
        .ends_with("#4.0.0#first"));
    assert_eq!(second_card["picks_digest"], first_card["picks_digest"]);
    assert_eq!(rig.use_package(BOB, false).await, success("4.0.0"));
    assert!(rig.install.withdrawn(ALICE, PACKAGE).unwrap());
    assert!(!rig.install.withdrawn(BOB, PACKAGE).unwrap());
}

async fn assert_withdrawn(rig: &Rig) {
    assert_eq!(
        rig.install.events.drain_queued_access_changes(),
        [
            json!({"agent_id":ALICE,"ability":PACKAGE,"state":"none"}),
            json!({"agent_id":BOB,"ability":PACKAGE,"state":"none"}),
        ]
    );
    let opens = rig.consent.opens();
    for agent in [ALICE, BOB] {
        assert!(rig.install.withdrawn(agent, PACKAGE).unwrap());
        assert!(rig
            .install
            .grants
            .snapshot(agent, PACKAGE)
            .unwrap()
            .row
            .is_none());
        for flow in [true, false] {
            let result = rig.use_package(agent, flow).await;
            assert_eq!(result["outcome"], "ability_off", "{result}");
        }
    }
    assert_eq!(
        rig.consent.opens(),
        opens,
        "withdrawn access never raises a card through ability_use"
    );
}

async fn settle_current_card(rig: &Rig, agent: &str, id: &str) -> Value {
    // A withdrawn use cannot raise a card. File the current offer directly so
    // the real answer path has to clear the marker written by the update.
    let selected = rig.install.select(PACKAGE).unwrap().unwrap();
    let package = &selected.copy.package;
    let version = AbilityVersion::from_package(package);
    let mut facts = tool_facts_for(agent, false);
    facts.scope.as_mut().unwrap().scope_ref = "lifecycle-settings-card".into();
    let (live, _guard) = inbound_call(facts.scope.as_ref());
    let mut session = rig.planes.consent.session(&live).await.unwrap();
    let gate = Arc::new(TerminalArbiter::new(frame(
        FrameType::Request,
        20,
        1,
        7,
        json!({}),
    )));
    let offered = OfferedPicks::read(
        rig.planes
            .ability_pick_source()
            .for_call(&facts, gate.clone()),
        &version.reach,
        PickRequest::Grant,
        None,
        |_| None,
    )
    .await
    .unwrap();
    rig.consent.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":id})),
    );
    let filing = rig
        .install
        .grants
        .file_turn_on_with_identity(
            &mut session,
            package,
            offered,
            None,
            Some(&selected.identity),
        )
        .await
        .unwrap();
    let request = card_request(&rig.consent);
    assert!(request["card_picks"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|section| section["key"] == "sites" && section["options"][0]["label"] == SITE));

    assert!(rig.install.withdrawn(agent, PACKAGE).unwrap());
    let choices = rig.planes.ability_pick_source().for_call(&facts, gate);
    let settlement = TurnOnSettlement {
        grants: &rig.install.grants,
        resolve: crate::ability_grants::turn_on::OfferLookup::Live(
            rig.planes.management.abilities.read_offers(),
        ),
        choices: &choices,
        publish: &|change| rig.install.events.ability_access_changed(change),
        catalog: Some(&rig.install),
    };
    rig.consent.then(
        wire::CONSENT_AWAIT,
        Reply::Result(card_answer(id, &request)),
    );
    let answer = settlement
        .await_filed(&mut session, &filing, HANG_GUARD, std::future::pending())
        .await;
    assert!(matches!(answer, CallAnswer::Covered { .. }), "{answer:?}");
    // Only the catalog card can clear this installation's withdrawal marker.
    assert!(!rig.install.withdrawn(agent, PACKAGE).unwrap());
    request
}
