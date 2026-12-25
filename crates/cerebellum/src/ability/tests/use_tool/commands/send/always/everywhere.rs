//! The same answer as a permission for all of the person's computers, signed by their
//! phone. No rule of this computer is written then, and the email needs every check that
//! it needs with a rule.

use super::{
    offer::{fixed, preview, two_buttons},
    save::assert_nothing_happened,
    *,
};
use crate::cingulate_client::wire::CONSENT_GET;
use crate::fleet_permissions::tests::signed_mail::{one, sending, Phone};

const SENDER: &str = "from@example.net";
const ZOE: &str = "exact:zoe@example.com";
const HERE: &str = " on this computer";

fn can_sign() -> CingulateFeatures {
    CingulateFeatures {
        transient_preview_once: true,
        option_presence: true,
        option_grant: true,
        ..Default::default()
    }
}

/// This computer is in a group, and Approvals can have a choice signed.
async fn paired(fake: &Fake) -> (Fixture, Phone) {
    let f = rig_with(fake);
    f.service.report_features(Some(can_sign()));
    let phone = Phone::paired_with(&f.planes.management).await;
    (f, phone)
}

/// The third answer with these containers, as Approvals serves it.
fn signed(card: &Value, containers: Value) -> Value {
    let mut record = always(card, "phone.json");
    record["grant_containers"] = containers;
    record
}

fn right(phone: &Phone, card: &Value) -> Value {
    phone.enclosed(&[phone.signs(&card["options"][1]["grant"])])
}

/// The ids of the shared permissions that count.
async fn in_force(f: &Fixture) -> Vec<String> {
    let rules = f.planes.management.email_rules.shared_rules();
    let allows = rules.allows().await.into_iter();
    allows
        .filter(|allow| !allow.paused)
        .map(|allow| allow.id)
        .collect()
}

async fn sends_without_a_card(f: &Fixture, fake: &Fake, key: &str) {
    let before = (cards(f), sent(fake));
    let reply = wire_call(f, command("send", TO_ZOE, "", Some(key))).await.1;
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!((cards(f), sent(fake)), (before.0, before.1 + 1));
}

fn cards(f: &Fixture) -> usize {
    let methods = f.service.methods().into_iter();
    methods.filter(|method| method == REQUEST).count()
}

fn sent(fake: &Fake) -> usize {
    fake.steps().iter().filter(|step| **step == Send).count()
}

/// Approvals says that the card had its answer already.
fn answered_before(f: &Fixture) {
    let answered = json!({"elicitation_id": "el_1", "state": "answered"});
    f.service.then(WITHDRAW, Reply::Result(answered));
}

#[tokio::test]
async fn the_choice_carries_a_record_and_says_what_an_older_app_gives() {
    let (f, phone) = paired(&Fake::sole_owner()).await;
    let mut card = ask(&f, TO_ZOE).await.card;
    let option = card["options"][1].as_object_mut().unwrap();
    let grant = option.remove("grant").unwrap();
    let label = "Always allow emails to zoe@example.com";
    assert_eq!(
        card["options"][1],
        json!({"id": ALWAYS, "label": label, "effect": "grant", "require_presence": true,
            "local_label": format!("{label}{HERE}")})
    );
    assert_eq!(
        grant["subject_names"],
        json!({"apple-mail:from@example.net": "Apple Mail (from@example.net)"})
    );
    // Without this choice, it's the card of a computer that is in no group.
    card["options"].as_array_mut().unwrap().remove(1);
    assert_eq!(fixed(&card), two_buttons(&preview("zoe@example.com")));
    phone.deliver(&phone.signs(&grant)).await;
    assert_eq!(in_force(&f).await.len(), 1);
}

#[tokio::test]
async fn where_it_cant_be_signed_the_choice_says_that_it_stays_here() {
    for case in ["Approvals can't have it signed", "the keys are gone"] {
        let fake = Fake::sole_owner();
        let (f, phone) = paired(&fake).await;
        if case == "the keys are gone" {
            phone.keys_are_gone();
        } else {
            f.service.report_features(Some(CingulateFeatures {
                option_grant: false,
                ..can_sign()
            }));
        }
        let asked = ask(&f, TO_ZOE).await;
        assert_eq!(
            asked.card["options"][1],
            json!({"id": ALWAYS, "label": format!("Always allow emails to zoe@example.com{HERE}"),
                "effect": "grant", "require_presence": true}),
            "{case}"
        );
        let record = always(&asked.card, "phone.json");
        let (_writer, mut outgoing) = asked.answer(record);
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["rule_saved"], true, "{case}: {reply}");
        assert_eq!(rules(&f).await.len(), 1, "{case}");
        assert!(in_force(&f).await.is_empty(), "{case}");
    }
}

