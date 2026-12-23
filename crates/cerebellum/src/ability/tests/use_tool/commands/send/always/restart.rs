//! Mail comes to its limit while the card with this answer is open.

use super::{super::restart::restart_needed, save::assert_nothing_happened, *};

#[tokio::test]
async fn a_mail_at_its_limit_saves_no_rule_and_the_next_email_asks_again() {
    let fake = Fake::sole_owner();
    fake.blocks(&[20, 48]);
    let f = rig_with(&fake);
    assert_eq!(reply_to_always(&f, TO_ZOE).await, restart_needed());
    assert!(rules(&f).await.is_empty());
    assert_nothing_happened(&f, &fake, "mail_restart_needed").await;
    assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);

    // After the restart the same email needs an answer of its own.
    fake.blocks(&[0]);
    let (waiting, approval) = scripted_file(&f);
    let (writer, mut outgoing) = mpsc::channel(8);
    let again = raw(CHANNEL, 8, command("send", TO_ZOE, "", Some("another-key")));
    crate::handle_frame_for_test(again, &writer, &f.planes)
        .await
        .unwrap();
    entered(waiting).await;
    let cards = f.service.methods().into_iter();
    assert_eq!(cards.filter(|method| method == REQUEST).count(), 2);
    drop(approval);
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    assert!(rules(&f).await.is_empty());
}

#[tokio::test]
async fn a_moment_with_many_blocked_threads_saves_the_rule_and_sends() {
    let fake = Fake::sole_owner();
    fake.blocks(&[20, 61, 20]);
    let f = rig_with(&fake);
    let reply = reply_to_always(&f, TO_ZOE).await;
    let sent = json!({"result": {"status": "sent"}, "rule_saved": true});
    assert_eq!(result_of(&reply), sent);
    assert_eq!(rules(&f).await.len(), 1);
}

#[tokio::test]
async fn a_mail_that_went_silent_behind_the_card_saves_no_rule() {
    let fake = change_at_pass(ReReadAccounts, 1, Change::TimedOut);
    fake.blocks(&[30, 64]);
    let f = rig_with(&fake);
    assert_eq!(reply_to_always(&f, TO_ZOE).await, restart_needed());
    assert!(rules(&f).await.is_empty());
    assert_nothing_happened(&f, &fake, "mail_restart_needed").await;
}
