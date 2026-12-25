//! What is told to Connected Devices, how often, and when it's quiet.

use std::time::Duration;

use super::super::outbox::Rest;
use super::*;
use crate::authorization::COMPOSE;

const SITE: &str = "https://www.example.com";

fn permission(number: u64) -> Permission {
    Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")])
}

#[tokio::test]
async fn an_answer_is_repeated_until_it_is_taken_over_and_then_never_again() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1).sign()).await.unwrap();
    desk.devices.takes.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(desk.grants.clear_fleet_outbox(false).await, Rest::Retry);
    }
    desk.devices.takes.store(true, Ordering::SeqCst);
    assert_eq!(
        desk.grants.clear_fleet_outbox(false).await,
        Rest::UntilWoken
    );
    let reports = desk.devices.calls_of(carrier::REPORT);
    assert_eq!(reports.len(), 3);
    let digest = desk.grants.shared_rows()[0].record().record_digest.clone();
    for (index, report) in reports.iter().enumerate() {
        assert_eq!(
            *report,
            json!({"record_id": id(1), "record_digest": digest, "seq": index + 1, "state": "applied"})
        );
    }
    let calls = desk.devices.calls.lock().unwrap().len();
    assert_eq!(
        desk.grants.clear_fleet_outbox(false).await,
        Rest::UntilWoken
    );
    assert_eq!(desk.devices.calls.lock().unwrap().len(), calls);
}

#[tokio::test]
async fn an_ordinary_day_needs_one_look_at_the_keys_and_no_timer() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1).sign()).await.unwrap();
    desk.grants.clear_fleet_outbox(false).await;
    desk.devices.calls.lock().unwrap().clear();
    desk.restart();
    assert_eq!(
        desk.grants.clear_fleet_outbox(false).await,
        Rest::UntilWoken
    );
    assert!(desk.allows(SITE, COMPOSE));
    // Once after each start, to learn which group this computer is in now.
    let calls = || desk.devices.calls.lock().unwrap().len();
    assert_eq!(desk.devices.calls_of(carrier::KEY_BOOK).len(), 1);
    assert_eq!(calls(), 1);
    desk.grants.clear_fleet_outbox(false).await;
    assert_eq!(calls(), 1);
}

/// Nobody delivers anything to a computer that has left its group, so no removal
/// can arrive there either.
#[tokio::test]
async fn a_start_learns_that_the_computer_has_left_its_group() {
    for group in [Value::Null, json!("fleet-two")] {
        let mut desk = Desk::ready().await;
        desk.deliver(&permission(1).sign()).await.unwrap();
        desk.deliver(
            &Permission::new(
                2,
                vec![signed_mail::sending(CEDAR, "ada@work.example", "anyone")],
            )
            .sign(),
        )
        .await
        .unwrap();
        desk.grants.clear_fleet_outbox(false).await;
        desk.restart();
        // Nobody answers at first.
        desk.devices.go_silent();
        assert_eq!(desk.grants.clear_fleet_outbox(false).await, Rest::Retry);
        assert!(desk.allows(SITE, COMPOSE));

        desk.devices.say(|book| book["fleet_id"] = group.clone());
        desk.grants.clear_fleet_outbox(false).await;
        assert!(!desk.allows(SITE, COMPOSE), "{group}");
        let emails = desk.rules.shared_rules().allows().await;
        assert!(emails.iter().all(|allow| allow.paused), "{group}");
        let looks = desk.devices.calls_of(carrier::KEY_BOOK).len();
        desk.grants.clear_fleet_outbox(false).await;
        assert_eq!(desk.devices.calls_of(carrier::KEY_BOOK).len(), looks);
        desk.restart();
        assert!(!desk.allows(SITE, COMPOSE), "{group}");
    }
}

#[tokio::test]
async fn a_computer_that_shares_nothing_asks_nobody_and_writes_nothing() {
    let desk = Desk::new();
    assert_eq!(
        desk.grants.clear_fleet_outbox(false).await,
        Rest::UntilWoken
    );
    assert!(desk.devices.calls.lock().unwrap().is_empty());
    assert!(!desk.file().exists() && !desk.mark().exists());
}

