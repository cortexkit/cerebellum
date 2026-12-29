//! Emails under what the person allowed and forbade once for all of their
//! computers, up to the moment in which Mail gets them. The checks are the ones
//! that rules of this computer go through, so this is about the new kinds in them.

use super::{
    races::{poll_once, start_command},
    review::{self, start},
    *,
};
use crate::fleet_permissions::{
    tests::signed_mail::{one, sending, Phone},
    EverywhereRequest, Problem, RemovalRecord,
};
use crate::health_sentences::Sentence;
use cortexkit_fleet_guard::cingulate_grant::DenyHolder;

const SENDER: &str = "from@example.net";
const DOMAIN: &str = "domain:example.com";
const OTHER: &str = "exact:other@example.com";

/// The number of the permission, and of the "Don't allow".
const YES: u64 = 1;
const NO: u64 = 9;

async fn phone(f: &Fixture) -> Phone {
    Phone::paired_with(
        f.planes.management.agent_grants(),
        &f.planes.management.abilities.email_rules,
    )
    .await
}

async fn allowed(f: &Fixture) -> (Phone, String) {
    let phone = phone(f).await;
    let rows = vec![sending(AGENT, SENDER, DOMAIN)];
    let id = phone.allow(YES, rows).await;
    (phone, id)
}

fn record(number: u64) -> String {
    crate::fleet_permissions::tests::id(number)
}

async fn reached(paused: &tokio::sync::Notify) {
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();
}

/// What the Permissions page does.
async fn revoke(f: &Fixture, id: &str) -> Value {
    crate::permissions::operator_revoke_response(&f.planes, id).await
}

/// "On all computers", as the removal feed asks for it.
async fn everywhere(f: &Fixture) -> Result<(bool, Option<RemovalRecord>), Problem> {
    let row_key = format!("agent:{AGENT}|connection:apple-mail:{SENDER}|email:{DOMAIN}");
    let request = EverywhereRequest {
        revoke_id: "rvk_everywhere",
        grant_id: &record(YES),
        row_key: &row_key,
        row_id: "fleet:reviewed:0",
    };
    let grants = f.planes.management.agent_grants();
    grants.remove_shared_everywhere(request).await
}

async fn is_listed(f: &Fixture, id: &str) -> bool {
    let listed = f
        .planes
        .management
        .abilities
        .email_rules
        .shared_rules()
        .listed()
        .await;
    listed.allows.iter().any(|allow| allow.id == id)
}

#[tokio::test]
async fn a_shared_permission_sends_without_a_card_and_a_shared_no_stops_before_make() {
    let fake = Fake::default();
    let f = rig_for(&fake, true);
    let (phone, _) = allowed(&f).await;
    assert_eq!(send(&f, SEND).await["result"]["status"], "sent");
    writes(&fake, 1);
    evidence(&fake, true, true);
    no_card_or_read(&f);

    phone
        .deliver(&phone.no(NO, one(AGENT), Some(OTHER)).sign())
        .await;
    let steps = fake.steps().len();
    let reply = wire_call(&f, command("send", SEND, "", Some("second-key"))).await;
    assert_eq!(reply.1["outcome"], "blocked_by_rule");
    assert_eq!(fake.steps()[steps..], [Accounts]);
    no_card_or_read(&f);
}

#[tokio::test]
async fn a_shared_no_stops_an_email_that_a_rule_of_this_computer_allows() {
    let fake = Fake::default();
    let f = rig_for(&fake, true);
    add(&f, Effect::Allow).await;
    let phone = phone(&f).await;
    let every = phone.no(NO, DenyHolder::EveryAgent, Some(OTHER));
    phone.deliver(&every.sign()).await;
    assert_eq!(send(&f, SEND).await["outcome"], "blocked_by_rule");
    assert_eq!(fake.steps(), [Accounts]);
    no_card_or_read(&f);
}

