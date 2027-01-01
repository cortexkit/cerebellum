//! Nothing is made in Mail while the list of signatures may hold the text of
//! another email, because Mail can give a new message any signature of that list
//! by itself.

use super::{leftovers::Module, *};
use cerebellum_ability_service::for_tests::mail_commands::OTHER_CALLS_SIGNATURE;
use std::sync::atomic::AtomicBool;

const COMMANDS: [&str; 2] = ["create_draft", "send"];
const OLD: &str = "Alfonso temporary text 0f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516";
pub(super) const NOT_CLEANED_UP: &str =
    "No draft was created and no email was sent in Apple Mail, \
    because Alfonso couldn't make sure that Mail's list of signatures holds no text of an earlier \
    email. Mail could have put that text into this email. Try again in a minute.";
const EARLIER: &str = "The text of an earlier email may still be in Mail's list of signatures, \
    under a name that begins with “Alfonso temporary text”. Alfonso removes it as soon as it can. \
    Tell the person, who can also delete it in Mail's settings under Signatures.";
/// Mail is asked, deletes the old text, and is asked again.
const CLEANED_UP: [Step; 4] = [Accounts, ListSignatures, DeleteSignature, ListAgain];

fn status(action: &str) -> &'static str {
    match action {
        "send" => "sent",
        _ => "created",
    }
}

async fn allowed(fake: &Fake) -> Fixture {
    let f = rig_for(fake, false);
    add(&f, Effect::Allow).await;
    f
}

async fn call(f: &Fixture, action: &str) -> Value {
    wire_call(f, command(action, SEND, "", Some("order")))
        .await
        .1
}

async fn begin(f: &Fixture, action: &str, corr: u64) -> mpsc::Receiver<Frame> {
    let (writer, outgoing) = mpsc::channel(8);
    let key = format!("order-{corr}");
    let frame = raw(CHANNEL, corr, command(action, SEND, "", Some(&key)));
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    outgoing
}

/// A Mail that gives each new message the last signature of the list.
fn choosing(hook: impl Fn(Step) -> Option<Change> + std::marker::Send + Sync + 'static) -> Fake {
    let mut fake = Fake::default();
    fake.chooses_signatures = true;
    fake.hook = Some(Arc::new(hook));
    fake
}

