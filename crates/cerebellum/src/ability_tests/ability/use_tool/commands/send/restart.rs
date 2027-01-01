//! Apple Mail can make only so many messages for programs before it has to be
//! restarted. Its blocked worker threads tell how many it has made.

use super::{
    review::{filed, requester_approve, scripted_file},
    *,
};

const COMMANDS: [&str; 2] = ["create_draft", "send"];
pub(super) const NO_MORE_EMAILS: &str = "Apple Mail can't make more emails for programs until it's restarted. That's a fault of Apple Mail: each email costs it something that only a restart gives back. Nothing was drafted or sent. Ask the person to quit Apple Mail and open it again, then try again.";
const NO_MORE_ANSWERS: &str = "Apple Mail doesn't answer programs any more until it's restarted. Ask the person to quit Apple Mail and open it again.";

pub(super) fn restart_needed() -> Value {
    json!({"outcome": "mail_restart_needed", "message": NO_MORE_EMAILS})
}

async fn allowed(fake: &Fake) -> Fixture {
    let f = rig_for(fake, false);
    add(&f, Effect::Allow).await;
    f
}

async fn start_with_key(f: &Fixture, action: &str, key: &str) -> mpsc::Receiver<Frame> {
    let (writer, outgoing) = mpsc::channel(8);
    let frame = raw(CHANNEL, 7, command(action, SEND, "", Some(key)));
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    outgoing
}

async fn call(f: &Fixture, action: &str) -> Value {
    let mut outgoing = start_with_key(f, action, "restart-key").await;
    receive(&mut outgoing).await.1
}

#[tokio::test]
async fn an_email_is_only_made_while_mail_is_far_enough_from_its_limit() {
    for action in COMMANDS {
        for (readings, made) in [
            (&[47][..], true),
            (&[48, 48], false),
            (&[64], false),
            // Mail's own work can block many threads for a moment.
            (&[48, 30], true),
            (&[30, 61, 30], true),
            // The number rose after the first look.
            (&[30, 48], false),
        ] {
            let fake = Fake::default();
            fake.blocks(readings);
            let f = allowed(&fake).await;
            let reply = call(&f, action).await;
            let made_steps = fake.steps().contains(&Make);
            assert_eq!(made_steps, made, "{action} {readings:?}");
            if made {
                assert!(reply.get("outcome").is_none(), "{readings:?}: {reply}");
            } else {
                assert_eq!(reply, restart_needed(), "{action} {readings:?}");
                evidence(&fake, false, false);
            }
        }
    }
}

#[tokio::test]
async fn at_the_limit_nobody_is_asked_and_mail_gets_no_event() {
    let fake = Fake::default();
    fake.blocks(&[48]);
    let f = rig_for(&fake, true);
    assert_eq!(send(&f, SEND).await, restart_needed());
    assert_eq!(fake.steps(), []);
    assert_eq!(f.service.opens(), 0);
    assert_audit(&f, "mail_restart_needed", None).await;
}

#[tokio::test]
async fn a_limit_reached_behind_the_card_uses_the_answer_up_for_no_other_email() {
    let fake = Fake::default();
    fake.blocks(&[20, 48]);
    let f = rig_for(&fake, true);
    for (key, sent) in [("first", false), ("second", true)] {
        let (waiting, approval) = scripted_file(&f);
        let mut outgoing = start_with_key(&f, "send", key).await;
        // The same email gets a card of its own the second time.
        entered(waiting).await;
        let calls = f.service.calls();
        let (_, card) = calls.iter().rfind(|(method, _)| method == REQUEST).unwrap();
        if !sent {
            assert_eq!(*card, filed(&f));
        }
        assert_eq!(fake.readings_left(), 1, "read before the card");
        approval
            .send(requester_approve(card, "local-desktop.json"))
            .unwrap();
        let reply = receive(&mut outgoing).await.1;
        if sent {
            assert_eq!(reply["result"]["status"], "sent", "{reply}");
        } else {
            assert_eq!(reply, restart_needed());
            assert_eq!(fake.steps(), [Accounts]);
        }
        let rules = &f.planes.management.abilities.email_rules;
        assert_eq!(rules.open_review_count().await, 0);
        fake.blocks(&[20]);
    }
    let cards = f.service.methods().into_iter();
    assert_eq!(cards.filter(|method| method == REQUEST).count(), 2);
}

#[tokio::test]
async fn a_silent_mail_has_to_be_restarted_only_if_it_is_at_its_limit() {
    let failed = "No draft was created and no email was sent in Apple Mail.";
    for action in COMMANDS {
        let left = match action {
            "send" => NOT_SENT,
            _ => "The draft wasn't finished. An incomplete one may be in Drafts in Apple Mail.",
        };
        for (step, looks, otherwise) in [
            (Accounts, 1, failed),
            (ListSignatures, 2, order::NOT_CLEANED_UP),
            (Make, 2, left),
            (SetSubject, 2, left),
            (ReadBack, 2, left),
            (ReReadAccounts, 2, left),
        ] {
            for blocked in [Some(64), Some(5), None] {
                let fake = fake_at(step, Change::TimedOut);
                if let Some(blocked) = blocked {
                    let mut readings = vec![5; looks];
                    readings.push(blocked);
                    fake.blocks(&readings);
                }
                let f = allowed(&fake).await;
                let reply = call(&f, action).await;
                let begun = otherwise == left;
                let (outcome, message) = match blocked {
                    Some(64) if begun => {
                        ("mail_restart_needed", format!("{left} {NO_MORE_ANSWERS}"))
                    }
                    Some(64) => ("mail_restart_needed", NO_MORE_EMAILS.to_owned()),
                    _ => ("mail_failed", otherwise.to_owned()),
                };
                let mut expected = json!({"outcome": outcome, "message": message});
                if begun {
                    expected["residual_message"] = json!(true);
                }
                assert_eq!(reply, expected, "{action} at {step:?} with {blocked:?}");
            }
        }
    }
}

/// After the commit nobody knows what became of the email, whatever the reason.
#[tokio::test]
async fn a_send_without_an_answer_stays_uncertain_at_the_limit() {
    let fake = fake_at(Send, Change::TimedOut);
    fake.blocks(&[5, 5, 64]);
    let f = allowed(&fake).await;
    let reply = call(&f, "send").await;
    assert_eq!(reply["result"]["status"], "uncertain", "{reply}");
    evidence(&fake, true, true);
}
