//! When a pause after a restore, or after the computer was away from its group, ends:
//! only with a "caught up" on the route of Connected Devices that answers a question of
//! this start.

use super::*;
use crate::authorization::COMPOSE;
use crate::fleet_permissions::tests::durable::permission;
use crate::fleet_permissions::tests::{public_key, removal};

const SITE: &str = "https://www.example.com";

/// Two permissions, and the removal of the first one is lost with a restore.
pub(super) async fn restored() -> Desk {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let backup = std::fs::read(desk.file()).unwrap();
    desk.deliver(&removal(20, 1)).await.unwrap();
    std::fs::write(desk.file(), &backup).unwrap();
    desk.restart();
    desk
}

async fn says_caught_up(desk: &Desk) {
    desk.hear().await;
    let mut params = json!({"through": 7, "fleet_id": FLEET});
    if let Some(name) = desk.devices.last_question() {
        params["request"] = json!(name);
    }
    let (ty, reply) = super::operations::call(
        &super::operations::planes(desk),
        super::operations::route("callosum"),
        crate::fleet_permissions::operations::CAUGHT_UP,
        params,
    )
    .await;
    assert_eq!(ty, subc_protocol::FrameType::Response);
    assert_eq!(reply["result"], json!({}));
}

/// Connected Devices doesn't know of the restore before this start has asked: by its
/// own books this computer has everything, the lost removal included.
#[tokio::test(start_paused = true)]
async fn a_catch_up_that_this_start_didnt_ask_for_ends_no_pause() {
    let desk = restored().await;
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "it came before the outbox ran");

    // A question that nobody has taken over is none.
    let minute = std::time::Duration::from_secs(60);
    desk.devices.takes.store(false, Ordering::SeqCst);
    desk.run_outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "the question got lost");

    desk.devices.takes.store(true, Ordering::SeqCst);
    desk.run_outbox(false).await;
    let asked = desk.devices.calls_of(carrier::RESYNC).len();
    assert_eq!(asked, 1, "not again within a minute");
    tokio::time::advance(minute).await;
    desk.run_outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 2);

    desk.devices.go_silent();
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "nobody could read the keys");

    // Connected Devices was away, so the question from before counts no more.
    desk.devices.say(|_| {});
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "it can be from before that");
    tokio::time::advance(minute).await;
    desk.run_outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 3);
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

/// Only the empty reply says that everything will come.
#[tokio::test(start_paused = true)]
async fn a_question_that_was_answered_in_another_form_ends_no_pause() {
    let desk = restored().await;
    for other in [
        json!({"outcome": "refused"}),
        json!({"result": {}}),
        Value::Null,
    ] {
        *desk.devices.resync.lock().unwrap() = other.clone();
        desk.run_outbox(false).await;
        says_caught_up(&desk).await;
        assert!(!desk.allows(SITE, COMPOSE), "{other}");
        tokio::time::advance(std::time::Duration::from_secs(60)).await;
    }
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 3);
    *desk.devices.resync.lock().unwrap() = json!({});
    desk.run_outbox(false).await;
    says_caught_up(&desk).await;
    assert!(!desk.paused());
}

/// The computer leaves its group and comes back to it.
pub(super) async fn goes_away_and_comes_back(desk: &Desk) {
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    desk.devices.say(|_| {});
    desk.hear().await;
}

/// While it was away, nobody brought it the removals of its group.
#[tokio::test(start_paused = true)]
async fn a_computer_that_comes_back_to_its_group_waits_for_a_new_catch_up() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    goes_away_and_comes_back(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE));
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "nobody has asked since then");

    // It asks at once, also if it asked for something else less than a minute ago.
    desk.run_outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test(start_paused = true)]
async fn a_question_from_before_the_computer_was_away_answers_nothing() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.devices.slow.store(true, Ordering::SeqCst);
    tokio::join!(desk.ask_for_all(), goes_away_and_comes_back(&desk));
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE));
}

/// The disk was full just while the computer was away.
#[tokio::test(start_paused = true)]
async fn being_away_counts_although_it_couldnt_be_saved() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let unblock = block(&desk.file());
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    unblock();
    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(!desk.allows(SITE, COMPOSE));
    desk.run_outbox(false).await;
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

/// The same while the first look of a start couldn't be saved. The mark still fits then,
/// so nothing else would start the pause.
#[tokio::test]
async fn being_away_counts_before_the_first_look_of_a_start_was_saved() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.deliver(&Permission::new(2, vec![site("agent-marble", EXAMPLE, "browse")]).sign())
        .await
        .unwrap();
    // A Fonso that was deleted meanwhile gives the first look something to save.
    desk.ended.insert("agent-marble");
    let mut undo = None;
    desk.reopen(|file| {
        undo = Some(block(file));
        Box::new(|| {})
    });
    assert!(!desk.allows(SITE, COMPOSE));
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    undo.unwrap()();
    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(desk.opened());
    assert!(!desk.allows(SITE, COMPOSE), "a removal may be missing");
    desk.run_outbox(false).await;
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

/// The removal was acknowledged, so it doesn't come again. It has to count before
/// the permissions do.
#[tokio::test]
async fn a_removal_that_waits_for_the_keys_counts_in_the_step_that_ends_the_pause() {
    let desk = restored().await;
    desk.run_outbox(false).await;
    desk.devices.go_silent();
    desk.deliver(&removal(20, 1)).await.unwrap();
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(desk.grants.shared_rows().len(), 1, "nobody has checked it");

    desk.devices.say(|_| {});
    desk.caught_up().await;
    assert!(!desk.paused());
    assert!(desk.grants.shared_rows().is_empty());
    assert!(!desk.allows(SITE, COMPOSE));
}

/// Its answer is final, so nothing would ever end a pause that waits for it.
#[tokio::test]
async fn a_record_of_a_removed_device_doesnt_keep_the_pause_alive() {
    let desk = restored().await;
    desk.run_outbox(false).await;
    let old_phone = SigningKey::from_slice(&[8; 32]).unwrap();
    let public = public_key(&old_phone);
    desk.devices.say(|book| {
        book["devices"].as_array_mut().unwrap().push(json!({
            "fingerprint": fingerprint(&public),
            "public_key_b64url": URL_SAFE_NO_PAD.encode(&public),
            "registered_at_ms": 1,
            "removed_after": NOW,
        }));
    });
    let late = Permission::new(5, vec![site(CEDAR, EXAMPLE, "browse")]).sign_with(&old_phone);
    desk.deliver(&late).await.unwrap();
    assert_eq!(
        desk.answer(5),
        Some(("refused".into(), Some("signer_removed".into())))
    );
    desk.deliver(&permission(2)).await.unwrap();
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}