/// "Always allow emails to " and " on this computer" leave 160 of the 200 characters.
#[tokio::test]
async fn a_computer_in_a_group_offers_the_choice_only_if_it_can_say_where_it_counts() {
    let long = |length: usize| {
        let domain = format!("{}.{}.com", "d".repeat(60), "e".repeat(48));
        format!("{}@{domain}", "a".repeat(length - domain.len() - 1))
    };
    for (to, offered) in [(long(160), true), (long(161), false)] {
        let (f, _phone) = paired(&Fake::sole_owner()).await;
        let input = json!({"from": "From@example.net", "to": [to],
            "subject": "private-message-marker", "body": "private-body-marker"});
        let card = ask(&f, &input.to_string()).await.card;
        if offered {
            assert!(card["options"][1]["grant"].is_object());
            let local = card["options"][1]["local_label"].as_str().unwrap();
            assert_eq!(local.chars().count(), 200);
        } else {
            assert_eq!(fixed(&card), two_buttons(&preview(&to)));
        }
    }
}

#[tokio::test]
async fn a_signed_answer_counts_everywhere_and_the_email_goes_by_it() {
    let fake = Fake::sole_owner();
    let (f, phone) = paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    let record = signed(&asked.card, right(&phone, &asked.card));
    let (_writer, mut outgoing) = asked.answer(record);
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(
        result_of(&reply),
        json!({"result": {"status": "sent"}, "rule_saved": true})
    );
    assert_eq!(sent(&fake), 1);
    assert!(rules(&f).await.is_empty(), "no rule of this computer");
    let ids = in_force(&f).await;
    assert_eq!(ids.len(), 1);
    let row = audited(&f).await;
    assert_eq!(row["rule_id"], ids[0]);
    assert_eq!(row["rule_source"], "card_answer");
    assert_eq!(f.service.methods(), [REQUEST, AWAIT]);
    assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);
    sends_without_a_card(&f, &fake, "next").await;
}

/// The app has no key, or the person chose this computer only.
#[tokio::test]
async fn an_answer_without_a_container_is_a_rule_of_this_computer() {
    for containers in [None, Some(json!([]))] {
        let fake = Fake::sole_owner();
        let (f, _phone) = paired(&fake).await;
        let asked = ask(&f, TO_ZOE).await;
        let mut record = always(&asked.card, "phone.json");
        if let Some(containers) = containers {
            record["grant_containers"] = containers;
        }
        let (_writer, mut outgoing) = asked.answer(record);
        assert_eq!(receive(&mut outgoing).await.1["rule_saved"], true);
        assert_eq!(rules(&f).await.len(), 1);
        assert!(in_force(&f).await.is_empty());
    }
}

/// The person has read exactly this email. The permission counts when it comes again.
#[tokio::test]
async fn an_answer_that_cant_count_yet_sends_this_one_email_as_after_send() {
    let fake = Fake::sole_owner();
    let (f, phone) = paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    let container = phone.signs(&asked.card["options"][1]["grant"]);
    let record = signed(
        &asked.card,
        phone.enclosed(std::slice::from_ref(&container)),
    );
    phone.keys_are_gone();
    let (_writer, mut outgoing) = asked.answer(record);
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(result_of(&reply), json!({"result": {"status": "sent"}}));
    assert_eq!(sent(&fake), 1);
    assert!(rules(&f).await.is_empty() && in_force(&f).await.is_empty());
    assert!(audited(&f).await.get("rule_id").is_none());
    assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);

    // The next one asks again.
    f.service.report_features(None);
    let next = wire_call(&f, command("send", TO_ZOE, "", Some("next")))
        .await
        .1;
    assert_eq!(next["outcome"], "consent_unavailable", "{next}");
    phone.keys_are_back().await;
    phone.deliver(&container).await;
    sends_without_a_card(&f, &fake, "after").await;
}

/// A "Don't allow" that came meanwhile stops this one email as well.
#[tokio::test]
async fn a_no_stops_an_email_whose_signed_answer_cant_count_yet() {
    let (fake, paused, release) = pause_at_pass(Make, 1);
    let (f, phone) = paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    let record = signed(&asked.card, right(&phone, &asked.card));
    phone.keys_are_gone();
    let (_writer, mut outgoing) = asked.answer(record);
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();
    phone.keys_are_back().await;
    phone
        .deliver(&phone.no(9, one(AGENT), Some(ZOE)).sign())
        .await;
    release.send(()).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "blocked_by_rule", "{reply}");
    writes(&fake, 0);
}

#[tokio::test]
async fn a_container_that_says_something_else_sends_and_saves_nothing() {
    let other = |sender: &str, agent: &str, to: &str| vec![sending(agent, sender, to)];
    for (name, rows) in [
        (
            "another recipient",
            other(SENDER, AGENT, "exact:ada@example.com"),
        ),
        (
            "everybody there",
            other(SENDER, AGENT, "domain:example.com"),
        ),
        ("another sender", other("ada@example.net", AGENT, ZOE)),
        ("another Fonso", other(SENDER, "another-fonso", ZOE)),
    ] {
        let fake = Fake::sole_owner();
        let (f, phone) = paired(&fake).await;
        let asked = ask(&f, TO_ZOE).await;
        answered_before(&f);
        let wrong = phone.permission(77, rows);
        let record = signed(&asked.card, phone.enclosed(&[wrong]));
        let (_writer, mut outgoing) = asked.answer(record);
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(
            reply,
            json!({"outcome": "rule_not_saved", "message": "Not sent. The rule couldn't be saved."}),
            "{name}"
        );
        assert_nothing_happened(&f, &fake, "rule_not_saved").await;
        assert!(in_force(&f).await.is_empty(), "{name}");
        assert!(rules(&f).await.is_empty(), "{name}");
        assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);
    }
}

