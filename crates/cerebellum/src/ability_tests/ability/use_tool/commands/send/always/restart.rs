//! Mail comes to its limit while the card with this answer is open.

use super::{
    super::{by_itself::Office, restart::restart_needed},
    save::assert_nothing_happened,
    *,
};

#[tokio::test]
async fn a_mail_at_its_limit_saves_no_rule_and_the_next_email_asks_again() {
    let fake = Fake::sole_owner();
    fake.blocks(&[20, 48]);
    let f = rig_with(&fake);
    assert_eq!(reply_to_always(&f, TO_ZOE).await, restart_needed());
    assert!(rules(&f).await.is_empty());
    assert_nothing_happened(&f, &fake, "mail_restart_needed").await;
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );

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

/// Alfonso restarts Mail between the answer and the save, and the answer still
/// counts for both.
#[tokio::test]
async fn a_restart_behind_the_answer_saves_the_rule_once_and_sends() {
    let fake = Fake::sole_owner();
    let f = rig_with(&fake);
    let office = Office::in_fixture(f, fake, |_| {}, |_| {});
    let reply = reply_to_always(&office.f, TO_ZOE).await;
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!(reply["rule_saved"], true, "{reply}");
    assert_eq!(rules(&office.f).await.len(), 1);
    assert_eq!(office.desk.asked_to_quit(), 1);
    let steps = office.fake.steps();
    assert_eq!(steps.iter().filter(|step| **step == Make).count(), 1);
    // The card was answered and isn't withdrawn.
    let methods = office.f.service.methods();
    assert!(methods.iter().all(|method| method != WITHDRAW));
}

/// A change of the rules for this account withdraws the card, also when its
/// answer still waits to be applied.
#[tokio::test]
async fn an_answer_whose_card_was_withdrawn_leaves_mail_open() {
    let (fake, entering, release) = pause_at_pass(ReReadAccounts, 1);
    let f = rig_with(&fake);
    let office = Office::in_fixture(f, fake, |_| {}, |_| {});
    let asked = ask(&office.f, TO_ZOE).await;
    let record = always(&asked.card, "local-desktop.json");
    let (_writer, mut outgoing) = asked.answer(record);
    tokio::time::timeout(HANG_GUARD, entering.notified())
        .await
        .unwrap();
    let elsewhere = RecipientScope::parse("exact", Some("else@example.org")).unwrap();
    let other = add_for(&office.f, Effect::Allow, &elsewhere).await;
    release.send(()).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    assert_eq!(office.desk.asked_to_quit(), 0);
    let saved = rules(&office.f).await.into_iter().map(|rule| rule.rule_id);
    assert_eq!(saved.collect::<Vec<_>>(), [other]);
}
