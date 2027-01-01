use super::*;
use cerebellum::for_tests::abilities::catalog as check_tests;
use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin},
    Token,
};
use cerebellum_ability_service::ability_catalog::{
    reconcile::tests::Unsupported, CHECK, PREFETCH, SERVICE,
};
use cerebellum_permissions::{
    ability_grants::turn_on::AbilityVersion,
    cingulate_client::{desk::ConsentDesk, ScriptedCingulate},
};
use subc_protocol::FrameType;

const CALENDAR: &str = "@cortexkit/ability-calendar";
const REVOKED: &str = "@acme/ability-revoked";

/// A separate process writes each set of files and another build reads a copy.
/// `scripts/lib/ability-host-crossing.sh` runs both the update and the undo. It
/// also has one program prepare installations in mixed states, and both builds
/// check a copy of those.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "ci: runs with the other build of the installed-ability host"]
async fn installed_ability_across_host_change() {
    let phase = std::env::var("CEREBELLUM_CROSSING_PHASE").unwrap();
    let (step, key) = phase.split_once('-').unwrap();
    assert!(matches!(step, "write" | "read" | "prepare" | "check"));
    assert!(matches!(key, "with" | "without"));
    let reviewed = cfg!(ability_package_host_reviewed);
    assert_eq!(reviewed, key == "with");
    assert_eq!(
        reviewed,
        cerebellum::ABILITY_PACKAGE_HOST_REVIEW_REVISION.is_some()
    );

    // The test runner supplies a private, disposable working directory. Never
    // pass a caller's directory to the store or load a real installation.
    let root = std::env::current_dir().unwrap();
    assert_eq!(
        fs::read(root.join("crossing-fixture")).unwrap(),
        b"catalog\n"
    );
    match step {
        "prepare" => return host_states::crossing::prepare(&root).await,
        "check" => return host_states::crossing::check(&root).await,
        _ => {}
    }
    for state in ["given", "never", "withdrawn"] {
        let mut home = Home::new();
        home.path = root.join(state);
        if step == "write" {
            fs::create_dir(&home.path).unwrap();
        } else {
            assert!(home.path.symlink_metadata().unwrap().is_dir());
        }
        let install = home.load();
        if step == "write" {
            let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
            run(&install, &active(1, "current", &[pin], vec![bytes]), "1")
                .await
                .unwrap();
            if state == "given" {
                seed(&install, row(&install, AGENT).0);
            } else if state == "withdrawn" {
                cerebellum_ability_service::ability_catalog::reconcile::tests::mark_withdrawn(
                    &install, AGENT,
                );
            }
        }
        assert!(install.installed(ROOT));
        let check_grant = || {
            let saved = grant_store(&install).snapshot(AGENT, ROOT).unwrap().row;
            assert_eq!(saved.is_some(), state == "given");
            assert_eq!(
                install.withdrawn(AGENT, ROOT).unwrap(),
                state == "withdrawn"
            );
            saved
        };
        let before = check_grant();
        let planes = planes(&install);
        let entry = list(&planes)
            .await
            .into_iter()
            .find(|entry| entry["ability"] == ROOT)
            .unwrap();
        let reply = reply(&invoke_with_args(&planes, ROOT, "sample.read", json!({}), true).await);
        if !reviewed {
            assert_eq!(entry["unavailable"], KEYLESS);
            assert_eq!(reply["outcome"], KEYLESS);
        } else {
            assert!(entry.get("unavailable").is_none(), "{entry}");
            match state {
                "given" => assert_eq!(
                    reply,
                    json!({"ability":ROOT,"version":"1.0.0","action":"sample.read","result":{}})
                ),
                "never" => assert_eq!(reply["outcome"], "ability_grant_required", "{reply}"),
                "withdrawn" => assert_eq!(reply["outcome"], "ability_off", "{reply}"),
                _ => unreachable!(),
            }
        }
        assert_eq!(check_grant(), before);
    }
}

#[tokio::test]
async fn package_host_release_key_isolated() {
    let revision = option_env!("CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION")
        .filter(|value| !value.trim().is_empty());
    assert_eq!(cfg!(ability_package_host_reviewed), revision.is_some());
    assert_eq!(cerebellum::ABILITY_PACKAGE_HOST_REVIEW_REVISION, revision);

    let manifest = cerebellum::manifest_for_inspection();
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
    let consumer = Arc::new(
        cerebellum_ability_service::for_tests::catalog::consumer_with(
            Arc::new(route.clone()),
            Some(copy_store(&install)),
            Some(install.clone()),
            Arc::default(),
        ),
    );
    let mut planes = planes(&install);
    cerebellum::for_tests::abilities::install_catalog(&mut planes, consumer.clone());
    cerebellum::for_tests::abilities::abilities_mut(&mut planes).abilities =
        cerebellum_ability_service::for_tests::ability::stores::fake_calendar_plane().into();
    let consent = ScriptedCingulate::new();
    cerebellum::for_tests::abilities::set_consent(
        &mut planes,
        Arc::new(ConsentDesk::new(Arc::new(consent.clone()))),
    );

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
    assert_eq!(copy_store(&install).prefetched_reads.load(Relaxed), 2);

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
        cerebellum_permissions::ability_grants::GrantRow {
            agent_id: AGENT.into(),
            ability: version.ability,
            reach_digest: version.reach_digest,
            reach: version.reach,
            acts_allowed: version.acts,
            picks: cerebellum_permissions::ability_grants::Picks {
                apps: vec![],
                sites: vec![],
                stores: [(Token::Calendar.as_str().into(), vec!["second".into()])].into(),
            },
            granted_at_ms: 10,
            machine_uuid: None,
        },
    );
    assert_eq!(
        reply(&invoke_with_args(&planes, CALENDAR, "calendars.list", json!({}), true).await),
        json!({"ability":CALENDAR,"version":"1.0.0","action":"calendars.list","result":{"items":[]}}),
    );

    if revision.is_some() {
        seed(&install, row(&install, AGENT).0);
        let frame = invoke_with_args(&planes, ROOT, "sample.read", json!({}), true).await;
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
            let frame = invoke_with_args(&planes, name, "sample.read", json!({}), flow).await;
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
        assert!(grant_store(&install)
            .snapshot(AGENT, name)
            .unwrap()
            .row
            .is_none());
    }
    // The two prefetch-copy reads above were install verification, not use-time loads.
    assert_eq!(copy_store(&install).applied_loads.load(Relaxed), 0);
    assert_eq!(consent.opens(), 0);
    assert!(reports_queued(&install) == 0);
}