#[tokio::test]
async fn an_unreadable_or_second_container_and_one_that_nobody_offered_send_nothing() {
    for case in ["unreadable", "two", "not offered"] {
        let fake = Fake::sole_owner();
        let (f, phone) = paired(&fake).await;
        if case == "not offered" {
            f.service.report_features(Some(CingulateFeatures {
                option_grant: false,
                ..can_sign()
            }));
        }
        let asked = ask(&f, TO_ZOE).await;
        answered_before(&f);
        let containers = match case {
            "unreadable" => json!("container"),
            "two" => {
                let container = phone.signs(&asked.card["options"][1]["grant"]);
                phone.enclosed(&[container.clone(), container])
            }
            _ => {
                let rows = vec![sending(AGENT, SENDER, ZOE)];
                phone.enclosed(&[phone.permission(77, rows)])
            }
        };
        let record = signed(&asked.card, containers);
        let (_writer, mut outgoing) = asked.answer(record);
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["outcome"], "rule_not_saved", "{case}: {reply}");
        assert_nothing_happened(&f, &fake, "rule_not_saved").await;
        assert!(in_force(&f).await.is_empty(), "{case}");
        assert!(rules(&f).await.is_empty(), "{case}");
    }
}

/// Each of them comes after the permission was taken in and before the email leaves.
#[tokio::test]
async fn what_the_person_takes_back_after_the_answer_still_stops_the_email() {
    for forbidden in [true, false] {
        let (fake, paused, release) = pause_at_pass(Make, 1);
        let (f, phone) = paired(&fake).await;
        let asked = ask(&f, TO_ZOE).await;
        let record = signed(&asked.card, right(&phone, &asked.card));
        let (_writer, mut outgoing) = asked.answer(record);
        tokio::time::timeout(HANG_GUARD, paused.notified())
            .await
            .unwrap();
        let ids = in_force(&f).await;
        assert_eq!(ids.len(), 1);
        if forbidden {
            phone
                .deliver(&phone.no(9, one(AGENT), Some(ZOE)).sign())
                .await;
        } else {
            let removed = crate::permissions::operator_revoke_response(&f.planes, &ids[0]).await;
            assert_eq!(removed, json!({"outcome": "revoked"}));
        }
        release.send(()).unwrap();
        let reply = receive(&mut outgoing).await.1;
        let expected = if forbidden {
            "blocked_by_rule"
        } else {
            "withdrawn"
        };
        assert_eq!(reply["outcome"], expected, "{reply}");
        writes(&fake, 0);
    }
}

async fn wait_until_in_force(f: &Fixture) {
    tokio::time::timeout(HANG_GUARD, async {
        while in_force(f).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the signed answer is taken in");
}

/// The call has ended, so its email never leaves. The permission is a yes all the same.
#[tokio::test]
async fn an_answer_after_the_call_sends_nothing_and_its_permission_still_counts() {
    for seen in ["by the waiting task", "after the withdrawal"] {
        let fake = Fake::sole_owner();
        let (f, phone) = paired(&fake).await;
        let asked = ask(&f, TO_ZOE).await;
        let answer = signed(&asked.card, right(&phone, &asked.card));
        let mut pending = answer.clone();
        pending["state"] = json!("pending");
        pending
            .as_object_mut()
            .unwrap()
            .remove("answered_choice_id");
        cancel(&f, &asked.writer).await;
        answered_before(&f);
        let read = if seen == "by the waiting task" {
            answer
        } else {
            f.service.then(CONSENT_GET, Reply::Result(answer));
            pending
        };
        let (_writer, mut outgoing) = asked.answer(read);
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["outcome"], "cancelled", "{seen}: {reply}");
        wait_until_in_force(&f).await;
        assert_eq!(fake.steps(), [Accounts], "{seen}");
        assert!(rules(&f).await.is_empty(), "{seen}");
        assert!(audited(&f).await.get("rule_id").is_none(), "{seen}");
        assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);
        sends_without_a_card(&f, &fake, "next").await;
    }
}

#[tokio::test]
async fn a_wrong_container_after_the_call_is_not_taken_in_either() {
    let fake = Fake::sole_owner();
    let (f, phone) = paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    let wrong = phone.permission(77, vec![sending(AGENT, SENDER, "domain:example.com")]);
    let record = signed(&asked.card, phone.enclosed(&[wrong]));
    cancel(&f, &asked.writer).await;
    answered_before(&f);
    let (_writer, mut outgoing) = asked.answer(record);
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "cancelled");
    tokio::time::timeout(HANG_GUARD, async {
        while !f.service.methods().iter().any(|method| method == WITHDRAW) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(in_force(&f).await.is_empty());
    assert_eq!(fake.steps(), [Accounts]);
}
