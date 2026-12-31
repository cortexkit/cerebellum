//! The service takes over the restore note before the shared permissions reopen.

use std::future::ready;
use std::path::PathBuf;

use serde_json::Value;

use crate::email_rules::{matching::Path as Way, Effect, RecipientScope};
use crate::fleet_permissions::tests::{
    durable::block,
    mail::{cutoff, email_to, here, local, no, scope, strings, Verdict::*, ADA, BOSS},
    signed_mail::one,
    Desk, CEDAR,
};
use crate::grant_revokes::FirstDrain;

#[test]
fn w11_restoring_any_entry_removes_the_mail_list_mark() {
    let home = cortexkit_test_support::ScratchDir::new("restored-mail-list");
    let root = home.path();
    let path = root.join(crate::ability_grants::mail_limit::MailListMark::FILE);
    std::fs::write(
        &path,
        br#"{"version":1,"machine":"desk","group":"one","membership":"member"}"#,
    )
    .unwrap();
    super::take_over(root, 0).unwrap();
    assert!(path.exists());
    std::fs::write(root.join(super::NOTE), br#"{"entries":[]}"#).unwrap();
    super::take_over(root, 0).unwrap();
    assert!(!path.exists());
    assert!(!super::waits(root));
}

fn restored(desk: &mut Desk) -> PathBuf {
    let folder = desk.restoring(super::waits);
    std::fs::write(folder.join(super::NOTE), b"{}").unwrap();
    super::take_over(folder, 0).unwrap();
    assert!(!super::waits(folder));
    folder
        .join("journal")
        .join(crate::fleet_permissions::RESTORED)
}

#[tokio::test]
async fn a_restore_note_holds_mail_rules_from_before_any_shared_history() {
    let mut desk = Desk::new();
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    let backup = std::fs::read(desk.rules_file()).unwrap();
    desk.caught_up().await;
    let boss = no(9, one(CEDAR), "exact:boss@acme.com").sign();
    desk.deliver(&boss).await.unwrap();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);

    std::fs::write(desk.rules_file(), backup).unwrap();
    std::fs::remove_file(desk.mark()).unwrap();
    std::fs::remove_file(desk.file()).unwrap();
    let note = restored(&mut desk);
    desk.devices.go_silent();
    desk.restart();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    assert!(note.exists());

    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(!note.exists());
    assert!(desk.file().exists());
    desk.restart();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.hear().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.deliver(&boss).await.unwrap();
    desk.caught_up().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
}

#[tokio::test]
async fn a_restore_note_survives_a_stop_after_the_pause_is_saved() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let mut desk = Desk::ready().await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    let before = std::fs::read(desk.file()).unwrap();
    let note = restored(&mut desk);

    desk.reopen(|file| Box::new(block(file)));
    assert!(note.exists());
    assert_eq!(std::fs::read(desk.file()).unwrap(), before);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);

    let stopped = catch_unwind(AssertUnwindSafe(|| {
        desk.stop_after_save();
    }));
    let reason = stopped.unwrap_err();
    assert_eq!(
        reason.downcast_ref::<&str>(),
        Some(&"stopped after saving fleet records")
    );
    assert_ne!(std::fs::read(desk.file()).unwrap(), before);
    assert!(note.exists());

    desk.restart();
    assert!(!note.exists());
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.hear().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.caught_up().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
}

#[tokio::test(start_paused = true)]
async fn a_restore_note_waits_for_explicit_no_group_then_local_mail_rules_count() {
    for saved in [false, true] {
        let mut desk = if saved {
            Desk::ready().await
        } else {
            Desk::new()
        };
        local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
        let no_group = |book: &mut Value| book["fleet_id"] = Value::Null;
        if saved {
            desk.devices.say(no_group);
            desk.hear().await;
        }
        let note = restored(&mut desk);
        desk.devices.go_silent();
        desk.restart();
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
        assert!(note.exists());

        desk.hear().await;
        tokio::time::advance(std::time::Duration::from_secs(3_600)).await;
        desk.hear().await;
        assert!(desk
            .health()
            .iter()
            .any(|message| message.starts_with("Connected Devices hasn't answered")));
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);

        desk.devices.say(no_group);
        desk.hear().await;
        assert!(!note.exists());
        assert_eq!(desk.file().exists(), saved);
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    }
}

/// The person has seen this one email, so a rule that may be out of date has no part
/// in it.
#[tokio::test]
async fn an_email_that_the_person_approves_on_its_card_goes_during_the_pause() {
    for restored_without_group in [false, true] {
        let mut desk = if restored_without_group {
            Desk::new()
        } else {
            Desk::ready().await
        };
        local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
        if restored_without_group {
            restored(&mut desk);
        } else {
            std::fs::remove_file(desk.mark()).unwrap();
        }
        desk.restart();
        let to = strings(&[BOSS]);
        let scope = scope(CEDAR, ADA, &to);
        let drain = FirstDrain::default();
        let evaluated = desk
            .rules
            .evaluate(scope, || ready(Some(here())), &drain, cutoff());
        let evaluation = evaluated.await.unwrap();
        let Way::Review(review) = &evaluation.path else {
            panic!("the person must be asked");
        };
        desk.rules.approve(review, cutoff()).await.unwrap();
        let rules = desk.rules.lock_commit_rules(cutoff()).await.unwrap();
        let marked = rules
            .authorize(scope, &evaluation, Some(&here()), &drain)
            .unwrap();
        assert!(rules.authorize_issue(scope, &marked, Some(&here())).is_ok());
    }
}
