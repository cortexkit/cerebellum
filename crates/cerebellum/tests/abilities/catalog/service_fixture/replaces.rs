use std::sync::Arc;

use serde_json::{json, Value};
use subc_protocol::FrameType;

use super::Home;
use cerebellum::{
    for_tests::abilities::{
        catalog::{bind, call, entorhinal},
        short_browser_planes,
    },
    HealthState,
};
use cerebellum_ability_service::ability_catalog::reconcile::tests::{
    active, copy_store, publish_fixture, run, ROOT,
};
use cerebellum_ability_service::ability_catalog::{CHECK, SERVICE};
use cerebellum_permissions::ability_catalog::test_packages::{digest, Catalog, Fixture};

const NEW_VERSION: &str = "1.1.0";

enum Replacement {
    Exact,
    Missing,
    Mismatched,
}

async fn checked_update(
    edit: impl FnOnce(&mut Fixture),
    replacement: Replacement,
    corrupt_installed_copy: bool,
) -> Value {
    let home = Home::new();
    let install = home.load();
    let (old, old_pin) = publish_fixture(Fixture::new(), ROOT, "1.0.0", "old", true);
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&old_pin), vec![old]),
        "old",
    )
    .await
    .unwrap();
    if corrupt_installed_copy {
        std::fs::write(
            home.copy(&old_pin).join("ability.json"),
            b"not the verified installed ability",
        )
        .unwrap();
    }

    let mut fixture = Fixture::new();
    fixture.ability["version"] = json!(NEW_VERSION);
    fixture.ck["version"] = json!(NEW_VERSION);
    edit(&mut fixture);
    let package = fixture.publish();
    let mut pin = package.pin.clone();
    match replacement {
        Replacement::Exact => pin["replaces"] = old_pin.clone(),
        Replacement::Missing => {}
        Replacement::Mismatched => {
            let mut wrong = old_pin.clone();
            wrong["archive_sha256"] = json!(digest(b"not the installed archive"));
            pin["replaces"] = wrong;
        }
    }

    let consumer = Arc::new(
        cerebellum_ability_service::for_tests::catalog::consumer_with(
            Arc::new(Catalog::new(vec![package])),
            Some(copy_store(&install)),
            Some(Arc::clone(&install)),
            Arc::default(),
        ),
    );
    let mut planes = short_browser_planes(Arc::new(HealthState::default()));
    cerebellum::for_tests::abilities::install_catalog(&mut planes, consumer);
    let (kind, body) = bind(&planes, Some(entorhinal()), SERVICE).await;
    assert_eq!(kind, FrameType::Response, "{body}");
    let (kind, reply) = call(&planes, CHECK, std::slice::from_ref(&pin)).await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    assert_eq!(reply["result"]["ok"], true, "{reply}");
    reply["result"].clone()
}

fn assert_asks(reply: &Value, expected: bool) {
    assert!(reply.get("facts").is_none(), "{reply}");
    assert_eq!(
        reply["package_asks"],
        json!([{"package": ROOT, "version": NEW_VERSION, "asks": expected}]),
        "{reply}"
    );
}

fn change_guide_and_code(fixture: &mut Fixture) {
    // An empty-name custom section is valid Wasm and changes only the module bytes.
    fixture.module.extend_from_slice(&[0, 1, 0]);
    fixture.set_guide(b"# Revised guide\n\nOperations: sample.read\n");
}

#[tokio::test]
async fn identical_security_surface_gives_asks_false_without_changing_the_review_digest() {
    let safe = checked_update(change_guide_and_code, Replacement::Exact, false).await;
    assert_asks(&safe, false);
    let missing = checked_update(change_guide_and_code, Replacement::Missing, false).await;
    assert_asks(&missing, true);
    assert_eq!(safe["card_facts"], missing["card_facts"]);
    assert_eq!(safe["card_section"], missing["card_section"]);
    let without_asks = |reply: &Value| {
        let mut reply = reply.clone();
        reply
            .as_object_mut()
            .unwrap()
            .remove("package_asks")
            .unwrap();
        serde_json::to_vec(&reply).unwrap()
    };
    assert_eq!(without_asks(&safe), without_asks(&missing));
}

#[tokio::test]
async fn changed_reach_does_not_give_asks_false() {
    let reply = checked_update(
        |fixture| {
            fixture.ability["reach"]["sites"]
                .as_array_mut()
                .unwrap()
                .push(json!("https://example.org"));
        },
        Replacement::Exact,
        false,
    )
    .await;
    assert_asks(&reply, true);
}

#[tokio::test]
async fn changed_acts_does_not_give_asks_false() {
    let reply = checked_update(
        |fixture| {
            fixture.ability["operations"][0]["acts"] = json!(true);
            fixture.ck["body"]["ability"]["actions"] = json!({"reads": 0, "acts": 1});
        },
        Replacement::Exact,
        false,
    )
    .await;
    assert_asks(&reply, true);
}

#[tokio::test]
async fn changed_codemode_namespace_does_not_give_asks_false() {
    let reply = checked_update(
        |fixture| fixture.ck["body"]["ability"]["namespace"] = json!("changed_namespace"),
        Replacement::Exact,
        false,
    )
    .await;
    assert_asks(&reply, true);
}

#[tokio::test]
async fn changed_platforms_does_not_give_asks_false() {
    let reply = checked_update(
        |fixture| {
            fixture.ability["platforms"] = json!(["linux"]);
            fixture.ck["body"]["ability"]["platforms"] = json!(["linux"]);
        },
        Replacement::Exact,
        false,
    )
    .await;
    assert_asks(&reply, true);
}

#[tokio::test]
async fn changed_app_command_does_not_give_asks_false() {
    let reply = checked_update(
        |fixture| fixture.ability["reach"]["apps"][0]["windows"]["exe"] = json!("changed.exe"),
        Replacement::Exact,
        false,
    )
    .await;
    assert_asks(&reply, true);
}

#[tokio::test]
async fn missing_replaces_does_not_give_asks_false() {
    let reply = checked_update(|_| {}, Replacement::Missing, false).await;
    assert_asks(&reply, true);
}

#[tokio::test]
async fn replaces_pin_that_does_not_match_the_installed_copy_does_not_give_asks_false() {
    let reply = checked_update(|_| {}, Replacement::Mismatched, false).await;
    assert_asks(&reply, true);
}

#[tokio::test]
async fn installed_copy_that_fails_verification_does_not_give_asks_false() {
    let reply = checked_update(|_| {}, Replacement::Exact, true).await;
    assert_asks(&reply, true);
}
