//! The key book, as Connected Devices really sends it, and the watch that brings it.
//! The two files are recorded samples of it and stay byte for byte as they were
//! published.

use std::time::Duration;

use cortexkit_fleet_guard::cortexkit_fleet_records::KeyBook as _;

use super::*;
use crate::authorization::COMPOSE;

mod recovery;

const SAMPLES: &str = include_str!("../../../../cerebellum/tests/vectors/tap-key-v1/key-book.json");
const SHA256: &str = "fe5cca73fdf4d8ffe41a84dbe09a71d0889451e4b03073288ba543e27136422e";
const REMOVED: &str =
    include_str!("../../../../cerebellum/tests/vectors/key-book-removed-v2/cases.json");
const REMOVED_SHA256: &str = "084b8bc7695140d51a1411b2655def3745acf6ff3d35587455d24c7fb5d1fe9f";
const SITE: &str = "https://www.example.com";
const MINUTE: Duration = Duration::from_secs(60);

fn samples() -> Value {
    assert_eq!(fingerprint(SAMPLES.as_bytes()), SHA256);
    serde_json::from_str(SAMPLES).unwrap()
}

/// A computer that never shared anything, after this message.
async fn after(reply: &Value) -> Desk {
    let desk = Desk::new();
    let message = reply.to_string();
    desk.grants.take_key_book(message.as_bytes()).await;
    desk
}

fn book_of(desk: &Desk) -> Arc<CarrierBook> {
    Arc::clone(&desk.grants.fleet.records().book)
}

#[tokio::test]
async fn the_group_is_named_absent_or_not_said() {
    let samples = samples();
    let cases = samples["fleets"].as_array().unwrap();
    for (name, expected) in [
        ("the_vault_has_not_answered", None),
        ("no_group", Some(None)),
        ("in_a_group", Some(Some("fixture-fleet".to_owned()))),
    ] {
        let case = cases.iter().find(|case| case["name"] == name).unwrap();
        let desk = after(&case["reply"]).await;
        let computer = desk.grants.fleet.records().computer();
        assert_eq!(
            computer.map(|computer| computer.fleet_id),
            expected,
            "{name}"
        );
        assert!(
            !desk.file().exists(),
            "{name}: a message alone saves nothing"
        );
    }
}

#[tokio::test]
async fn a_computer_keeps_its_keys_after_it_was_unpaired() {
    let samples = samples();
    for case in samples["computers"].as_array().unwrap() {
        let desk = after(&case["reply"]).await;
        let named = desk.grants.fleet.records().computer_id.clone();
        assert_eq!(named.as_deref(), Some(HERE));
        let book = book_of(&desk);
        assert_eq!(book.computer(ELSEWHERE).len(), 1, "{}", case["name"]);
        assert!(book.computer(HERE).is_empty());
    }
}

/// A phone has two keys: one signs only after the person confirmed with their face,
/// finger or code, the other after a mere tap. A record of the second one must never
/// pass for one of the first.
#[tokio::test]
async fn a_key_that_signs_without_a_check_is_known_as_nothing_else() {
    let samples = samples();
    let mut taps = 0;
    for case in samples["cases"].as_array().unwrap() {
        let Some(reply) = case.get("reply") else {
            let desk = after(&case["error"]).await;
            assert_eq!(*book_of(&desk), CarrierBook::default());
            continue;
        };
        let desk = after(reply).await;
        assert!(desk.health().is_empty());
        let book = book_of(&desk);
        let first = reply["devices"][0]["fingerprint"].as_str().unwrap();
        assert_eq!(fingerprint(&book.device(first).unwrap().public_key), first);
        assert!(book.tap_device(first).is_none());
        for tap in reply["tap_devices"].as_array().into_iter().flatten() {
            let second = tap["fingerprint"].as_str().unwrap();
            assert!(book.device(second).is_none());
            assert!(book.tap_device(second).is_some());
            taps += 1;
        }
    }
    assert!(taps > 0);
}

