//! A reply is only made while the list of signatures holds no text of another
//! email, because Mail can give the reply any signature of that list by itself.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::mail_leftovers;

const OLD: &str = "Alfonso temporary text 0f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516";
const NOT_CLEANED_UP: &str = "No draft was created and no email was sent in Apple Mail, because \
    Alfonso couldn't make sure that Mail's list of signatures holds no text of an earlier email. \
    Mail could have put that text into this email. Try again in a minute.";
const EARLIER: &str = "The text of an earlier email may still be in Mail's list of signatures, \
    under a name that begins with “Alfonso temporary text”. Alfonso removes it as soon as it can. \
    Tell the person, who can also delete it in Mail's settings under Signatures.";
/// Mail is asked, deletes the old text, and is asked again.
const CLEANED_UP: [Step; 4] = [Accounts, ListSignatures, DeleteSignature, ListAgain];

/// A Mail that gives each reply the last signature of the list.
fn choosing(hook: impl Fn(Step) -> Option<Change> + std::marker::Send + Sync + 'static) -> Fake {
    let mut fake = hooked(hook);
    fake.chooses_signatures = true;
    fake
}

#[tokio::test]
async fn an_old_text_is_deleted_before_the_reply_is_made() {
    let fake = choosing(|_| None);
    fake.add_signature(OLD);
    let rig = Replies::with(fake);
    assert_eq!(rig.approved().await["result"]["status"], "sent");
    assert_eq!(rig.fake.chosen(), Vec::<String>::new());
    let made = [&CLEANED_UP[..], &[DraftsBefore, MakeReply]].concat();
    assert_eq!(rig.fake.steps()[..6], made);
    assert_eq!(rig.fake.signatures(), Vec::<String>::new());
}

#[tokio::test]
async fn mail_command_c2_a_limit_after_reply_preparation_prevents_make_reply() {
    let store = Arc::new(std::sync::OnceLock::<Arc<AbilityGrants>>::new());
    let grants = Arc::clone(&store);
    let fake = hooked(move |step| {
        if step == DraftsBefore {
            grants
                .get()
                .unwrap()
                .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
                .unwrap();
        }
        None
    });
    let rig = Replies::with(fake);
    assert!(store.set(rig.grants()).is_ok());
    let body = rig.approved().await;
    assert_eq!(
        body["outcome"],
        crate::ability_grants::GuardRefusal::MailLimited.code(),
        "{body}"
    );
    assert!(body.get("residual_message").is_none());
    assert!(!rig.fake.steps().contains(&MakeReply));
}

#[tokio::test]
async fn an_old_text_that_stays_or_an_unanswered_question_keeps_mail_from_replying() {
    let still = format!("{NOT_CLEANED_UP} {EARLIER}");
    for (stage, message, steps) in [
        (DeleteSignature, &*still, 4),
        (ListAgain, &still, 4),
        (ListSignatures, NOT_CLEANED_UP, 2),
    ] {
        let fake = choosing(move |step| (step == stage).then_some(Change::LostReply));
        fake.add_signature(OLD);
        let rig = Replies::with(fake);
        let expected = json!({"outcome": "mail_failed", "message": message});
        assert_eq!(rig.approved().await, expected, "{stage:?}");
        assert_eq!(rig.fake.steps(), CLEANED_UP[..steps], "{stage:?}");
        assert_eq!(rig.fake.replied_to(), Vec::<u64>::new());
    }
}

/// It came into the list after the clean-up, for example from another device.
#[tokio::test]
async fn a_reply_with_the_text_of_another_email_never_gets_ours() {
    let fake = hooked(|step| (step == NameBefore).then_some(Change::ForeignText));
    let rig = Replies::with(fake);
    let expected = json!({
        "outcome": "content_mismatch", "cause": "content",
        "residual_message": true, "message": NOT_SENT,
    });
    assert_eq!(rig.approved().await, expected);
    let steps = rig.fake.steps();
    assert!(steps.ends_with(&[NameBefore, DeleteSignature, ListAgain]));
    assert_eq!(rig.fake.texts(), Vec::<String>::new());
    assert_eq!(rig.fake.signatures(), Vec::<String>::new());
}

