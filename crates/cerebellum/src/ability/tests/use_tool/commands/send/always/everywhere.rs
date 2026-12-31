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
const HERE: &str = ", on this computer only";
const STILL_COUNTS: &str =
    "The person's lasting permission for this address was signed and still counts.";

fn can_sign() -> CingulateFeatures {
    CingulateFeatures {
        transient_preview_once: true,
        option_presence: true,
        option_grant: true,
        own_cards: false,
        card_words: false,
        ..Default::default()
    }
}

/// This computer is in a group, and Approvals can have a choice signed.
async fn paired(fake: &Fake) -> (Fixture, Phone) {
    let f = rig_with(fake);
    f.service.report_features(Some(can_sign()));
    let phone = Phone::paired_with(
        f.planes.management.agent_grants(),
        &f.planes.management.abilities.email_rules,
    )
    .await;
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
    let rules = f.planes.management.abilities.email_rules.shared_rules();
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
    let label = "Send, and always allow this Fonso to email zoe@example.com";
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
                own_cards: false,
                card_words: false,
                ..can_sign()
            }));
        }
        let asked = ask(&f, TO_ZOE).await;
        assert_eq!(
            asked.card["options"][1],
            json!({"id": ALWAYS, "label": format!("Send, and always allow this Fonso to email zoe@example.com{HERE}"),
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

/// The email offer prefix and ", on this computer only" leave 134 of the 200 characters.
#[tokio::test]
async fn a_computer_in_a_group_offers_the_choice_only_if_it_can_say_where_it_counts() {
    let long = |length: usize| {
        let domain = format!("{}.{}.com", "d".repeat(60), "e".repeat(48));
        format!("{}@{domain}", "a".repeat(length - domain.len() - 1))
    };
    for (to, offered) in [(long(134), true), (long(135), false)] {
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
    assert_eq!(row["how"], "sent");
    assert!(row.get("rule_id").is_none());
    assert_eq!(f.service.methods(), [REQUEST, AWAIT]);
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );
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
    assert_eq!(
        result_of(&reply),
        json!({"result": {"status": "sent"}, "rule_pending": true})
    );
    assert_eq!(sent(&fake), 1);
    assert!(rules(&f).await.is_empty() && in_force(&f).await.is_empty());
    assert!(audited(&f).await.get("rule_id").is_none());
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );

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

/// This computer shares something for the first time, so the records pause.
async fn first_paired(fake: &Fake) -> (Fixture, Phone) {
    let f = rig_with(fake);
    f.service.report_features(Some(can_sign()));
    let phone = Phone::first_paired_with(
        f.planes.management.agent_grants(),
        &f.planes.management.abilities.email_rules,
    )
    .await;
    (f, phone)
}

/// The id of the one signed permission, which doesn't count yet.
async fn pending(f: &Fixture) -> String {
    let rules = f.planes.management.abilities.email_rules.shared_rules();
    let allows = rules.allows().await;
    let [allow] = &allows[..] else {
        panic!("one permission: {allows:?}");
    };
    assert!(allow.paused);
    allow.id.clone()
}

/// The person can remove it on this computer, or on all of them with their phone.
#[tokio::test]
async fn an_email_whose_permission_is_taken_back_before_it_counts_stops() {
    for (step, phone_removes) in [(Make, false), (Make, true), (FinalReadBack, false)] {
        let (fake, paused, release) = pause_at_pass(step, 1);
        let (f, phone) = first_paired(&fake).await;
        let asked = ask(&f, TO_ZOE).await;
        let record = signed(&asked.card, right(&phone, &asked.card));
        let (_writer, mut outgoing) = asked.answer(record);
        tokio::time::timeout(HANG_GUARD, paused.notified())
            .await
            .unwrap();
        // Something else that comes meanwhile doesn't matter.
        phone
            .deliver(&phone.no(9, one("another-fonso"), Some(ZOE)).sign())
            .await;
        let id = pending(&f).await;
        if phone_removes {
            phone.remove(20, &id).await;
        } else {
            let removed = crate::permissions::operator_revoke_response(&f.planes, &id).await;
            assert_eq!(removed, json!({"outcome": "revoked"}));
        }
        release.send(()).unwrap();
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["outcome"], "withdrawn", "{step:?}: {reply}");
        // It doesn't count any more, so nobody is told that it does.
        assert_eq!(reply.get("rule_pending"), None, "{reply}");
        assert!(!reply.to_string().contains("still counts"), "{reply}");
        writes(&fake, 0);
    }
}

/// As for a permission that counts: nobody hears that it's gone while Mail has the email.
#[tokio::test]
async fn taking_it_back_while_mail_gets_the_email_is_unconfirmed() {
    let (hooked, paused, release) = pause_before_event(Send);
    let mut fake = Fake::sole_owner();
    fake.before_event = hooked.before_event.clone();
    let (f, phone) = first_paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    let record = signed(&asked.card, right(&phone, &asked.card));
    let (_writer, mut outgoing) = asked.answer(record);
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();
    let id = pending(&f).await;
    let removed = crate::permissions::operator_revoke_response(&f.planes, &id).await;
    assert_eq!(removed, crate::mail_handoffs::unconfirmed_rule_removal());
    release.send(()).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["result"]["status"], "uncertain", "{reply}");
}

/// The email fails for a reason of its own after the person has signed.
#[tokio::test]
async fn an_email_that_fails_says_that_what_was_signed_still_counts() {
    use Change::*;

    let nothing_made = "No draft was created and no email was sent in Apple Mail. ";
    let remedy = format!("{} ", crate::email_rules::AUTOMATION_PERMISSION_REMEDY);
    let left = format!("No email was sent. {DRAFT_LEFT} ");
    for (step, change, outcome, reason) in [
        (ReReadAccounts, AliasMoved, "email_scope_changed", ""),
        (ReReadAccounts, DisableAccount, "email_scope_changed", ""),
        (ReReadAccounts, NotRunning, "mail_not_running", ""),
        (ReReadAccounts, LostReply, "mail_failed", nothing_made),
        (ReReadAccounts, Panic, "mail_failed", nothing_made),
        (
            ReReadAccounts,
            Permission,
            "automation_permission_required",
            &*remedy,
        ),
        (ReadBack, Content, "content_mismatch", &*left),
    ] {
        for counts in [true, false] {
            let case = format!("{step:?} {outcome}, counts {counts}");
            let fake = change_at_pass(step, 1, change);
            let (f, phone) = if counts {
                paired(&fake).await
            } else {
                first_paired(&fake).await
            };
            if counts && step == ReadBack {
                // The reply says that it was saved, as for a rule.
                continue;
            }
            let asked = ask(&f, TO_ZOE).await;
            let record = signed(&asked.card, right(&phone, &asked.card));
            let (_writer, mut outgoing) = asked.answer(record);
            let reply = receive(&mut outgoing).await.1;
            assert_eq!(reply["outcome"], outcome, "{case}: {reply}");
            assert_eq!(
                reply["message"],
                format!("{reason}{STILL_COUNTS}"),
                "{case}: {reply}"
            );
            assert_eq!(reply.get("cause").is_some(), step == ReadBack, "{case}");
            if counts {
                assert_eq!(in_force(&f).await.len(), 1, "{case}");
            } else {
                pending(&f).await;
            }
            assert!(rules(&f).await.is_empty(), "{case}");
            assert_eq!(sent(&fake), 0, "{case}");
            let reviews = f
                .planes
                .management
                .abilities
                .email_rules
                .open_review_count();
            assert_eq!(reviews.await, 0, "{case}");
        }
    }
}

#[tokio::test]
async fn an_email_that_was_forbidden_meanwhile_says_that_the_permission_stays() {
    let (fake, paused, release) = pause_at_pass(ReReadAccounts, 1);
    let (f, phone) = paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    let record = signed(&asked.card, right(&phone, &asked.card));
    let (_writer, mut outgoing) = asked.answer(record);
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();
    phone
        .deliver(&phone.no(9, one(AGENT), Some(ZOE)).sign())
        .await;
    release.send(()).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(
        reply,
        json!({"outcome": "blocked_by_rule", "message": STILL_COUNTS})
    );
    assert_eq!(in_force(&f).await.len(), 1);
}

/// Mail has to be restarted before it makes another email, and Alfonso doesn't do it.
#[tokio::test]
async fn an_email_that_needs_a_restart_says_that_what_was_signed_still_counts() {
    let fake = Fake::sole_owner();
    fake.blocks(&[20, 48]);
    let (f, phone) = paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    let record = signed(&asked.card, right(&phone, &asked.card));
    let (_writer, mut outgoing) = asked.answer(record);
    let reply = receive(&mut outgoing).await.1;
    let mut expected = super::super::restart::restart_needed();
    let what_to_do = expected["message"].as_str().unwrap();
    expected["message"] = json!(format!("{what_to_do} {STILL_COUNTS}"));
    assert_eq!(reply, expected);
    assert_eq!(in_force(&f).await.len(), 1);
}

/// Nothing was saved then, and the reply says so as for a rule.
#[tokio::test]
async fn a_wrong_container_never_still_counts() {
    let fake = change_at_pass(ReReadAccounts, 1, Change::NotRunning);
    let (f, phone) = paired(&fake).await;
    let asked = ask(&f, TO_ZOE).await;
    answered_before(&f);
    let wrong = phone.permission(77, vec![sending(AGENT, SENDER, "domain:example.com")]);
    let record = signed(&asked.card, phone.enclosed(&[wrong]));
    let (_writer, mut outgoing) = asked.answer(record);
    assert_eq!(
        receive(&mut outgoing).await.1,
        json!({"outcome": "rule_not_saved", "cause": "mail_not_running",
            "message": "Not sent. The rule couldn't be saved."})
    );
    assert!(in_force(&f).await.is_empty());
}

/// The records pause, so not even a rule of this computer lets an email go.
async fn paused_with_a_card(fake: &Fake) -> (Fixture, Phone, Asked) {
    let (f, phone) = first_paired(fake).await;
    let other = phone.no(9, one("another-fonso"), Some(ZOE));
    phone.deliver(&other.sign()).await;
    let asked = ask(&f, TO_ZOE).await;
    let label = asked.card["options"][1]["label"].as_str().unwrap();
    assert!(label.ends_with(HERE), "{label}");
    (f, phone, asked)
}

#[tokio::test]
async fn a_rule_of_this_computer_that_is_saved_during_a_pause_still_sends_this_email() {
    let fake = Fake::sole_owner();
    let (f, phone, asked) = paused_with_a_card(&fake).await;
    let record = always(&asked.card, "phone.json");
    let (_writer, mut outgoing) = asked.answer(record);
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(
        result_of(&reply),
        json!({"result": {"status": "sent"}, "rule_saved": true})
    );
    assert_eq!(sent(&fake), 1);
    let saved = rules(&f).await;
    assert_eq!(saved.len(), 1);
    assert!(audited(&f).await.get("rule_id").is_none());
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );

    // The next email asks until the pause ends.
    f.service.report_features(None);
    let next = wire_call(&f, command("send", TO_ZOE, "", Some("next"))).await;
    assert_eq!(next.1["outcome"], "consent_unavailable", "{}", next.1);
    phone.caught_up().await;
    sends_without_a_card(&f, &fake, "after").await;
}

