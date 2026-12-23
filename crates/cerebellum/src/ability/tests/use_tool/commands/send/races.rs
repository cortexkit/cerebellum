use std::{
    future::{poll_fn, Future},
    pin::Pin,
    task::Poll,
};

use super::{
    review::{cancel, start},
    *,
};

#[tokio::test]
async fn a_drain_start_during_the_blocking_mark_check_prevents_a_covered_send() {
    let mut fake = Fake::default();
    let mut f = rig_for(&fake, false);
    let grants = Arc::clone(f.planes.management.agent_grants());
    fake.checks.before_mark_check = Some(Arc::new(move || grants.revoke_drain.begin()));
    with_adapter(&mut f, fake.driver());
    add(&f, Effect::Allow).await;
    assert_eq!(send(&f, SEND).await["outcome"], "withdrawn");
    writes(&fake, 0);
    evidence(&fake, false, false);
    assert_eq!(snapshot(&f, "send-key").state, CallState::Refused);
    no_card_or_read(&f);
}

#[tokio::test]
async fn only_an_evaluating_live_allow_with_a_ready_drain_covers_at_the_mark() {
    for scenario in ["one_revoked", "all_revoked", "draining", "block_added"] {
        let (fake, paused, release) = pause_at(ReReadAccounts);
        let f = rig_for(&fake, true);
        let allow = add(&f, Effect::Allow).await;
        if scenario == "one_revoked" {
            add(&f, Effect::Allow).await;
        }
        let (_writer, mut outgoing) = start(&f, SEND).await;
        tokio::time::timeout(HANG_GUARD, paused.notified())
            .await
            .unwrap();
        match scenario {
            "one_revoked" | "all_revoked" => {
                assert!(f
                    .planes
                    .management
                    .email_rules
                    .revoke(&allow)
                    .await
                    .unwrap());
            }
            "draining" => f.planes.management.agent_grants().revoke_drain.begin(),
            _ => {
                add(&f, Effect::Block).await;
            }
        }
        release.send(()).unwrap();
        let reply = receive(&mut outgoing).await.1;
        let issued = scenario == "one_revoked";
        let outcome = match scenario {
            "one_revoked" => "sent",
            "block_added" => "blocked_by_rule",
            _ => "withdrawn",
        };
        assert_eq!(
            if issued {
                &reply["result"]["status"]
            } else {
                &reply["outcome"]
            },
            outcome
        );
        writes(&fake, usize::from(issued));
        evidence(&fake, issued, issued);
        assert_audit(&f, outcome, None).await;
        no_card_or_read(&f);
    }
}

#[tokio::test]
async fn a_block_applied_during_final_read_back_prevents_send_but_keeps_the_mark() {
    let (fake, paused, release) = pause_at(FinalReadBack);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let (_writer, mut outgoing) = start(&f, SEND).await;
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, add(&f, Effect::Block))
        .await
        .unwrap();
    release.send(()).unwrap();
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "blocked_by_rule");
    assert_eq!(snapshot(&f, "send-key").state, CallState::Unknown);
    writes(&fake, 0);
    evidence(&fake, true, false);
    assert_audit(&f, "blocked_by_rule", None).await;
}

async fn revoke_allow_from_feed(f: &Fixture, allow: &str) {
    let confirmation = crate::grant_revokes::mail_test_feed::revoke(&f.planes, allow).await;
    assert_eq!(confirmation["revoke_id"], "mail-fixture-revoke");
    assert_eq!(confirmation["grant_id"], allow);
    assert_eq!(confirmation["outcome"], "revoked");
}

