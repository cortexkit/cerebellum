//! What the lasting choice of the card about one email carries, and what becomes of its
//! signed answer. The sends themselves are tested where Mail's commands are.

use std::slice;

use super::super::email_card::{EnclosedMail, MailChoice};
use super::cards::{enclosed, read, rows_of, signed_by_the_phone};
use super::durable::block;
use super::signed_mail::sending;
use super::*;

const ADA: &str = "ada@work.example";
const BOSS: &str = "boss@acme.com";
const TO_BOSS: &str = "exact:boss@acme.com";

fn choice() -> MailChoice {
    MailChoice::new(CEDAR, "Ada@Work.example", "boss@ACME.com").unwrap()
}

async fn offered(desk: &Desk) -> Value {
    let computers = desk.grants.computers_to_offer().await.unwrap();
    let offer = desk.grants.offer_emails(&choice(), &computers).await;
    offer.unwrap()
}

async fn taken_in(desk: &Desk, containers: &[Vec<u8>]) -> EnclosedMail {
    let containers: Vec<_> = containers.iter().map(|one| enclosed(one)).collect();
    let choice = choice();
    let answer = desk.grants.take_in_mail_answer(&containers, Some(&choice));
    answer.await
}

async fn ids(desk: &Desk) -> Vec<String> {
    let allows = desk.rules.shared_rules().allows().await.into_iter();
    allows.map(|allow| allow.id).collect()
}

/// The record for exactly this sender and recipient, in the reader's own words.
#[tokio::test]
async fn the_choice_carries_one_row_that_every_computer_reads() {
    let desk = Desk::ready().await;
    let grant = offered(&desk).await;
    assert_eq!(
        grant["subject_names"],
        json!({"apple-mail:ada@work.example": "Apple Mail (ada@work.example)"})
    );
    assert_eq!(grant.as_object().unwrap().len(), 3);
    let (record, payload) = read(&grant);
    let row_key = format!("agent:{CEDAR}|connection:apple-mail:{ADA}|email:{TO_BOSS}");
    assert_eq!(rows_of(&payload), [(row_key, "send".to_owned())]);
    let expected = sending(CEDAR, ADA, TO_BOSS);
    assert_eq!(payload.rows()[0].actions(), expected.actions);
    assert_eq!(payload.rows()[0].resource(), expected.resource.as_ref());
    assert_eq!(payload.computers(), [HERE, ELSEWHERE]);
    assert_eq!(payload.expires_at_ms(), None);
    assert!(payload.replaces().is_empty());
    assert_eq!((&*record.fleet_id, &*record.issuer), (FLEET, "cerebellum"));
    // Nothing was saved for it.
    assert!(ids(&desk).await.is_empty());

    let there = Desk::elsewhere().await;
    for desk in [&desk, &there] {
        desk.deliver(&signed_by_the_phone(&grant)).await.unwrap();
        let allows = desk.rules.shared_rules().allows().await;
        assert_eq!(allows.len(), 1);
        assert_eq!((&*allows[0].sender, allows[0].paused), (ADA, false));
    }
}

#[test]
fn an_address_that_no_record_can_have_gets_no_choice() {
    let sender = |bytes: usize| {
        let domain = ["b", "c", "d"].map(|label| label.repeat(60)).join(".") + ".example";
        format!("{}@{domain}", "a".repeat(bytes - domain.len() - 1))
    };
    assert!(MailChoice::new(CEDAR, &sender(245), BOSS).is_some());
    for (sender, recipient) in [
        (sender(246).as_str(), BOSS),
        (ADA, "jörg@acme.com"),
        (ADA, "boss@10.0.0.1"),
        ("", BOSS),
    ] {
        let choice = MailChoice::new(CEDAR, sender, recipient);
        assert_eq!(choice, None, "{sender} to {recipient}");
    }
}

/// A record that also allows something else stays, or that would end with it.
#[tokio::test]
async fn only_a_record_for_exactly_the_same_is_replaced() {
    let desk = Desk::ready().await;
    for (number, rows) in [
        (1, vec![sending(CEDAR, ADA, TO_BOSS)]),
        (
            2,
            vec![
                sending(CEDAR, ADA, TO_BOSS),
                sending(CEDAR, "bo@work.example", TO_BOSS),
            ],
        ),
        (3, vec![sending(CEDAR, ADA, "domain:acme.com")]),
        (4, vec![sending("agent-marble", ADA, TO_BOSS)]),
    ] {
        desk.deliver(&Permission::new(number, rows).sign())
            .await
            .unwrap();
    }
    let (_, payload) = read(&offered(&desk).await);
    assert_eq!(payload.replaces(), [id(1)]);
}