/// What the module runs from its start to its stop.
pub(super) fn runs(desk: &Desk) -> tokio::task::JoinHandle<()> {
    let grants = desk.grants.clone();
    tokio::spawn(async move {
        tokio::join!(grants.run_fleet_outbox(), grants.run_key_book_watch());
    })
}

async fn a_while() {
    tokio::time::sleep(Duration::from_millis(100)).await;
}

async fn emails(desk: &Desk) -> usize {
    let allows = desk.rules.shared_rules().allows().await;
    allows.iter().filter(|allow| !allow.paused).count()
}

fn website(number: u64) -> Vec<u8> {
    Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]).sign()
}

fn email(number: u64) -> Vec<u8> {
    let row = signed_mail::sending(CEDAR, "ada@work.example", "anyone");
    Permission::new(number, vec![row]).sign()
}

/// The person removes this computer from their account and signs in to it again. Nobody
/// delivers anything to a computer without a group, so no removal can arrive there. Only
/// the watch says that the shared permissions have ended.
#[tokio::test(start_paused = true)]
async fn a_computer_removed_from_the_account_stops_counting_shared_permissions_at_once() {
    let recorded = recorded();
    // The made-up phone of the recording.
    let phone = SigningKey::from_slice(&[42; 32]).unwrap();
    let signed = |number: u64, row: RowInput| {
        let mut permission = Permission::new(number, vec![row]);
        permission.fleet_id = GROUP.into();
        permission.sign_with(&phone)
    };
    let website = signed(1, site(CEDAR, EXAMPLE, "browse"));
    let email = signed(2, signed_mail::sending(CEDAR, "ada@work.example", "anyone"));

    let mut desk = Desk::new();
    let running = runs(&desk);
    let says = |desk: &Desk, name: &str| {
        let case = recorded.iter().find(|case| case["name"] == name).unwrap();
        desk.devices.book.send_replace(Some(case["reply"].clone()));
    };
    let counts = async |desk: &Desk| (desk.allows(SITE, COMPOSE), emails(desk).await);
    says(&desk, "before_the_removal");
    a_while().await;
    desk.deliver(&website).await.unwrap();
    desk.deliver(&email).await.unwrap();
    // The outbox has asked for everything by now, as after every first start.
    a_while().await;
    desk.answered(GROUP).await;
    assert_eq!(counts(&desk).await, (true, 1));

    says(&desk, "removed");
    a_while().await;
    assert_eq!(counts(&desk).await, (false, 0));
    let refused = desk.deliver(&website).await.unwrap_err();
    assert_eq!(refused.code(), "no_current_fleet");

    says(&desk, "back_in_the_account");
    a_while().await;
    assert_eq!(counts(&desk).await, (false, 0), "removals may be missing");
    a_while().await;
    desk.answered(GROUP).await;
    assert_eq!(counts(&desk).await, (true, 1), "the records were kept");

    // Connected Devices versions without recovery support reject the hold
    // field even when its value is null.
    let questions = desk.devices.calls_of(carrier::RESYNC);
    assert!(questions.len() >= 2);
    for params in questions {
        assert_eq!(params.as_object().unwrap().len(), 1);
        assert!(params["request"].as_str().is_some_and(|id| !id.is_empty()));
    }

    // After a stop, too, and before anybody has said it again.
    says(&desk, "removed");
    a_while().await;
    running.abort();
    desk.devices.go_silent();
    desk.restart();
    assert_eq!(counts(&desk).await, (false, 0));
}

const GROUP: &str = "fixture-fleet";

fn recorded() -> Vec<Value> {
    assert_eq!(fingerprint(REMOVED.as_bytes()), REMOVED_SHA256);
    let recorded: Value = serde_json::from_str(REMOVED).unwrap();
    recorded["cases"].as_array().unwrap().clone()
}