#[tokio::test]
async fn the_persons_own_signature_on_the_reply_is_replaced() {
    let fake = choosing(|_| None);
    fake.add_signature("Work");
    let rig = Replies::with(fake);
    assert_eq!(rig.approved().await["result"]["status"], "sent");
    assert_eq!(rig.fake.chosen(), ["a signature's text"]);
    assert_eq!(rig.fake.texts(), [BODY]);
    assert_eq!(rig.fake.signatures(), ["Work"]);
}

/// Approve a reply while another call has its text in Mail, and return what the
/// Fonso gets once `end` has ended the waiting.
async fn waiting_reply(end: impl AsyncFnOnce(&Replies)) -> Value {
    let mut fake = Fake::default();
    // The card gets time only when enough is left for the reply after it.
    fake.time_for_a_call = Some(Duration::from_secs(300));
    let rig = Replies::with(fake);
    let shown = rig.shown().await;
    let other = rig.fake.clone();
    let _first = other.other_call();
    let users = rig.fake.lock_users();
    let mut outgoing = shown.choose("approve");
    tokio::time::timeout(HANG_GUARD, async {
        while rig.fake.lock_users() == users {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    end(&rig).await;
    let reply = receive(&mut outgoing).await;
    rig.assert_nothing_made();
    reply
}

#[tokio::test]
async fn a_reply_that_waits_too_long_for_another_calls_text_expires_unmade() {
    let reply = waiting_reply(async |_| {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(299)).await;
    });
    assert_eq!(reply.await, json!({"outcome": "expired"}));
}

#[tokio::test]
async fn a_withdrawal_reaches_a_reply_that_waits_for_another_calls_text() {
    let reply = waiting_reply(async |rig| change(&rig.grants(), None));
    assert_eq!(reply.await, json!({"outcome": "withdrawn"}));
}

#[tokio::test]
async fn a_withdrawal_during_the_clean_up_leaves_no_reply_in_mail() {
    for (stage, steps) in [(ListSignatures, 2), (DeleteSignature, 3), (ListAgain, 4)] {
        let grants: Arc<Mutex<Option<Arc<AbilityGrants>>>> = Arc::default();
        let known = Arc::clone(&grants);
        let fake = choosing(move |step| {
            if step == stage {
                change(known.lock().unwrap().as_ref().unwrap(), None);
            }
            None
        });
        fake.add_signature(OLD);
        let rig = Replies::with(fake);
        *grants.lock().unwrap() = Some(rig.grants());
        let reply = rig.approved().await;
        assert_eq!(reply["outcome"], "withdrawn", "{stage:?}: {reply}");
        assert!(reply.get("residual_message").is_none(), "{reply}");
        assert_eq!(rig.fake.steps(), CLEANED_UP[..steps], "{stage:?}");
    }
}

/// Mail names no signature during the whole reply, because it hasn't loaded them
/// yet. The note that an earlier run left must stay for the watch. When the
/// watch may not control Mail, `ck health` says so.
#[tokio::test]
async fn an_older_note_stays_and_the_missing_permission_is_named_after_a_reply() {
    let home = ScratchDir::new("mail-reply-note");
    let path = home.join("journal").join(mail_leftovers::FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, r#"{"version":1}"#).unwrap();
    let ended = Arc::new(AtomicBool::new(false));
    let now = Arc::clone(&ended);
    let fake = hooked(move |step| {
        let after = now.load(Ordering::SeqCst);
        match step {
            ListSignatures if after => Some(Change::Permission),
            ListSignatures | ListAgain => Some(Change::NotLoaded),
            _ => None,
        }
    });
    fake.add_signature(OLD);
    let rig = Replies::with_disk(fake, &home);
    let leftovers = &rig.f.planes.management.abilities.email_rules.leftovers;
    leftovers.connect(rig.fake.remover());
    assert_eq!(rig.approved().await["result"]["status"], "sent");
    assert!(path.exists(), "nobody knows of the old text now");
    assert_eq!(rig.fake.signatures(), [OLD]);

    ended.store(true, Ordering::SeqCst);
    leftovers.try_now();
    tokio::time::timeout(HANG_GUARD, async {
        while leftovers.health_message().map(|(message, _)| message)
            != Some(mail_leftovers::HEALTH_WITHOUT_PERMISSION)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the health report must name the permission");
}