/// It relies on the rule all the same.
#[tokio::test]
async fn a_rule_that_is_removed_during_a_pause_stops_the_email_that_came_with_it() {
    let (fake, paused, release) = pause_at_pass(Make, 1);
    let (f, _phone, asked) = paused_with_a_card(&fake).await;
    let record = always(&asked.card, "phone.json");
    let (_writer, mut outgoing) = asked.answer(record);
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();
    let rule = rules(&f).await.remove(0).rule_id;
    crate::permissions::remove_local_rule(&f.planes, &rule).await;
    release.send(()).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    writes(&fake, 0);
}

/// The rule or the permission counted when it was saved. The person has read this email and
/// approved it with the same answer, so it goes all the same, unless they say otherwise.
#[tokio::test]
async fn a_pause_that_begins_after_the_save_stops_the_email_only_if_the_person_does() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Meanwhile {
        Nothing,
        Forbidden,
        Removed,
    }
    use Meanwhile::*;
    for everywhere in [false, true] {
        for step in [Make, FinalReadBack] {
            for meanwhile in [Nothing, Forbidden, Removed] {
                let case = format!("everywhere {everywhere}, {step:?}, {meanwhile:?}");
                let (fake, paused, release) = pause_at_pass(step, 1);
                let (f, phone) = paired(&fake).await;
                let asked = ask(&f, TO_ZOE).await;
                let record = if everywhere {
                    signed(&asked.card, right(&phone, &asked.card))
                } else {
                    always(&asked.card, "phone.json")
                };
                let (_writer, mut outgoing) = asked.answer(record);
                tokio::time::timeout(HANG_GUARD, paused.notified())
                    .await
                    .unwrap();
                phone.begin_a_pause().await;
                assert!(in_force(&f).await.is_empty(), "{case}");
                match meanwhile {
                    Nothing => {}
                    Forbidden => {
                        phone
                            .deliver(&phone.no(9, one(AGENT), Some(ZOE)).sign())
                            .await;
                    }
                    Removed if everywhere => {
                        let id = pending(&f).await;
                        let reply = crate::permissions::operator_revoke_response(&f.planes, &id);
                        assert_eq!(reply.await, json!({"outcome": "revoked"}), "{case}");
                    }
                    Removed => {
                        let rule = rules(&f).await.remove(0).rule_id;
                        crate::permissions::remove_local_rule(&f.planes, &rule).await;
                    }
                }
                release.send(()).unwrap();
                let reply = receive(&mut outgoing).await.1;
                assert_eq!(reply["rule_saved"], true, "{case}: {reply}");
                match meanwhile {
                    Nothing => assert_eq!(reply["result"]["status"], "sent", "{case}: {reply}"),
                    Forbidden => assert_eq!(reply["outcome"], "blocked_by_rule", "{case}"),
                    Removed => assert_eq!(reply["outcome"], "withdrawn", "{case}: {reply}"),
                }
                writes(&fake, usize::from(meanwhile == Nothing));
                let reviews = f
                    .planes
                    .management
                    .abilities
                    .email_rules
                    .open_review_count();
                assert_eq!(reviews.await, 0, "{case}");
            }
        }
    }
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
        assert_eq!(
            f.planes
                .management
                .abilities
                .email_rules
                .open_review_count()
                .await,
            0
        );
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
                own_cards: false,
                card_words: false,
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
        assert_eq!(
            f.planes
                .management
                .abilities
                .email_rules
                .open_review_count()
                .await,
            0
        );
        sends_without_a_card(&f, &fake, "next").await;
    }
}