/// Each arrives while the email is being checked, before it's handed to Mail.
#[tokio::test]
async fn what_arrives_before_the_handover_still_stops_the_email() {
    for (step, marked) in [(ReReadAccounts, false), (FinalReadBack, true)] {
        for forbidden in [true, false] {
            let (fake, paused, release) = pause_at(step);
            let f = rig_for(&fake, false);
            let (phone, _) = allowed(&f).await;
            let (_writer, mut outgoing) = start(&f, SEND).await;
            reached(&paused).await;
            if forbidden {
                phone
                    .deliver(&phone.no(NO, one(AGENT), Some(OTHER)).sign())
                    .await;
            } else {
                phone.remove_everywhere(20, YES).await;
            }
            // Nothing is with Mail yet, so nothing has to be waited for.
            let number = if forbidden { NO } else { 20 };
            let reported = phone.reported().await;
            assert!(
                reported.contains(&(record(number), "applied".into())),
                "{reported:?}"
            );
            release.send(()).unwrap();
            let expected = if forbidden {
                "blocked_by_rule"
            } else {
                "withdrawn"
            };
            let reply = receive(&mut outgoing).await.1;
            assert_eq!(reply["outcome"], expected, "{step:?}: {reply}");
            writes(&fake, 0);
            evidence(&fake, marked, false);
        }
    }
}

#[tokio::test]
async fn a_shared_no_stops_an_email_that_the_person_has_approved_on_its_card() {
    let (fake, paused, release) = pause_at(Make);
    let f = rig_for(&fake, true);
    let (waiting, approval) = review::scripted_file(&f);
    let phone = phone(&f).await;
    let (_writer, mut outgoing) = start(&f, SEND).await;
    entered(waiting).await;
    approval
        .send(review::requester_approve(&review::filed(&f), "phone.json"))
        .unwrap();
    reached(&paused).await;
    phone
        .deliver(&phone.no(NO, one(AGENT), Some(OTHER)).sign())
        .await;
    release.send(()).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "blocked_by_rule", "{reply}");
    writes(&fake, 0);
    evidence(&fake, false, false);
}

/// The email is with Mail already. Connected Devices hears at once that the record
/// was taken in, but the person isn't told that it applies until Mail has answered.
#[tokio::test]
async fn a_no_or_a_removal_that_comes_during_the_handover_is_reported_only_after_it() {
    for forbidden in [true, false] {
        for approved_once in [true, false] {
            if approved_once && !forbidden {
                continue;
            }
            let (fake, paused, release) = pause_before_event(Send);
            let f = rig_for(&fake, true);
            let phone = if approved_once {
                let (waiting, approval) = review::scripted_file(&f);
                let phone = phone(&f).await;
                let outgoing = start_command(&f, "send").await;
                entered(waiting).await;
                approval
                    .send(review::requester_approve(&review::filed(&f), "phone.json"))
                    .unwrap();
                (phone, outgoing)
            } else {
                let (phone, _) = allowed(&f).await;
                let outgoing = start_command(&f, "send").await;
                (phone, outgoing)
            };
            let (phone, mut outgoing) = phone;
            reached(&paused).await;

            let number = if forbidden { NO } else { 20 };
            let delivered = async {
                if forbidden {
                    let no = phone.no(NO, one(AGENT), Some(OTHER));
                    phone.deliver(&no.sign()).await;
                } else {
                    phone.remove_everywhere(20, YES).await;
                }
            };
            // Another "Don't allow" has nothing to do with this email.
            tokio::time::timeout(Duration::from_millis(500), delivered)
                .await
                .expect("the delivery waits for Mail");
            for pass in ["first", "second"] {
                let reported = phone.reported().await;
                assert!(
                    reported
                        .iter()
                        .all(|(record, _)| *record != self::record(number)),
                    "{pass}: {reported:?}"
                );
            }
            release.send(()).unwrap();
            // The outbox has told the call that its outcome is uncertain.
            let status = receive(&mut outgoing).await.1["result"]["status"].take();
            assert!(status == "uncertain" || status == "sent", "{status}");
            tokio::time::timeout(HANG_GUARD, async {
                loop {
                    let reported = phone.reported().await;
                    if reported.contains(&(record(number), "applied".into())) {
                        return;
                    }
                }
            })
            .await
            .expect("it's never reported");
        }
    }
}

