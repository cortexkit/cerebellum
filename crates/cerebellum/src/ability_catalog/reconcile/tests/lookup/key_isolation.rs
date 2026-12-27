use super::*;
use crate::{
    ability_catalog::{check_tests, reconcile::records::Unsupported, CHECK, PREFETCH, SERVICE},
    ability_grants::turn_on::AbilityVersion,
    cingulate_client::{desk::ConsentDesk, ScriptedCingulate},
};
use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin},
    Token,
};
use subc_protocol::FrameType;

const CALENDAR: &str = "@cortexkit/ability-calendar";
const REVOKED: &str = "@acme/ability-revoked";
const KEYLESS: &str = "ability_host_unavailable";

#[tokio::test]
async fn package_host_release_key_isolated() {
    let revision = option_env!("CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION")
        .filter(|value| !value.trim().is_empty());
    assert_eq!(cfg!(ability_package_host_reviewed), revision.is_some());
    assert_eq!(crate::ABILITY_PACKAGE_HOST_REVIEW_REVISION, revision);

    let manifest = crate::manifest_for_inspection();
    assert!(manifest["capabilities"]["provides"]
        .as_array()
        .unwrap()
        .contains(&json!("ck-catalog-consumer-ability/v1")));
    assert!(manifest["provides"].as_array().unwrap().contains(&json!({
        "role":"internal_service", "service_id":"catalog-consumer", "transport":"bulk",
        "agent_facing":false, "operations":["catalog_consumer.check", "catalog_consumer.prefetch"],
    })));

    let home = Home::new();
    let install = home.load();
    let (supported, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    let mut unlisted = calendar_fixture();
    let other_platform = if cfg!(target_os = "linux") {
        "macos"
    } else {
        "linux"
    };
    unlisted.ability["platforms"] = json!([other_platform]);
    unlisted.ck["body"]["ability"]["platforms"] = json!([other_platform]);
    let (unsupported, other_pin) = publish_fixture(unlisted, REVOKED, "1.0.0", "inc", true);
    let pins = [pin, other_pin];
    let route = next(1, &pins, vec![supported, unsupported]);
    let consumer = Arc::new(crate::ability_catalog::Consumer {
        opener: Arc::new(route.clone()),
        copies: Some(install.copies.clone()),
        installations: Some(install.clone()),
        triggers: Arc::default(),
    });
    let mut planes = planes(&home, &install);
    planes.catalog = Some(consumer.clone());
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .abilities = crate::ability::fake_calendar_plane();
    let consent = ScriptedCingulate::new();
    planes.consent = Arc::new(ConsentDesk::new(Arc::new(consent.clone())));

    let (kind, body) = check_tests::bind(&planes, Some(check_tests::entorhinal()), SERVICE).await;
    assert_eq!(kind, FrameType::Response, "{body}");
    let (kind, checked) = check_tests::call(&planes, CHECK, &pins).await;
    assert_eq!(kind, FrameType::Response, "{checked}");
    assert_eq!(checked["result"]["ok"], true, "{checked}");
    assert_eq!(checked["result"]["card_facts"]["abilities"], 2);
    assert!(pins.iter().all(|pin| !home.copy(pin).exists()));
    let (kind, prefetched) = check_tests::call(&planes, PREFETCH, &pins).await;
    assert_eq!(kind, FrameType::Response, "{prefetched}");
    assert_eq!(prefetched, json!({"result":{"ready":true}}));
    assert!(pins.iter().all(|pin| home.copy(pin).is_dir()));

    consumer
        .reconcile_installations(Some("1"), untimed_deadline())
        .await
        .unwrap();
    assert_eq!(route.methods().last(), Some(&ACK));
    assert_eq!(
        install.applied_snapshot().generation_id.as_deref(),
        Some("next")
    );
    assert_eq!(install.applied_snapshot().packages.len(), 2);
    assert_eq!(install.copies.prefetched_reads.load(Relaxed), 2);

    let mut status = active(1, "next", &pins, vec![]);
    status.generation["active"]["state"] = json!("degraded");
    status.generation["active"]["pinned_status"] =
        json!([{"state":"revoked","name":REVOKED,"version":"1.0.0"}]);
    run(&install, &status, "status").await.unwrap();
    let applied = install.applied_snapshot();
    assert_eq!(applied.packages[ROOT].unsupported, None);
    assert_eq!(
        applied.packages[REVOKED].unsupported,
        Some(Unsupported::PlatformUnlisted)
    );
    assert!(applied.packages[REVOKED].revoked);

    let calendar = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let version = AbilityVersion::from_package(&calendar);
    seed(
        &install,
        crate::ability_grants::GrantRow {
            agent_id: AGENT.into(),
            ability: version.ability,
            reach_digest: version.reach_digest,
            reach: version.reach,
            acts_allowed: version.acts,
            picks: crate::ability_grants::Picks {
                mail_address: None,
                apps: vec![],
                sites: vec![],
                stores: [(Token::Calendar.as_str().into(), vec!["second".into()])].into(),
            },
            granted_at_ms: 10,
            machine_uuid: None,
        },
    );
    assert_eq!(
        reply(
            &grant_effects::invoke_with_args(&planes, CALENDAR, "calendars.list", json!({}), true)
                .await
        ),
        json!({"ability":CALENDAR,"version":"1.0.0","action":"calendars.list","result":{"items":[]}}),
    );

    if revision.is_some() {
        seed(&install, row(&install, AGENT).0);
        let frame =
            grant_effects::invoke_with_args(&planes, ROOT, "sample.read", json!({}), true).await;
        assert_eq!(
            reply(&frame),
            json!({"ability":ROOT,"version":"1.0.0","action":"sample.read","result":{}})
        );
        return;
    }

    for name in [ROOT, REVOKED] {
        let entry = &applied.packages[name];
        assert_eq!(
            grant(&planes, AGENT, name, &entry.reach_digest).await["outcome"],
            KEYLESS,
            "turn-on: {name}"
        );
        for flow in [false, true] {
            let frame =
                grant_effects::invoke_with_args(&planes, name, "sample.read", json!({}), flow)
                    .await;
            assert_eq!(
                reply(&frame)["outcome"],
                KEYLESS,
                "ability_use: {name}, flow={flow}"
            );
        }
        let _commit = install.serving().unwrap();
        let offered = CatalogIdentity {
            name: name.into(),
            version: entry.copy.pin.version.clone(),
            incarnation: entry.incarnation.clone(),
        };
        assert_eq!(install.verify_offer(&offered).unwrap_err().code(), KEYLESS);
        assert!(install.grants.snapshot(AGENT, name).unwrap().row.is_none());
    }
    // The two prefetch-copy reads above were install verification, not use-time loads.
    assert_eq!(install.copies.applied_loads.load(Relaxed), 0);
    assert_eq!(consent.opens(), 0);
    assert!(install.reports.queued().is_empty());
}