#[tokio::test]
async fn a_delivered_mail_rule_cannot_send_for_a_limited_fonso() {
    let fake = Fake::sole_owner();
    let (f, phone) = paired(&fake).await;
    f.store()
        .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
        .unwrap();
    let id = phone.allow(30, vec![sending(AGENT, SENDER, ZOE)]).await;
    assert_limited_despite_stored_mail_rule(&f, &fake, &id).await;
}

#[tokio::test]
async fn a_restored_mail_rule_cannot_send_for_a_limited_fonso() {
    let fake = Fake::sole_owner();
    let (f, phone) = paired(&fake).await;
    let id = phone.allow(30, vec![sending(AGENT, SENDER, ZOE)]).await;
    assert_eq!(in_force(&f).await, std::slice::from_ref(&id));
    phone.begin_a_pause().await;
    assert!(in_force(&f).await.is_empty());
    f.store()
        .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
        .unwrap();
    // Connected Devices replays its saved record before completing recovery.
    assert_eq!(phone.allow(30, vec![sending(AGENT, SENDER, ZOE)]).await, id);
    phone.caught_up().await;
    assert_limited_despite_stored_mail_rule(&f, &fake, &id).await;
}

async fn assert_limited_despite_stored_mail_rule(f: &Fixture, fake: &Fake, id: &str) {
    assert_eq!(in_force(f).await, [id]);
    let reply = wire_call(f, command("send", TO_ZOE, "", Some("signed-limited")))
        .await
        .1;
    assert_eq!(
        reply["outcome"],
        crate::ability_grants::GuardRefusal::MailLimited.code()
    );
    assert_eq!(cards(f), 0);
    assert!(
        fake.steps().is_empty(),
        "the request must not reach Apple Mail"
    );
    assert_eq!(in_force(f).await, [id]);
}