/// The person removed the computer and signed in again while this module heard nothing:
/// it was stopped, or the watch was gone. The group is the same as before. Only the
/// changed `membership` says that removals may be missing.
#[tokio::test(start_paused = true)]
async fn a_return_that_nobody_saw_pauses_the_shared_permissions() {
    let recorded = recorded();
    let phone = SigningKey::from_slice(&[42; 32]).unwrap();
    let mut permission = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]);
    permission.fleet_id = GROUP.into();
    let website = permission.sign_with(&phone);
    for stopped in [true, false] {
        let mut desk = Desk::new();
        let mut running = runs(&desk);
        let says = |desk: &Desk, name: &str| {
            let case = recorded.iter().find(|case| case["name"] == name).unwrap();
            desk.devices.book.send_replace(Some(case["reply"].clone()));
        };
        says(&desk, "before_the_removal");
        a_while().await;
        desk.deliver(&website).await.unwrap();
        a_while().await;
        desk.answered(GROUP).await;
        assert!(desk.allows(SITE, COMPOSE));

        if stopped {
            running.abort();
            desk.restart();
            running = runs(&desk);
            a_while().await;
            assert!(desk.allows(SITE, COMPOSE), "still the same membership");
            running.abort();
            desk.restart();
            running = runs(&desk);
        }
        says(&desk, "back_in_the_account");
        a_while().await;
        assert!(!desk.allows(SITE, COMPOSE), "stopped: {stopped}");
        a_while().await;
        desk.answered(GROUP).await;
        assert!(desk.allows(SITE, COMPOSE), "stopped: {stopped}");
        running.abort();
    }
}

/// What the old group shared must not count beside the records of the new one.
#[tokio::test(start_paused = true)]
async fn a_computer_that_joins_another_group_stops_counting_what_the_old_one_shared() {
    let mut desk = Desk::ready().await;
    desk.deliver(&website(1)).await.unwrap();
    desk.deliver(&email(2)).await.unwrap();
    let running = runs(&desk);
    a_while().await;
    assert!(desk.allows(SITE, COMPOSE));
    assert_eq!(emails(&desk).await, 1);

    desk.devices
        .say(|book| book["fleet_id"] = json!("fleet-two"));
    a_while().await;
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(emails(&desk).await, 0);
    running.abort();
    desk.devices.go_silent();
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(emails(&desk).await, 0);
}

/// A message about another group comes only once. If the disk is full just then, the
/// permissions of the old one must not go on counting for ever.
#[tokio::test(start_paused = true)]
async fn a_message_that_couldnt_be_saved_is_looked_at_again() {
    let desk = Desk::ready().await;
    desk.deliver(&website(1)).await.unwrap();
    let running = runs(&desk);
    a_while().await;
    let unblock = super::durable::block(&desk.file());
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    // Long enough for the waits to have grown.
    tokio::time::sleep(40 * MINUTE).await;
    assert!(desk.allows(SITE, COMPOSE), "nothing changes without a save");
    let health = desk.health();
    assert_eq!(health.len(), 1, "{health:?}");
    assert!(health[0].contains("couldn't be saved"), "{health:?}");
    unblock();
    tokio::time::sleep(MINUTE).await;
    assert!(!desk.allows(SITE, COMPOSE));
    assert!(desk.health().is_empty());
    running.abort();
}

#[tokio::test(start_paused = true)]
async fn the_watch_ends_and_comes_back() {
    let desk = Desk::ready().await;
    desk.deliver(&website(1)).await.unwrap();
    let running = runs(&desk);
    a_while().await;
    let watches = || desk.devices.calls_of(carrier::KEY_BOOK).len();
    assert_eq!(watches(), 1);
    // While it's open, nothing asks again.
    tokio::time::sleep(60 * MINUTE).await;
    desk.devices
        .say(|book| book["devices"][0]["registered_at_ms"] = json!(2));
    a_while().await;
    assert_eq!(watches(), 1);

    desk.devices.go_silent();
    a_while().await;
    assert!(desk.allows(SITE, COMPOSE), "what was proven stays");
    let container = URL_SAFE_NO_PAD.encode(website(2));
    desk.grants.deliver_shared(&container).await.unwrap();
    let waits = Some(("waiting".into(), Some("guard_unavailable".into())));
    assert_eq!(desk.answer(2), waits, "nobody can check it now");

    // It tries again soon, then more and more rarely, but at least once a minute.
    tokio::time::sleep(20 * MINUTE).await;
    let tried = watches();
    assert!((20..30).contains(&tried), "{tried}");
    desk.devices.say(|_| {});
    tokio::time::sleep(MINUTE).await;
    assert_eq!(watches(), tried + 1);
    let reported = desk.devices.calls_of(carrier::REPORT);
    let last = reported.last().unwrap();
    assert_eq!(
        (&last["record_id"], &last["state"]),
        (&json!(id(2)), &json!("applied"))
    );

    // After a long one it's opened again without much delay.
    tokio::time::sleep(2 * MINUTE).await;
    desk.devices.go_silent();
    a_while().await;
    desk.devices.say(|_| {});
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(watches(), tried + 2);
    running.abort();
}