#[tokio::test]
async fn a_removal_on_the_page_during_the_handover_is_unconfirmed_until_mail_has_answered() {
    let (fake, paused, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    let (_phone, id) = allowed(&f).await;
    let mut outgoing = start_command(&f, "send").await;
    reached(&paused).await;
    // The second time the permission is already gone, but its email isn't.
    for time in ["first", "second"] {
        assert_eq!(
            revoke(&f, &id).await,
            crate::mail_handoffs::unconfirmed_rule_removal(),
            "{time}"
        );
        assert!(is_listed(&f, &id).await, "{time}");
        // It allows nothing more.
        let rules = f.planes.management.abilities.email_rules.shared_rules();
        assert!(rules.allows().await.is_empty(), "{time}");
        let feed = crate::module_runtime::revokes::mail_test_feed::deliver(&f.planes, &id);
        assert!(feed.await.is_none(), "{time}: confirmed during the send");
        let everywhere = everywhere(&f).await;
        assert!(
            matches!(everywhere, Err(Problem::SendOutstanding)),
            "{time}: {everywhere:?}"
        );
    }
    release.send(()).unwrap();
    assert_eq!(
        receive(&mut outgoing).await.1["result"]["status"],
        "uncertain"
    );
    tokio::time::timeout(HANG_GUARD, async {
        while is_listed(&f, &id).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // The repeated request gets the record that was made for it the first time.
    let (_, removal) = everywhere(&f).await.unwrap();
    assert!(removal.is_some());
    // The feed hears what the request did, as for a rule of this computer.
    let confirmation = crate::module_runtime::revokes::mail_test_feed::revoke(&f.planes, &id).await;
    assert_eq!(confirmation["outcome"], "revoked");
    assert_eq!(revoke(&f, &id).await, json!({"outcome": "not_found"}));
}

/// What a card allowed waits for a removal that isn't finished. Health says what it
/// really waits for, and stops as soon as this removal has worked, even if the feed
/// has more to do.
#[tokio::test]
async fn health_says_that_a_removal_waits_for_mail_and_only_as_long_as_it_does() {
    let (fake, paused, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    let (_phone, id) = allowed(&f).await;
    let mut outgoing = start_command(&f, "send").await;
    reached(&paused).await;
    let drain = &f.planes.management.agent_grants().revoke_drain;
    drain.begin();
    let deliver = || crate::module_runtime::revokes::mail_test_feed::deliver(&f.planes, &id);
    assert!(deliver().await.is_none());
    let (said, sentence) = drain.health_message().unwrap();
    assert_eq!(sentence, Sentence::EmailStillHandedOver);
    assert!(said.contains("still being handed an email"), "{said}");
    assert!(!said.contains("can't be carried out"), "{said}");
    release.send(()).unwrap();
    receive(&mut outgoing).await;
    tokio::time::timeout(HANG_GUARD, async {
        while deliver().await.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(drain.draining(), "there may be more to remove");
    assert_eq!(drain.health_message(), None);
}

/// The removal waits for the lock that the send holds from its last check until
/// Mail's call is registered. So it either stops the email or waits for it.
#[tokio::test]
async fn no_email_passes_on_a_permission_that_a_finished_step_has_taken_away() {
    let fake = Fake::default();
    let f = rig_for(&fake, false);
    let (phone, _) = allowed(&f).await;
    let rules = &f.planes.management.abilities.email_rules;
    let cutoff = tokio::time::Instant::now() + Duration::from_secs(10);
    let held = rules.lock_commit_rules(cutoff).await.unwrap();
    let removal = phone.remove_everywhere(20, YES);
    tokio::pin!(removal);
    for _ in 0..5 {
        assert!(
            poll_once(removal.as_mut()).await.is_pending(),
            "the step went on while a send was being checked"
        );
        tokio::task::yield_now().await;
    }
    drop(held);
    tokio::time::timeout(HANG_GUARD, removal).await.unwrap();
    assert!(rules.shared_rules().allows().await.is_empty());
}

#[tokio::test]
async fn a_call_is_told_what_helps_when_the_shared_file_cant_be_read() {
    let fake = Fake::default();
    let f = rig_for(&fake, true);
    add(&f, Effect::Allow).await;
    let rules = f.planes.management.abilities.email_rules.shared_rules();
    let mut locked = rules.lock().await;
    locked.hold_back("No email was sent. Tell the person what helps.");
    drop(locked);
    let reply = send(&f, SEND).await;
    assert_eq!(
        reply,
        json!({
            "outcome": "rules_unavailable", "retryable": true,
            "message": "No email was sent. Tell the person what helps.",
        })
    );
    assert_eq!(fake.steps(), [Accounts]);
    no_card_or_read(&f);
    // A draft isn't an email.
    let draft = wire_call(&f, command("create_draft", SEND, "", Some("draft"))).await;
    assert_eq!(draft.1["result"]["status"], "created", "{}", draft.1);
}