#[tokio::test]
async fn only_the_one_container_for_this_choice_is_taken_in() {
    let desk = Desk::ready().await;
    let right = signed_by_the_phone(&offered(&desk).await);
    let permission = |rows| {
        let mut permission = Permission::new(77, rows);
        permission.issued_at_ms = NOW;
        permission.sign()
    };
    for (name, containers) in [
        (
            "another recipient",
            vec![permission(vec![sending(
                CEDAR,
                ADA,
                "exact:other@acme.com",
            )])],
        ),
        (
            "more recipients",
            vec![permission(vec![sending(CEDAR, ADA, "domain:acme.com")])],
        ),
        (
            "another sender",
            vec![permission(vec![sending(CEDAR, "bo@work.example", TO_BOSS)])],
        ),
        (
            "one more sender",
            vec![permission(vec![
                sending(CEDAR, ADA, TO_BOSS),
                sending(CEDAR, "bo@work.example", TO_BOSS),
            ])],
        ),
        (
            "another Fonso",
            vec![permission(vec![sending("agent-marble", ADA, TO_BOSS)])],
        ),
        (
            "a website",
            vec![permission(vec![site(CEDAR, EXAMPLE, "browse")])],
        ),
        ("two", vec![right.clone(), right.clone()]),
        ("none", vec![]),
    ] {
        assert_eq!(
            taken_in(&desk, &containers).await,
            EnclosedMail::Refused,
            "{name}"
        );
        assert!(ids(&desk).await.is_empty(), "{name}");
        assert!(desk.grants.shared_rows().is_empty(), "{name}");
    }
    // Nothing on the card could be signed.
    let answer = [enclosed(&right)];
    let unasked = desk.grants.take_in_mail_answer(&answer, None).await;
    assert_eq!(unasked, EnclosedMail::Refused);

    // The same answer twice acts once.
    let EnclosedMail::InForce(first) = taken_in(&desk, slice::from_ref(&right)).await else {
        panic!("it counts");
    };
    assert_eq!(first, ids(&desk).await);
    assert_eq!(
        taken_in(&desk, &[right]).await,
        EnclosedMail::InForce(first)
    );
    assert_eq!(ids(&desk).await.len(), 1);
}

/// It's the person's permission, but it can't be checked, saved or used at the moment.
#[tokio::test]
async fn a_right_container_that_cant_count_yet_counts_when_it_comes_again() {
    for case in ["no keys", "no room on the disk", "paused"] {
        let mut desk = Desk::ready().await;
        let container = signed_by_the_phone(&offered(&desk).await);
        let mut undo: Box<dyn FnOnce()> = Box::new(|| {});
        match case {
            "no keys" => {
                desk.devices.go_silent();
                desk.hear().await;
            }
            "no room on the disk" => undo = Box::new(block(&desk.file())),
            _ => {
                std::fs::remove_file(desk.mark()).unwrap();
                desk.restart();
                desk.hear().await;
            }
        }
        let taken = taken_in(&desk, slice::from_ref(&container)).await;
        assert_eq!(taken, EnclosedMail::Later, "{case}");
        let allows = desk.rules.shared_rules().allows().await;
        assert!(allows.iter().all(|allow| allow.paused), "{case}");
        undo();
        desk.devices.say(|_| {});
        desk.deliver(&container).await.unwrap();
        desk.caught_up().await;
        let allows = desk.rules.shared_rules().allows().await;
        assert_eq!(allows.len(), 1, "{case}");
        assert!(!allows[0].paused, "{case}");
    }
}

/// The person has taken it back before it came, or the Fonso is gone.
#[tokio::test]
async fn a_right_container_that_can_never_count_is_refused() {
    for deleted in [true, false] {
        let desk = Desk::ready().await;
        let grant = offered(&desk).await;
        let container = signed_by_the_phone(&grant);
        if deleted {
            desk.ended.insert(CEDAR);
        } else {
            let removal = removal_of(20, &read(&grant).0.id, NOW);
            desk.deliver(&removal).await.unwrap();
        }
        let taken = taken_in(&desk, &[container]).await;
        assert_eq!(taken, EnclosedMail::Refused, "{deleted}");
        assert!(ids(&desk).await.is_empty());
    }
}

/// Nobody waits for it any more, and the program doesn't know the card. Connected Devices
/// delivers it like every other.
#[tokio::test]
async fn a_signed_answer_counts_after_a_restart_once_it_is_delivered() {
    let mut desk = Desk::ready().await;
    let container = signed_by_the_phone(&offered(&desk).await);
    desk.restart();
    desk.deliver(&container).await.unwrap();
    desk.restart();
    assert_eq!(ids(&desk).await.len(), 1);
}

/// A removal from a computer whose clock is ahead would take a new permission away until
/// its date, so there is nothing to sign before that.
#[tokio::test]
async fn a_permission_that_would_count_only_later_isnt_offered() {
    let desk = Desk::ready().await;
    let key = format!("agent:{CEDAR}|connection:apple-mail:{ADA}|email:{TO_BOSS}");
    let ahead = desk.grants.now_ms() + 20 * 60 * 1_000;
    let removal = super::cards::stand_in::removal_by_row(9, &key, ahead);
    desk.deliver(&removal).await.unwrap();
    let computers = desk.grants.computers_to_offer().await.unwrap();
    let offer = desk.grants.offer_emails(&choice(), &computers).await;
    assert_eq!(offer, None);
    desk.clock.advance_ms(20 * 60 * 1_000);
    offered(&desk).await;
}