async fn poll_once<T>(mut future: Pin<&mut impl Future<Output = T>>) -> Poll<T> {
    poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

#[tokio::test(flavor = "current_thread")]
async fn allow_revoke_feed_waits_for_the_native_send_before_confirming() {
    let (fake, entered, release) = pause_adapter(Send, true);
    let f = rig_for(&fake, false);
    let allow = add(&f, Effect::Allow).await;
    let (_writer, mut outgoing) = start(&f, SEND).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();

    let revoke = revoke_allow_from_feed(&f, &allow);
    tokio::pin!(revoke);
    assert!(
        poll_once(revoke.as_mut()).await.is_pending(),
        "confirmed during Send"
    );
    assert!(f
        .planes
        .management
        .email_rules
        .list(Some(AGENT))
        .await
        .unwrap()
        .is_empty());

    release.send(()).unwrap();
    tokio::time::timeout(HANG_GUARD, revoke).await.unwrap();
    assert_eq!(receive(&mut outgoing).await.1["result"]["status"], "sent");
    writes(&fake, 1);
}

fn unconfirmed() -> Value {
    json!({
        "outcome": "save_unconfirmed",
        "message": "Access is off. Apple Mail may still finish an email or draft that was already handed to it.",
    })
}

fn access_changes(f: &Fixture) -> Vec<Value> {
    f.planes.calls.events.drain_queued_access_changes()
}

fn off_notice() -> Value {
    json!({"agent_id": AGENT, "ability": MAIL_DRAFTS, "state": "none"})
}

async fn wait_for_access_change(f: &Fixture) -> Vec<Value> {
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let changes = access_changes(f);
            if !changes.is_empty() {
                return changes;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the notice was never published")
}

async fn start_command(f: &Fixture, action: &str) -> mpsc::Receiver<Frame> {
    let (writer, outgoing) = mpsc::channel(8);
    let frame = raw(CHANNEL, 7, command(action, SEND, "", Some("mail-issue")));
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    outgoing
}

#[tokio::test]
async fn an_unsettled_send_is_reported_uncertain_but_never_confirms_the_revoke() {
    for before_event in [true, false] {
        let (fake, entered, release) = if before_event {
            pause_before_event(Send)
        } else {
            pause_adapter(Send, true)
        };
        let f = rig_for(&fake, false);
        let allow = add(&f, Effect::Allow).await;
        let (_writer, mut outgoing) = start(&f, SEND).await;
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        tokio::time::pause();

        // The second delivery finds the rule already gone, and still has to
        // wait for the same outstanding call.
        for delivery in ["first", "second"] {
            let revoke = crate::grant_revokes::mail_test_feed::deliver(&f.planes, &allow);
            tokio::pin!(revoke);
            assert!(poll_once(revoke.as_mut()).await.is_pending(), "{delivery}");
            tokio::time::advance(Duration::from_millis(600)).await;
            assert!(poll_once(revoke.as_mut()).await.is_pending(), "{delivery}");
            tokio::time::advance(Duration::from_millis(101)).await;
            assert_eq!(
                poll_once(revoke.as_mut()).await,
                Poll::Ready(None),
                "{delivery} delivery was confirmed over an outstanding Send"
            );
        }
        assert_eq!(fake.steps().contains(&Send), !before_event);

        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["result"]["status"], "uncertain");
        assert_eq!(reply["effect_status"], "effect_indeterminate");
        assert_audit(&f, "uncertain", None).await;

        release.send(()).unwrap();
        revoke_allow_from_feed(&f, &allow).await;
        writes(&fake, 1);
        tokio::time::resume();
    }
}

#[tokio::test]
async fn an_ability_withdrawal_stays_unconfirmed_until_the_unsent_event_call_returns() {
    for (action, event) in [("create_draft", Save), ("send", Send)] {
        let (fake, entered, release) = pause_before_event(event);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let mut outgoing = start_command(&f, action).await;
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();

        for attempt in 0..2 {
            assert_eq!(
                withdraw_mail_ability(&f, AGENT, CHANNEL + 1).await,
                unconfirmed(),
                "{action}, attempt {attempt}"
            );
            assert_eq!(access_changes(&f), Vec::<Value>::new());
        }
        assert!(!fake.steps().contains(&event));
        assert_eq!(
            receive(&mut outgoing).await.1["result"]["status"],
            "uncertain"
        );

        // A repeat already waiting when the call returns owes the notice now,
        // and must have published it by the time it confirms.
        let repeat = revoke_mail_ability(&f, AGENT, CHANNEL + 1);
        tokio::pin!(repeat);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), repeat.as_mut())
                .await
                .is_err()
        );
        release.send(()).unwrap();
        repeat.await;
        assert!(fake.steps().contains(&event));
        assert_eq!(access_changes(&f), [off_notice()]);
        revoke_mail_ability(&f, AGENT, CHANNEL + 1).await;
        assert_eq!(access_changes(&f), Vec::<Value>::new());
    }
}

/// Pause as [`pause_before_event`] does. Once released, the event call ends by
/// timing out.
fn pause_before_timeout(step: Step) -> Paused {
    let (mut fake, entered, release) = pause_before_event(step);
    fake.hook = Some(Arc::new(move |actual| {
        (actual == step).then_some(Change::TimedOut)
    }));
    (fake, entered, release)
}

#[tokio::test]
async fn an_ability_withdrawal_that_waited_on_a_timed_out_call_is_unconfirmed_once() {
    for (action, event) in [("create_draft", Save), ("send", Send)] {
        let (fake, entered, release) = pause_before_timeout(event);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let mut outgoing = start_command(&f, action).await;
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        let waiting = withdraw_mail_ability(&f, AGENT, CHANNEL + 1);
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), waiting.as_mut())
                .await
                .is_err()
        );
        release.send(()).unwrap();
        assert_eq!(waiting.await, unconfirmed(), "{action}");
        assert_eq!(
            receive(&mut outgoing).await.1["result"]["status"],
            "uncertain"
        );
        revoke_mail_ability(&f, AGENT, CHANNEL + 1).await;
        assert_eq!(wait_for_access_change(&f).await, [off_notice()]);
    }
}