#[tokio::test]
async fn mail_command_c5_only_a_signed_late_choice_reconciles_while_limited() {
    for existing_signature in [false, true] {
        let fake = Fake::sole_owner();
        let (f, phone) = paired(&fake).await;
        let mut asked = ask(&f, TO_ZOE).await;
        let late = if existing_signature {
            signed(&asked.card, right(&phone, &asked.card))
        } else {
            always(&asked.card, "phone.json")
        };
        answered_before(&f);
        cancel(&f, &asked.writer).await;
        assert_eq!(receive(&mut asked.outgoing).await.1["outcome"], "cancelled");
        f.store()
            .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
            .unwrap();
        assert!(asked.approval.send(late).is_ok());
        if existing_signature {
            wait_until_in_force(&f).await;
        } else {
            assert!(in_force(&f).await.is_empty());
        }
        let fresh = wire_call(&f, command("send", TO_ZOE, "", Some("after-late-choice")))
            .await
            .1;
        assert_eq!(
            fresh["outcome"],
            crate::ability_grants::GuardRefusal::MailLimited.code()
        );
        assert!(rules(&f).await.is_empty());
        assert_eq!(fake.steps(), [Accounts]);
        writes(&fake, 0);
    }
}

#[tokio::test]
async fn mail_command_c4_the_signed_acceptance_callback_stops_but_reconciles_the_signed_choice() {
    let mut fake = Fake::sole_owner();
    let (mut f, phone) = paired(&fake).await;
    let store = f
        .planes
        .management
        .abilities
        .ability_grants
        .as_ref()
        .unwrap()
        .clone();
    fake.checks.before_rule_reservation = Some(Arc::new(move || {
        store
            .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
            .unwrap();
    }));
    with_adapter(&mut f, fake.driver());
    let asked = ask(&f, TO_ZOE).await;
    let record = signed(&asked.card, right(&phone, &asked.card));
    let (_, mut out) = asked.answer(record);
    let reply = receive(&mut out).await.1;
    assert_eq!(
        reply["outcome"],
        crate::ability_grants::GuardRefusal::MailLimited.code(),
        "{reply}"
    );
    assert_eq!(reply["message"], STILL_COUNTS);
    assert!(reply.get("retryable").is_none());
    wait_until_in_force(&f).await;
    assert!(rules(&f).await.is_empty());
    assert_eq!(fake.steps(), [Accounts, ReReadAccounts]);
    writes(&fake, 0);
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