#[tokio::test(start_paused = true)]
async fn after_a_restore_it_asks_every_minute_until_it_has_caught_up() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1).sign()).await.unwrap();
    desk.grants.clear_fleet_outbox(false).await;
    std::fs::remove_file(desk.mark()).unwrap();
    desk.restart();
    let grants = desk.grants.clone();
    let outbox = tokio::spawn(async move { grants.run_fleet_outbox().await });
    for second in 0..150 {
        // What comes as the answer wakes the outbox and starts nothing anew.
        if second % 10 == 5 {
            desk.deliver(&permission(2 + second).sign()).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let asked = desk.devices.calls_of(carrier::RESYNC).len();
    assert!((2..=3).contains(&asked), "{asked}");
    desk.caught_up().await;
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), asked);
    assert!(desk.allows(SITE, COMPOSE));
    outbox.abort();
}

#[tokio::test(start_paused = true)]
async fn a_record_waits_for_the_keys_and_counts_when_they_can_be_read() {
    let desk = Desk::ready().await;
    desk.devices.go_silent();
    desk.deliver(&permission(1).sign()).await.unwrap();
    assert!(
        !desk.allows(SITE, COMPOSE),
        "nobody has checked the signature"
    );
    assert_eq!(
        desk.answer(1),
        Some(("waiting".into(), Some("guard_unavailable".into())))
    );
    let grants = desk.grants.clone();
    let outbox = tokio::spawn(async move { grants.run_fleet_outbox().await });
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!desk.allows(SITE, COMPOSE));
    desk.devices.say(|_| {});
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(desk.allows(SITE, COMPOSE));
    let last = desk.devices.calls_of(carrier::REPORT).pop().unwrap();
    assert_eq!(last["state"], "applied");
    let calls = desk.devices.calls.lock().unwrap().len();
    tokio::time::sleep(Duration::from_secs(3_600)).await;
    assert_eq!(desk.devices.calls.lock().unwrap().len(), calls);
    outbox.abort();
}

#[tokio::test]
async fn a_signature_of_an_unknown_phone_allows_nothing() {
    let desk = Desk::ready().await;
    let stranger = SigningKey::from_slice(&[8; 32]).unwrap();
    desk.deliver(&permission(1).sign_with(&stranger))
        .await
        .unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(
        desk.answer(1),
        Some(("waiting".into(), Some("signer_unknown".into())))
    );
    // The key book was read and doesn't know the phone, so asking again now
    // wouldn't help. Connected Devices delivers the record again once it does.
    assert_eq!(
        desk.grants.clear_fleet_outbox(false).await,
        Rest::UntilWoken
    );
}

/// Connected Devices keeps a record whose answer is `waiting`, and delivers it
/// again when its key book has changed.
#[tokio::test]
async fn a_removal_whose_signer_was_unknown_counts_when_it_is_delivered_again() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1).sign()).await.unwrap();
    desk.devices.say(|book| book["devices"] = json!([]));
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    desk.grants.clear_fleet_outbox(false).await;
    let report = desk.devices.calls_of(carrier::REPORT).pop().unwrap();
    assert_eq!(report["record_id"], id(20));
    assert_eq!(report["state"], "waiting");

    desk.devices.say(|_| {});
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.grants.clear_fleet_outbox(false).await;
    let reports = desk.devices.calls_of(carrier::REPORT);
    let applied = json!("applied");
    let of_the_removal = |report: &&Value| report["record_id"] == id(20);
    let last = reports.iter().rev().find(of_the_removal).unwrap();
    assert_eq!(last["state"], applied);
}

#[tokio::test(start_paused = true)]
async fn a_record_that_is_dated_ahead_counts_when_its_time_has_come() {
    let desk = Desk::ready().await;
    let mut ahead = permission(1);
    ahead.issued_at_ms = NOW + 10 * 60 * 1_000;
    desk.deliver(&ahead.sign()).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    let rest = desk.grants.clear_fleet_outbox(false).await;
    assert_eq!(rest, Rest::For(Duration::from_secs(5 * 60)));
    desk.clock.advance_ms(5 * 60 * 1_000);
    assert_eq!(desk.grants.clear_fleet_outbox(true).await, Rest::UntilWoken);
    assert!(desk.allows(SITE, COMPOSE));
}