#[tokio::test]
async fn an_old_text_is_deleted_before_the_message_is_made() {
    for action in COMMANDS {
        let fake = choosing(|_| None);
        fake.add_signature(OLD);
        let f = allowed(&fake).await;
        let reply = call(&f, action).await;
        assert_eq!(reply["result"]["status"], status(action), "{reply}");
        assert_eq!(fake.chosen(), Vec::<String>::new());
        assert_eq!(fake.steps()[..5], [&CLEANED_UP[..], &[Make]].concat());
        assert_eq!(fake.signatures(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn an_old_text_that_stays_or_an_unanswered_question_keeps_mail_from_making_anything() {
    let still = format!("{NOT_CLEANED_UP} {EARLIER}");
    for action in COMMANDS {
        for (stage, change, message, steps) in [
            (DeleteSignature, Change::LostReply, &*still, &CLEANED_UP[..]),
            (DeleteSignature, Change::ObjectGone, &still, &CLEANED_UP),
            (ListAgain, Change::TimedOut, &still, &CLEANED_UP),
            // Mail answers, but that took all the time for the clean-up.
            (
                ListSignatures,
                Change::Spend(Duration::MAX),
                &still,
                &CLEANED_UP[..2],
            ),
            (
                ListSignatures,
                Change::TimedOut,
                NOT_CLEANED_UP,
                &CLEANED_UP[..2],
            ),
        ] {
            let fake = choosing(move |step| (step == stage).then_some(change));
            fake.add_signature(OLD);
            let f = allowed(&fake).await;
            let reply = call(&f, action).await;
            let expected = json!({"outcome": "mail_failed", "message": message});
            assert_eq!(reply, expected, "{action} at {stage:?}");
            assert_eq!(fake.steps(), steps, "{action} at {stage:?}");
            evidence(&fake, false, false);
        }
    }
}

#[tokio::test]
async fn why_mail_cant_be_asked_is_said_and_nothing_is_made() {
    for action in COMMANDS {
        for (change, outcome) in [
            (Change::NotRunning, "mail_not_running"),
            (Change::Identity, "mail_identity_refused"),
            (Change::Permission, "automation_permission_required"),
        ] {
            let fake = choosing(move |step| (step == ListSignatures).then_some(change));
            let f = allowed(&fake).await;
            let reply = call(&f, action).await;
            assert_eq!(reply["outcome"], outcome, "{reply}");
            assert!(reply.get("residual_message").is_none(), "{reply}");
            assert_eq!(fake.steps(), [Accounts, ListSignatures]);
        }
    }
}

/// It came into the list after the clean-up, for example from another device.
#[tokio::test]
async fn a_message_with_the_text_of_another_email_never_gets_ours() {
    for action in COMMANDS {
        let fake = fake_at(NameBefore, Change::ForeignText);
        let f = allowed(&fake).await;
        let reply = call(&f, action).await;
        assert_eq!(reply["outcome"], "content_mismatch", "{reply}");
        assert_eq!(reply["cause"], "content");
        assert_eq!(reply["residual_message"], true);
        let steps = fake.steps();
        assert!(steps.ends_with(&[NameBefore, DeleteSignature, ListAgain]));
        assert_eq!(fake.texts(), Vec::<String>::new());
        assert_eq!(fake.signatures(), Vec::<String>::new());
        evidence(&fake, false, false);
    }
}

#[tokio::test]
async fn the_persons_own_signature_on_the_new_message_is_replaced() {
    for action in COMMANDS {
        let fake = choosing(|_| None);
        fake.add_signature("Work");
        let f = allowed(&fake).await;
        let reply = call(&f, action).await;
        assert_eq!(reply["result"]["status"], status(action), "{reply}");
        assert_eq!(fake.chosen(), ["a signature's text"]);
        assert_eq!(fake.texts(), ["private-body-marker\n日本語\n"]);
        assert_eq!(fake.signatures(), ["Work"]);
    }
}

#[tokio::test]
async fn a_second_call_makes_its_message_only_when_the_first_ones_text_is_gone() {
    for action in COMMANDS {
        let (mut fake, entered, release) = pause_at(ReadSignature);
        fake.chooses_signatures = true;
        let f = allowed(&fake).await;
        let mut first = begin(&f, "send", 7).await;
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        assert_eq!(fake.signatures().len(), 1);
        let steps = fake.steps();
        let mut second = begin(&f, action, 8).await;
        // The first call stands still, so the next step is the second one's.
        tokio::time::timeout(HANG_GUARD, async {
            while fake.steps().len() == steps.len() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        // Long enough for a call that doesn't wait to go on.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fake.steps(), [&steps[..], &[Accounts]].concat());
        release.send(()).unwrap();
        release.send(()).unwrap();
        assert_eq!(receive(&mut first).await.1["result"]["status"], "sent");
        let reply = receive(&mut second).await.1;
        assert_eq!(reply["result"]["status"], status(action), "{reply}");
        assert_eq!(fake.chosen(), Vec::<String>::new());
        assert_eq!(fake.signatures(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_second_call_that_waits_too_long_expires_and_leaves_nothing() {
    for action in COMMANDS {
        let mut fake = Fake::default();
        fake.time_for_a_call = Some(Duration::from_secs(3));
        let f = allowed(&fake).await;
        let _first = fake.other_call();
        let started = Instant::now();
        let reply = call(&f, action).await;
        assert_eq!(reply, json!({"outcome": "expired"}), "{action}");
        // It stops when Make and the commit would no longer fit.
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(1_300), "{waited:?}");
        assert!(waited < Duration::from_secs(3), "{waited:?}");
        assert_eq!(fake.steps(), [Accounts]);
        evidence(&fake, false, false);
    }
}

#[tokio::test]
async fn a_withdrawal_during_the_clean_up_leaves_nothing_in_mail() {
    for action in COMMANDS {
        for (stage, steps) in [(ListSignatures, 2), (DeleteSignature, 3), (ListAgain, 4)] {
            let mut fake = Fake::default();
            let mut f = rig_for(&fake, false);
            let store = Arc::clone(
                f.planes
                    .management
                    .abilities
                    .ability_grants
                    .as_ref()
                    .unwrap(),
            );
            fake.chooses_signatures = true;
            fake.hook = Some(Arc::new(move |step| {
                if step == stage {
                    store.revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
                }
                None
            }));
            fake.add_signature(OLD);
            with_adapter(&mut f, fake.driver());
            add(&f, Effect::Allow).await;
            let reply = call(&f, action).await;
            assert_eq!(reply["outcome"], "withdrawn", "{action} at {stage:?}");
            assert!(reply.get("residual_message").is_none(), "{reply}");
            assert_eq!(fake.steps(), CLEANED_UP[..steps], "{action} at {stage:?}");
            evidence(&fake, false, false);
        }
    }
}

/// Mail names no signature during the whole call, because it hasn't loaded them
/// yet. Only the watch, which asks twice, may believe that.
#[tokio::test(start_paused = true)]
async fn an_older_note_survives_a_call_to_which_mail_names_no_signature() {
    for action in COMMANDS {
        let loaded = Arc::new(AtomicBool::new(false));
        let mut fake = Fake::default();
        let now = Arc::clone(&loaded);
        fake.hook = Some(Arc::new(move |step| {
            let asked = matches!(step, ListSignatures | ListAgain);
            (asked && !now.load(Ordering::SeqCst)).then_some(Change::NotLoaded)
        }));
        let module = Module::after_a_crash(&fake).await;
        let reply = module.call(action).await;
        assert_eq!(reply["result"]["status"], status(action), "{reply}");
        assert_eq!(fake.signatures(), [OLD]);
        assert!(module.note().is_some(), "{action}: nobody knows of it now");
        assert!(module.health_says_so());
        loaded.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(11)).await;
        assert_eq!(fake.signatures(), Vec::<String>::new());
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(module.note(), None);
        assert!(!module.health_says_so());
    }
}

#[test]
fn the_other_calls_signature_has_the_name_of_a_temporary_one() {
    let digits = |name: &str| name.replace(|digit: char| digit.is_ascii_hexdigit(), "0");
    assert_eq!(digits(OTHER_CALLS_SIGNATURE), digits(OLD));
}