/// Meanwhile this computer hears of no removal and no "Don't allow", and nothing else
/// says so.
#[tokio::test(start_paused = true)]
async fn health_says_when_connected_devices_hasnt_answered_for_five_minutes() {
    let mut desk = Desk::ready().await;
    desk.deliver(&website(1)).await.unwrap();
    let mut running = runs(&desk);
    a_while().await;
    for start in ["while it runs", "from the start on"] {
        if start == "from the start on" {
            running.abort();
            desk.devices.go_silent();
            desk.restart();
            running = runs(&desk);
        }
        desk.devices.go_silent();
        tokio::time::sleep(4 * MINUTE).await;
        assert!(desk.health().is_empty(), "{start}");
        tokio::time::sleep(3 * MINUTE).await;
        assert_eq!(
            desk.health(),
            ["Connected Devices hasn't answered for a while, so this computer doesn't hear what you allow, don't allow or revoke on your other computers. If this lasts, restart Connected Devices."],
            "{start}"
        );
        desk.devices.say(|_| {});
        tokio::time::sleep(2 * MINUTE).await;
        assert!(desk.health().is_empty(), "{start}");
    }
    running.abort();

    // One that shares nothing misses nothing.
    let desk = Desk::ready().await;
    desk.devices.go_silent();
    let running = runs(&desk);
    tokio::time::sleep(20 * MINUTE).await;
    assert!(desk.health().is_empty());
    running.abort();
}

/// Connected Devices may send a device or a computer in a form of a later version. What
/// the others signed goes on counting.
#[tokio::test]
async fn health_says_when_a_device_cant_be_checked() {
    let desk = Desk::ready().await;
    for list in ["devices", "tap_devices", "computers"] {
        desk.devices.say(|book| {
            let rows = book[list].as_array_mut().unwrap();
            rows.push(json!({"fingerprint": "marble-phone", "box_id": "marble-desk"}));
        });
        desk.deliver(&website(1)).await.unwrap();
        assert!(desk.allows(SITE, COMPOSE), "{list}");
        let health = desk.health();
        assert_eq!(health.len(), 1, "{list}: {health:?}");
        assert!(
            health[0].contains("can't check what it signs"),
            "{health:?}"
        );
        assert!(health[0].contains("update Browser and Computer Use"));
        assert!(!health[0].contains("marble"), "{health:?}");
        desk.devices.say(|_| {});
        desk.hear().await;
        assert!(desk.health().is_empty(), "{list}");
    }
}

/// "No group" and "the vault hasn't answered yet" look alike to the library while no
/// group was ever known. Emails that a start holds back may leave only after the first.
#[tokio::test]
async fn a_start_without_the_file_waits_until_the_group_is_said() {
    let mut desk = Desk::ready().await;
    desk.deliver(&website(1)).await.unwrap();
    std::fs::remove_file(desk.file()).unwrap();
    desk.restart();
    desk.devices.say(|book| {
        book.as_object_mut().unwrap().remove("fleet_id");
    });
    desk.hear().await;
    let problem = desk.grants.fleet.unknown().unwrap();
    assert_eq!(problem.code(), "connected_devices_unavailable");
    assert_eq!(desk.health().len(), 1);
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    assert!(desk.grants.fleet.unknown().is_none());
    assert!(desk.health().is_empty());
}