#[tokio::test]
async fn a_feed_revoke_that_waited_on_a_timed_out_send_is_confirmed_on_the_next_pass() {
    let (fake, entered, release) = pause_before_timeout(Send);
    let f = rig_for(&fake, false);
    let allow = add(&f, Effect::Allow).await;
    let (_writer, mut outgoing) = start(&f, SEND).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    let first = crate::grant_revokes::mail_test_feed::deliver(&f.planes, &allow);
    tokio::pin!(first);
    assert!(poll_once(first.as_mut()).await.is_pending());
    release.send(()).unwrap();
    assert_eq!(first.await, None, "a timeout was confirmed as a return");
    assert_eq!(
        receive(&mut outgoing).await.1["result"]["status"],
        "uncertain"
    );
    revoke_allow_from_feed(&f, &allow).await;
}

#[tokio::test]
async fn a_rule_removed_by_the_feed_stays_listed_but_covers_no_new_send() {
    let (fake, entered, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    let allow = add(&f, Effect::Allow).await;
    let rules = &f.planes.management.email_rules;
    let before = rules.list_for_permissions(Some(AGENT)).await.unwrap();
    assert_eq!(before.len(), 1);
    let (_writer, mut outgoing) = start(&f, SEND).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    let first = crate::grant_revokes::mail_test_feed::deliver(&f.planes, &allow).await;
    assert_eq!(first, None);
    assert_eq!(
        rules.list_for_permissions(Some(AGENT)).await.unwrap(),
        before
    );
    assert!(rules.list(Some(AGENT)).await.unwrap().is_empty());

    // The same email again has to be approved, which this rig can't ask for.
    let second = command("send", SEND, "", Some("send-after-removal"));
    let reply = exchange(&f, raw(CHANNEL, 8, second)).await.1;
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    assert!(!fake.steps().contains(&Send));

    release.send(()).unwrap();
    revoke_allow_from_feed(&f, &allow).await;
    assert_eq!(rules.list_for_permissions(Some(AGENT)).await.unwrap(), []);
    assert_eq!(
        receive(&mut outgoing).await.1["result"]["status"],
        "uncertain"
    );
    writes(&fake, 1);
}

#[tokio::test]
async fn an_off_notice_waits_for_the_send_and_the_withdrawal_that_settles_publishes_it() {
    let (fake, entered, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let mut outgoing = start_command(&f, "send").await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    let revoke = revoke_mail_ability(&f, AGENT, CHANNEL + 1);
    tokio::pin!(revoke);
    // Drive the request until the row is gone; it then waits for the Send.
    tokio::time::timeout(
        HANG_GUARD,
        poll_fn(|cx| {
            assert!(revoke.as_mut().poll(cx).is_pending());
            let gone = f
                .store()
                .snapshot(AGENT, MAIL_DRAFTS)
                .unwrap()
                .row
                .is_none();
            if gone {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        access_changes(&f),
        Vec::<Value>::new(),
        "published during Send"
    );
    release.send(()).unwrap();
    revoke.await;
    assert_eq!(access_changes(&f), [off_notice()]);
    assert_eq!(receive(&mut outgoing).await.1["result"]["status"], "sent");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(access_changes(&f), Vec::<Value>::new(), "published twice");
}

#[tokio::test]
async fn an_unconfirmed_off_notice_is_published_when_the_call_returns_without_a_retry() {
    let (fake, entered, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let _outgoing = start_command(&f, "send").await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    assert_eq!(
        withdraw_mail_ability(&f, AGENT, CHANNEL + 1).await,
        unconfirmed()
    );
    assert_eq!(access_changes(&f), Vec::<Value>::new());
    release.send(()).unwrap();
    assert_eq!(wait_for_access_change(&f).await, [off_notice()]);
    // The notice is spent, so repeating the withdrawal publishes nothing.
    revoke_mail_ability(&f, AGENT, CHANNEL + 1).await;
    assert_eq!(access_changes(&f), Vec::<Value>::new());
}

#[tokio::test]
async fn an_off_notice_that_finds_the_queue_full_is_lost_but_the_withdrawal_is_confirmed() {
    let (fake, entered, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let _outgoing = start_command(&f, "send").await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    assert_eq!(
        withdraw_mail_ability(&f, AGENT, CHANNEL + 1).await,
        unconfirmed()
    );
    let filler = crate::ability_grants::CommittedChange {
        agent_id: "filler".into(),
        ability: MAIL_DRAFTS.into(),
        state: crate::ability_grants::AccessState::Granted,
        row_removed: false,
    };
    while f
        .planes
        .calls
        .events
        .ability_access_batch(std::slice::from_ref(&filler))
    {}
    release.send(()).unwrap();
    revoke_mail_ability(&f, AGENT, CHANNEL + 1).await;
    assert!(!access_changes(&f).contains(&off_notice()));
    // The lost notice is not queued again once there is room.
    revoke_mail_ability(&f, AGENT, CHANNEL + 1).await;
    assert_eq!(access_changes(&f), Vec::<Value>::new());
}

#[tokio::test]
async fn a_new_grant_cancels_the_off_notice_of_an_unconfirmed_withdrawal() {
    let (fake, entered, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let _outgoing = start_command(&f, "send").await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    assert_eq!(
        withdraw_mail_ability(&f, AGENT, CHANNEL + 1).await,
        unconfirmed()
    );
    seed(&f);
    release.send(()).unwrap();
    tokio::time::timeout(HANG_GUARD, async {
        while !fake.steps().contains(&Send) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        access_changes(&f),
        Vec::<Value>::new(),
        "a stale off notice followed the new grant"
    );
    // The next withdrawal is a separate change with its own notice.
    revoke_mail_ability(&f, AGENT, CHANNEL + 1).await;
    assert_eq!(wait_for_access_change(&f).await, [off_notice()]);
}

#[tokio::test]
async fn an_agent_release_waits_for_a_mail_call_that_outlives_its_reply() {
    for (action, event) in [("create_draft", Save), ("send", Send)] {
        let (fake, entered, release) = pause_before_event(event);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let mut outgoing = start_command(&f, action).await;
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        withdraw_mail_ability(&f, AGENT, CHANNEL + 1).await;
        assert_eq!(
            receive(&mut outgoing).await.1["result"]["status"],
            "uncertain"
        );

        let ended = f.planes.agent_data.calls_ended_for_test(AGENT);
        tokio::pin!(ended);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), ended.as_mut())
                .await
                .is_err(),
            "{action}: a release could confirm over the running Mail call"
        );
        release.send(()).unwrap();
        tokio::time::timeout(HANG_GUARD, ended).await.unwrap();
        assert!(fake.steps().contains(&event));
    }
}

#[tokio::test]
async fn a_matching_block_waits_for_a_send_approved_once() {
    let (fake, paused, release) = pause_before_event(Send);
    let f = rig_for(&fake, true);
    let (waiting, approval) = review::scripted_file(&f);
    let (_writer, mut outgoing) = start(&f, SEND).await;
    entered(waiting).await;
    approval
        .send(review::requester_approve(&review::filed(&f), "phone.json"))
        .unwrap();
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();

    // No Allow covers this Send, so withdrawing Allows does not wait for it.
    let handoffs = &f.planes.management.email_rules.handoffs;
    let covered = handoffs.covered().wait();
    tokio::pin!(covered);
    assert!(poll_once(covered).await.is_ready());
    let allow = add(&f, Effect::Allow).await;
    let removal = revoke_allow_from_feed(&f, &allow);
    tokio::pin!(removal);
    assert!(poll_once(removal).await.is_ready());

    let block = add(&f, Effect::Block);
    tokio::pin!(block);
    assert!(
        poll_once(block.as_mut()).await.is_pending(),
        "the Block was confirmed over a Send it matches"
    );
    release.send(()).unwrap();
    tokio::time::timeout(HANG_GUARD, block).await.unwrap();
    assert!(fake.steps().contains(&Send));
    assert_eq!(receive(&mut outgoing).await.1["result"]["status"], "sent");
}

#[tokio::test]
async fn a_block_waits_for_any_one_recipient_whatever_the_letter_case_of_its_domain() {
    const TO: &str = r#"{"from":"From@example.net","to":["first@example.org","Other@Example.COM"],"subject":"Subject","body":"Body"}"#;
    let (fake, paused, release) = pause_before_event(Send);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let (_writer, mut outgoing) = start(&f, TO).await;
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();

    let mut waiting = Vec::new();
    for (kind, value, matches) in [
        ("exact", "first@EXAMPLE.org", true),
        ("exact", "Other@example.com", true),
        ("domain", "EXAMPLE.com", true),
        // The part before the @ keeps its letter case, as for the send itself.
        ("exact", "other@example.com", false),
        ("domain", "example.net", false),
    ] {
        let recipients = RecipientScope::parse(kind, Some(value)).unwrap();
        let f = &f;
        let mut block = Box::pin(async move { add_for(f, Effect::Block, &recipients).await });
        assert_eq!(
            poll_once(block.as_mut()).await.is_pending(),
            matches,
            "{kind} {value}"
        );
        if matches {
            waiting.push(block);
        }
    }
    release.send(()).unwrap();
    for block in waiting {
        tokio::time::timeout(HANG_GUARD, block).await.unwrap();
    }
    assert_eq!(receive(&mut outgoing).await.1["result"]["status"], "sent");
}

#[tokio::test]
async fn a_grant_withdrawn_while_the_message_is_built_stops_the_next_write() {
    for action in ["create_draft", "send"] {
        for (stage, before) in [
            (Accounts, vec![Accounts]),
            (ListSignatures, built()[..2].to_vec()),
            (Make, built()[..3].to_vec()),
            (SetSubject, built()[..5].to_vec()),
            // Once the signature is in the person's list, it is also deleted.
            (
                MakeSignature,
                [&built()[..8], &[DeleteSignature, ListAgain]].concat(),
            ),
            (
                ReadSignature,
                [&built()[..9], &[DeleteSignature, ListAgain]].concat(),
            ),
            (
                NameBefore,
                [&built()[..10], &[DeleteSignature, ListAgain]].concat(),
            ),
            (
                SetSignature,
                [&built()[..11], &[DeleteSignature, ListAgain]].concat(),
            ),
        ] {
            let mut fake = Fake::default();
            let mut f = rig_for(&fake, false);
            let store = Arc::clone(f.planes.management.ability_grants.as_ref().unwrap());
            fake.hook = Some(Arc::new(move |step| {
                if step == stage {
                    store.revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
                }
                None
            }));
            with_adapter(&mut f, fake.driver());
            add(&f, Effect::Allow).await;
            let mut outgoing = start_command(&f, action).await;
            let reply = receive(&mut outgoing).await.1;
            assert_eq!(reply["outcome"], "withdrawn", "{action} at {stage:?}");
            assert_eq!(fake.steps(), before, "{action} at {stage:?}");
            assert_eq!(fake.signatures(), Vec::<String>::new());
            let made = !matches!(stage, Accounts | ListSignatures);
            assert_eq!(reply["residual_message"] == true, made, "{stage:?}");
        }
    }
}

#[tokio::test]
async fn a_matching_block_is_visible_while_its_save_waits_for_send() {
    let (fake, entered, release) = pause_adapter(Send, true);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let (_writer, mut outgoing) = start(&f, SEND).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();

    let block = add(&f, Effect::Block);
    tokio::pin!(block);
    assert!(poll_once(block.as_mut()).await.is_pending());
    let rules = f
        .planes
        .management
        .email_rules
        .list(Some(AGENT))
        .await
        .unwrap();
    assert!(rules.iter().any(|rule| rule.effect == Effect::Block));
    let reply = exchange(
        &f,
        raw(
            CHANNEL,
            8,
            command("send", SEND, "", Some("send-after-block")),
        ),
    )
    .await
    .1;
    assert_eq!(reply["outcome"], "blocked_by_rule");
    writes(&fake, 1);

    release.send(()).unwrap();
    tokio::time::timeout(HANG_GUARD, block).await.unwrap();
    assert_eq!(receive(&mut outgoing).await.1["result"]["status"], "sent");
}

#[tokio::test]
async fn confirmed_allow_withdrawal_prevents_issue_but_never_recalls_an_issued_send() {
    for (after_issue, replacement) in [(false, false), (false, true), (true, false)] {
        let stage = if after_issue { Send } else { FinalReadBack };
        let (fake, paused, release) = pause_adapter(stage, after_issue);
        let f = rig_for(&fake, false);
        let allow = add(&f, Effect::Allow).await;
        let (_writer, mut outgoing) = start(&f, SEND).await;
        tokio::time::timeout(HANG_GUARD, paused.notified())
            .await
            .unwrap();
        assert_eq!(fake.terminal().witness.committed(), after_issue);
        let revoke = revoke_allow_from_feed(&f, &allow);
        tokio::pin!(revoke);
        if after_issue {
            assert!(poll_once(revoke.as_mut()).await.is_pending());
            release.send(()).unwrap();
        }
        tokio::time::timeout(HANG_GUARD, revoke).await.unwrap();
        if replacement {
            assert_ne!(add(&f, Effect::Allow).await, allow);
        }
        if !after_issue {
            release.send(()).unwrap();
        }
        let reply = receive(&mut outgoing).await.1;
        let outcome = if after_issue {
            assert_eq!(reply["result"]["status"], "sent");
            "sent"
        } else {
            assert_eq!(reply, left(json!({"outcome":"withdrawn"})));
            assert_eq!(fake.events().last(), Some(&(FinalSignature, Some(0))));
            "withdrawn"
        };
        writes(&fake, usize::from(after_issue));
        evidence(&fake, true, after_issue);
        assert_audit(&f, outcome, None).await;
        no_card_or_read(&f);
    }
}

#[tokio::test]
async fn a_covered_send_requires_drain_readiness_at_the_issue_callback() {
    let (fake, paused, release) = pause_at(Send);
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let (_writer, mut outgoing) = start(&f, SEND).await;
    tokio::time::timeout(HANG_GUARD, paused.notified())
        .await
        .unwrap();
    f.planes.management.agent_grants().revoke_drain.begin();
    release.send(()).unwrap();
    assert_eq!(
        receive(&mut outgoing).await.1,
        left(json!({"outcome":"withdrawn"}))
    );
    writes(&fake, 0);
    evidence(&fake, true, false);
    assert_audit(&f, "withdrawn", None).await;
}

async fn revoke_mail_ability(f: &Fixture, agent: &str, channel: u16) {
    assert_eq!(
        withdraw_mail_ability(f, agent, channel).await,
        json!({"result":{"state":"none"}})
    );
}

pub(super) async fn withdraw_mail_ability(f: &Fixture, agent: &str, channel: u16) -> Value {
    let params = json!({"agent_id": agent, "ability": MAIL_DRAFTS});
    let reply = settings_call(f, channel, "ability_access.revoke", params).await;
    assert!(f
        .store()
        .snapshot(agent, MAIL_DRAFTS)
        .unwrap()
        .row
        .is_none());
    reply
}

async fn settings_call(f: &Fixture, channel: u16, method: &str, params: Value) -> Value {
    use subc_protocol::{peer::OperatorApp, BindIdentity, Principal, RouteTarget};

    let mut facts = crate::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "settings"),
        Some(Principal::Direct),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    f.planes.routes.insert(channel, 1, facts);
    let (kind, reply) = exchange(
        f,
        raw(
            channel,
            7,
            serde_json::to_vec(&json!({"method": method, "params": params})).unwrap(),
        ),
    )
    .await;
    assert_eq!(kind, FrameType::Response);
    reply
}

/// The `ability_access.list` rows and the Mail Drafts `ability_access.get`
/// result for one agent.
async fn read_access(f: &Fixture, agent: &str) -> (Vec<Value>, Value) {
    let params = json!({"agent_id": agent});
    let list = settings_call(f, CHANNEL + 1, "ability_access.list", params).await;
    let params = json!({"agent_id": agent, "ability": MAIL_DRAFTS});
    let get = settings_call(f, CHANNEL + 1, "ability_access.get", params).await;
    let rows = list["result"]["abilities"].as_array().unwrap().clone();
    (rows, get["result"].clone())
}

#[tokio::test]
async fn list_and_get_mark_the_mail_row_only_between_a_withdrawal_and_the_end_of_the_call() {
    for (action, event) in [("create_draft", Save), ("send", Send)] {
        let (fake, entered, release) = pause_before_event(event);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let _outgoing = start_command(&f, action).await;
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        // While access is on, an outstanding call is not a withdrawal.
        let granted = read_access(&f, AGENT).await;
        assert_eq!(granted.1, json!({"state": "granted"}));
        assert!(!json!(granted.0).to_string().contains("withdrawal"));
        let other = read_access(&f, "another-fonso").await;

        assert_eq!(
            withdraw_mail_ability(&f, AGENT, CHANNEL + 1).await,
            unconfirmed()
        );
        let (rows, get) = read_access(&f, AGENT).await;
        let message = unconfirmed()["message"].clone();
        assert_eq!(
            get,
            json!({"state": "none", "withdrawal": "unconfirmed", "message": message})
        );
        // The other agent has no grants either, so only the mark may differ.
        let unmarked: Vec<_> = rows
            .into_iter()
            .map(|mut row| {
                let mark = ["withdrawal", "message"]
                    .map(|member| row.as_object_mut().unwrap().remove(member));
                let expected = if row["ability"] == MAIL_DRAFTS {
                    [Some(json!("unconfirmed")), Some(message.clone())]
                } else {
                    [None, None]
                };
                assert_eq!(mark, expected, "{row}");
                row
            })
            .collect();
        assert_eq!(unmarked, other.0);
        assert_eq!(read_access(&f, "another-fonso").await, other);

        release.send(()).unwrap();
        // The waiting withdrawal is confirmed once the call has ended.
        revoke_mail_ability(&f, AGENT, CHANNEL + 1).await;
        assert_eq!(read_access(&f, AGENT).await, other, "{action}");
    }
}

#[tokio::test]
async fn settings_withdrawal_serializes_with_each_final_issue_and_regrant_cannot_restore_it() {
    for (action, event, success) in [("create_draft", Save, "created"), ("send", Send, "sent")] {
        for (stage, after_issue, regrant) in [
            (FinalReadBack, false, false),
            (event, false, true),
            (event, true, false),
        ] {
            let (fake, paused, release) = pause_adapter(stage, after_issue);
            let f = rig_for(&fake, false);
            let other = "another-fonso";
            if after_issue {
                let mut row = f.store().snapshot(AGENT, MAIL_DRAFTS).unwrap().row.unwrap();
                row.agent_id = other.into();
                let stamp = f.store().snapshot(other, MAIL_DRAFTS).unwrap().stamp;
                assert!(f.store().compare_and_write(row, stamp).unwrap().is_some());
            }
            if event == Send {
                add(&f, Effect::Allow).await;
            }
            let (writer, mut outgoing) = mpsc::channel(8);
            let frame = raw(CHANNEL, 7, command(action, SEND, "", Some("mail-issue")));
            crate::handle_frame_for_test(frame, &writer, &f.planes)
                .await
                .unwrap();
            tokio::time::timeout(HANG_GUARD, paused.notified())
                .await
                .unwrap();
            assert_eq!(fake.terminal().witness.committed(), after_issue);
            let revoke = revoke_mail_ability(&f, AGENT, CHANNEL + 1);
            tokio::pin!(revoke);
            if after_issue {
                tokio::time::timeout(
                    HANG_GUARD,
                    poll_fn(|cx| {
                        assert!(
                            revoke.as_mut().poll(cx).is_pending(),
                            "Settings confirmed during the Apple Event"
                        );
                        if f.store()
                            .snapshot(AGENT, MAIL_DRAFTS)
                            .unwrap()
                            .row
                            .is_none()
                        {
                            Poll::Ready(())
                        } else {
                            Poll::Pending
                        }
                    }),
                )
                .await
                .unwrap();
                assert!(matches!(
                    f.store()
                        .resolve_named(
                            AGENT,
                            "@cortexkit/ability-mail",
                            || Ok::<_, ()>(Some(())),
                            |_| Default::default(),
                            |_| {},
                        )
                        .unwrap(),
                    crate::ability_grants::NamedResolution::Resolved { .. }
                ));
                tokio::time::timeout(HANG_GUARD, revoke_mail_ability(&f, other, CHANNEL + 2))
                    .await
                    .unwrap();
                release.send(()).unwrap();
            }
            tokio::time::timeout(HANG_GUARD, revoke).await.unwrap();
            if regrant {
                seed(&f);
            }
            if !after_issue {
                release.send(()).unwrap();
            }
            let reply = receive(&mut outgoing).await.1;
            let steps = fake.steps();
            let outcome = if after_issue {
                assert_eq!(reply["result"]["status"], success);
                assert_eq!(snapshot(&f, "mail-issue").state, CallState::Replied);
                assert_eq!(steps.contains(&Id), event == Save);
                success
            } else {
                assert_eq!(reply["outcome"], "withdrawn");
                assert_eq!(reply["residual_message"], true);
                assert_eq!(snapshot(&f, "mail-issue").state, CallState::Unknown);
                assert_eq!(fake.events().last(), Some(&(FinalSignature, Some(0))));
                assert!(!steps.contains(&Id));
                "withdrawn"
            };
            assert_eq!(
                steps.iter().filter(|&&s| s == event).count(),
                usize::from(after_issue)
            );
            assert!(!steps.contains(&if event == Save { Send } else { Save }));
            evidence(&fake, true, after_issue);
            let rows = audit(&f).await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["command"], action);
            assert_eq!(rows[0]["outcome"], outcome);
            no_card_or_read(&f);
        }
    }
}

#[tokio::test]
async fn real_terminal_before_or_after_mark_does_not_replace_the_workers_end_and_audit() {
    for after_mark in [false, true] {
        let (fake, entering, release) = pause_at(if after_mark { FinalReadBack } else { ReadBack });
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let (writer, mut outgoing) = start(&f, SEND).await;
        tokio::time::timeout(HANG_GUARD, entering.notified())
            .await
            .unwrap();
        cancel(&f, &writer).await;
        let terminal = receive(&mut outgoing).await.1;
        if after_mark {
            assert_eq!(terminal["outcome"], "dispatch_outcome_unknown");
            assert_eq!(terminal["effect_status"], "effect_indeterminate");
            assert_eq!(terminal["remedy"], "read the state before retrying");
            assert_eq!(snapshot(&f, "send-key").state, CallState::Unknown);
        } else {
            assert_eq!(terminal["outcome"], "cancelled");
        }
        assert!(audit(&f).await.is_empty());
        release.send(()).unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            while audit(&f).await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_audit(&f, if after_mark { "sent" } else { "cancelled" }, None).await;
        writes(&fake, usize::from(after_mark));
        assert!(outgoing.try_recv().is_err());
    }
}

#[tokio::test]
async fn flow_sends_without_borrowing_a_session_only_when_covered() {
    for effect in [None, Some(Effect::Allow), Some(Effect::Block)] {
        let fake = Fake::default();
        let f = rig_for(&fake, true);
        f.bind(
            CHANNEL,
            "flow-send",
            true,
            Some(AGENT),
            true,
            ABILITY_USE_CAPABILITY,
        );
        if let Some(effect) = effect {
            add(&f, effect).await;
        }
        let reply = send(&f, SEND).await;
        match effect {
            Some(Effect::Allow) => {
                assert_eq!(reply["result"]["status"], "sent", "{reply}");
                writes(&fake, 1);
            }
            other => {
                let expected = if other.is_some() {
                    "blocked_by_rule"
                } else {
                    "review_unavailable"
                };
                assert_eq!(reply["outcome"], expected, "{reply}");
                assert_eq!(fake.steps(), [Accounts]);
            }
        }
        no_card_or_read(&f);
        assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);
    }
}

#[tokio::test]
async fn a_spent_adapter_budget_ends_the_send_and_only_a_made_message_is_left() {
    for (stage, change, made) in [
        (Accounts, Change::Spend(Duration::from_secs(29)), false),
        (MakeSignature, Change::SpendBudget, true),
        (ReadBack, Change::SpendBudget, true),
        (ReReadAccounts, Change::SpendBudget, true),
        (SaveBeforeSend, Change::SpendBudget, true),
    ] {
        let fake = fake_at(stage, change);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let reply = send(&f, SEND).await;
        assert_eq!(reply["outcome"], "expired", "{stage:?}");
        assert_eq!(reply["residual_message"] == true, made, "{stage:?}");
        assert_eq!(fake.steps().contains(&Make), made);
        writes(&fake, 0);
        evidence(&fake, false, false);
        assert_audit(&f, "expired", None).await;
    }
}

/// The Save before the commit isn't what the person allowed, so a withdrawal is
/// confirmed while it still runs. The email must not go out afterwards.
#[tokio::test]
async fn a_withdrawal_during_the_save_before_sending_is_confirmed_at_once_and_prevents_send() {
    for withdrawal in ["ability", "allow", "block", "drain", "cancel"] {
        let (fake, paused, release) = pause_at(SaveBeforeSend);
        let f = rig_for(&fake, false);
        let allow = add(&f, Effect::Allow).await;
        let (writer, mut outgoing) = start(&f, SEND).await;
        tokio::time::timeout(HANG_GUARD, paused.notified())
            .await
            .unwrap();
        evidence(&fake, false, false);
        let handoffs = &f.planes.management.email_rules.handoffs;
        assert!(!handoffs.outstanding(AGENT), "{withdrawal}");
        let withdraw = async {
            match withdrawal {
                "ability" => revoke_mail_ability(&f, AGENT, CHANNEL + 1).await,
                "allow" => revoke_allow_from_feed(&f, &allow).await,
                "block" => drop(add(&f, Effect::Block).await),
                "drain" => f.planes.management.agent_grants().revoke_drain.begin(),
                _ => cancel(&f, &writer).await,
            }
        };
        tokio::time::timeout(HANG_GUARD, withdraw).await.unwrap();
        release.send(()).unwrap();
        let outcome = match withdrawal {
            "block" => "blocked_by_rule",
            "cancel" => "cancelled",
            _ => "withdrawn",
        };
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["outcome"], outcome, "{withdrawal}: {reply}");
        // The outer reply to a cancel comes before the worker has ended.
        tokio::time::timeout(HANG_GUARD, async {
            while audit(&f).await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_audit(&f, outcome, None).await;
        assert_eq!(audit(&f).await[0]["residual_message"], true);
        evidence(&fake, false, false);
        writes(&fake, 0);
    }
}

/// The rules and the grant are checked again right before that Save.
#[tokio::test]
async fn a_withdrawal_before_the_save_before_sending_prevents_it() {
    for withdrawal in ["ability", "allow", "block"] {
        let (fake, paused, release) = pause_at(ReReadAccounts);
        let f = rig_for(&fake, false);
        let allow = add(&f, Effect::Allow).await;
        let (_writer, mut outgoing) = start(&f, SEND).await;
        tokio::time::timeout(HANG_GUARD, paused.notified())
            .await
            .unwrap();
        match withdrawal {
            "ability" => revoke_mail_ability(&f, AGENT, CHANNEL + 1).await,
            "allow" => revoke_allow_from_feed(&f, &allow).await,
            _ => drop(add(&f, Effect::Block).await),
        }
        release.send(()).unwrap();
        receive(&mut outgoing).await;
        assert_eq!(fake.steps(), built(), "{withdrawal}");
    }
}
