use super::*;
use crate::ability::MAIL_DRAFTS;

const WITHDRAWALS: [&str; 5] = ["ability", "block", "block and unblock", "drain", "cancel"];

async fn withdraw(f: &Fixture, writer: &mpsc::Sender<Frame>, what: &str) {
    match what {
        "ability" => drop(f.store().revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap()),
        "block" => drop(add(f, Effect::Block).await),
        "block and unblock" => {
            let block = add(f, Effect::Block).await;
            crate::permissions::remove_local_rule(&f.planes, &block).await;
        }
        "drain" => f.planes.management.agent_grants().revoke_drain.begin(),
        "cancel" => cancel(f, writer).await,
        "other computer" | "no computer" => {
            let abilities = &f.planes.management.abilities;
            assert!(
                cerebellum_ability_service::for_tests::ability::mail_computer_has_initial_id(
                    abilities
                )
            );
            let current = (what == "other computer")
                .then(|| ComputerId::from_connected_devices_self("0".repeat(32)).unwrap());
            cerebellum_ability_service::for_tests::ability::set_current_mail_computer(
                abilities, current,
            );
        }
        "the rule" => {
            let saved = rules(f).await.pop().unwrap();
            let revoked =
                crate::module_runtime::revokes::mail_test_feed::revoke(&f.planes, &saved.rule_id)
                    .await;
            assert_eq!(revoked["outcome"], "revoked");
        }
        _ => unreachable!("{what}"),
    }
}

fn outcome(what: &str) -> &'static str {
    match what {
        "block" => "blocked_by_rule",
        "cancel" => "cancelled",
        "no computer" => "consent_unavailable",
        _ => "withdrawn",
    }
}

async fn allows(f: &Fixture) -> usize {
    let rules = rules(f).await;
    rules.iter().filter(|r| r.effect == Effect::Allow).count()
}

async fn paused(entering: &tokio::sync::Notify) {
    tokio::time::timeout(HANG_GUARD, entering.notified())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_withdrawal_between_the_answer_and_the_save_prevents_both() {
    for what in WITHDRAWALS
        .into_iter()
        .chain(["other computer", "no computer"])
    {
        let (fake, entering, release) = pause_at_pass(ReReadAccounts, 1);
        let f = rig_with(&fake);
        let asked = ask(&f, TO_ZOE).await;
        f.service.then(
            WITHDRAW,
            Reply::Result(json!({"elicitation_id": "el_1", "state": "answered"})),
        );
        let record = always(&asked.card, "phone.json");
        let (writer, mut outgoing) = asked.answer(record);
        paused(&entering).await;
        withdraw(&f, &writer, what).await;
        release.send(()).unwrap();
        let reply = receive(&mut outgoing).await.1;
        let expected = if what == "no computer" {
            json!({"outcome": "consent_unavailable", "retryable": true})
        } else {
            json!({"outcome": outcome(what)})
        };
        assert_eq!(reply, expected, "{what}");
        let row = audited(&f).await;
        assert_eq!(row["how"], outcome(what));
        assert!(row.get("rule_id").is_none(), "{what}");
        assert_eq!(allows(&f).await, 0, "{what}");
        assert_eq!(fake.steps(), [Accounts, ReReadAccounts], "{what}");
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

/// Answer the card while another call uses Mail's signatures, and return once
/// this call waits for its turn.
async fn answer_and_wait_for_mail(
    f: &Fixture,
    fake: &Fake,
    asked: Asked,
) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
    let record = always(&asked.card, "phone.json");
    let before = fake.lock_users();
    let (writer, outgoing) = asked.answer(record);
    tokio::time::timeout(HANG_GUARD, async {
        while fake.lock_users() == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(rules(f).await.is_empty());
    assert_eq!(fake.steps(), [Accounts]);
    (writer, outgoing)
}

#[tokio::test]
async fn a_withdrawal_while_the_call_waits_for_its_turn_in_mail_prevents_both() {
    for what in WITHDRAWALS.into_iter().chain(["other computer"]) {
        let fake = Fake::sole_owner();
        let f = rig_with(&fake);
        let asked = ask(&f, TO_ZOE).await;
        f.service.then(
            WITHDRAW,
            Reply::Result(json!({"elicitation_id": "el_1", "state": "answered"})),
        );
        let other_call = fake.other_call();
        let (writer, mut outgoing) = answer_and_wait_for_mail(&f, &fake, asked).await;
        withdraw(&f, &writer, what).await;
        drop(other_call);
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply, json!({"outcome": outcome(what)}), "{what}");
        let row = audited(&f).await;
        assert_eq!(
            row["how"],
            if what == "cancel" {
                "stopped"
            } else {
                outcome(what)
            }
        );
        assert!(row.get("rule_id").is_none(), "{what}");
        assert_eq!(allows(&f).await, 0, "{what}");
        let made = |step: &Step| !matches!(step, Accounts | ReReadAccounts);
        assert!(!fake.steps().iter().any(made), "{what}: {:?}", fake.steps());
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
async fn the_rule_is_saved_once_the_call_has_its_turn_in_mail() {
    let fake = Fake::sole_owner();
    let f = rig_with(&fake);
    let asked = ask(&f, TO_ZOE).await;
    let other_call = fake.other_call();
    let (_writer, mut outgoing) = answer_and_wait_for_mail(&f, &fake, asked).await;
    drop(other_call);
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!(reply["rule_saved"], true);
    assert_eq!(allows(&f).await, 1);
    assert_eq!(
        fake.steps()[..4],
        [Accounts, ReReadAccounts, ListSignatures, Make]
    );
}

#[tokio::test(start_paused = true)]
async fn a_turn_in_mail_that_comes_too_late_saves_and_sends_nothing() {
    let fake = Fake::sole_owner();
    let mut f = rig_with(&fake);
    let driver = fake.driver_with(|context| {
        context.set_deadline_for_test(Instant::now() + Duration::from_secs(60));
    });
    with_adapter(&mut f, driver);
    let asked = ask(&f, TO_ZOE).await;
    f.service.then(
        WITHDRAW,
        Reply::Result(json!({"elicitation_id": "el_1", "state": "answered"})),
    );
    let other_call = fake.other_call();
    let (_writer, mut outgoing) = answer_and_wait_for_mail(&f, &fake, asked).await;
    // Making and sending the message need a little more than the last second.
    tokio::time::advance(Duration::from_secs(59)).await;
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply, json!({"outcome": "expired"}));
    drop(other_call);
    assert!(rules(&f).await.is_empty());
    assert_eq!(fake.steps(), [Accounts]);
}

/// The store's lock is held and the ability was just checked.
#[tokio::test]
async fn a_withdrawal_while_the_save_holds_the_rules_still_prevents_it() {
    for what in ["ability", "drain", "cancel", "mail limit"] {
        let mut fake = Fake::sole_owner();
        let mut f = rig_with(&fake);
        let management = Arc::clone(&f.planes.management);
        let grants = Arc::clone(management.abilities.ability_grants.as_ref().unwrap());
        let terminal: Arc<std::sync::OnceLock<Arc<dyn crate::ability::call::AbilityCall>>> =
            Arc::default();
        let stop = Arc::clone(&terminal);
        drop(management);
        let agents = Arc::clone(f.planes.management.agent_grants());
        fake.checks.read_grant = Some(Arc::new(move || match what {
            "ability" => drop(grants.revoke(AGENT, MAIL_DRAFTS).unwrap()),
            "drain" => agents.revoke_drain.begin(),
            "mail limit" => grants
                .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
                .unwrap(),
            _ => {
                let _ = stop
                    .get()
                    .unwrap()
                    .stop(crate::terminal_arbiter::TerminalCause::Cancelled);
            }
        }));
        with_adapter(&mut f, fake.driver());
        let asked = ask(&f, TO_ZOE).await;
        assert!(terminal.set(fake.terminal()).is_ok());
        f.service.then(
            WITHDRAW,
            Reply::Result(json!({"elicitation_id": "el_1", "state": "answered"})),
        );
        let record = always(&asked.card, "phone.json");
        let (_writer, mut outgoing) = asked.answer(record);
        let reply = receive(&mut outgoing).await.1;
        let expected = if what == "mail limit" {
            crate::ability_grants::GuardRefusal::MailLimited.code()
        } else {
            outcome(what)
        };
        assert_eq!(reply, json!({"outcome": expected}), "{what}");
        assert!(audited(&f).await.get("rule_id").is_none());
        assert!(rules(&f).await.is_empty(), "{what}");
        assert_eq!(fake.steps(), [Accounts, ReReadAccounts], "{what}");
    }
}

#[tokio::test]
async fn a_block_that_waits_for_the_save_stops_the_send_and_keeps_the_rule() {
    let mut fake = Fake::sole_owner();
    let mut f = rig_with(&fake);
    let (entered, holding) = oneshot::channel();
    let (release, pause) = std::sync::mpsc::channel::<()>();
    let first = Mutex::new(Some((entered, pause)));
    fake.checks.read_grant = Some(Arc::new(move || {
        if let Some((entered, pause)) = first.lock().unwrap().take() {
            entered.send(()).unwrap();
            pause.recv_timeout(HANG_GUARD).unwrap();
        }
    }));
    with_adapter(&mut f, fake.driver());
    let asked = ask(&f, TO_ZOE).await;
    let record = always(&asked.card, "phone.json");
    let (_writer, mut outgoing) = asked.answer(record);
    super::entered(holding).await;
    let block = add(&f, Effect::Block);
    tokio::pin!(block);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), block.as_mut())
            .await
            .is_err()
    );
    release.send(()).unwrap();
    block.await;
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "blocked_by_rule", "{reply}");
    assert_eq!(reply["rule_saved"], true);
    assert_eq!(allows(&f).await, 1);
    writes(&fake, 0);
}

#[tokio::test]
async fn a_withdrawal_after_the_save_prevents_the_send_and_says_that_the_rule_was_saved() {
    for (step, pass) in [(ReReadAccounts, 2), (SaveBeforeSend, 1), (FinalReadBack, 1)] {
        for what in WITHDRAWALS.into_iter().chain(["the rule"]) {
            // Once the send is marked, a cancel can't tell whether it went out.
            if what == "cancel" && step == FinalReadBack {
                continue;
            }
            let (fake, entering, release) = pause_at_pass(step, pass);
            let f = rig_with(&fake);
            let asked = ask(&f, TO_ZOE).await;
            let record = always(&asked.card, "phone.json");
            let (writer, mut outgoing) = asked.answer(record);
            paused(&entering).await;
            assert_eq!(allows(&f).await, 1);
            withdraw(&f, &writer, what).await;
            release.send(()).unwrap();
            let reply = receive(&mut outgoing).await.1;
            if what == "block and unblock" {
                // The block is gone again and never was about this rule.
                assert_eq!(reply["result"]["status"], "sent");
                continue;
            }
            let expected = json!({
                "outcome": outcome(what), "rule_saved": true, "residual_message": true,
                "message": format!("{SAVED_NOT_SENT} {DRAFT_LEFT}"),
            });
            assert_eq!(reply, expected, "{what} at {step:?}");
            let row = audited(&f).await;
            assert_eq!(row["how"], outcome(what));
            assert!(row.get("rule_id").is_none());
            let kept = usize::from(what != "the rule");
            assert_eq!(allows(&f).await, kept, "{what} at {step:?}");
            writes(&fake, 0);
        }
    }
}

#[tokio::test]
async fn a_cancel_after_issue_says_that_the_rule_was_saved_and_the_email_is_uncertain() {
    let (fake, entering, release) = pause_with(Send, |fake, hook| {
        *fake = Fake::sole_owner();
        fake.after_issue = Some(hook);
    });
    let f = rig_with(&fake);
    let asked = ask(&f, TO_ZOE).await;
    let record = always(&asked.card, "phone.json");
    let (writer, mut outgoing) = asked.answer(record);
    paused(&entering).await;
    cancel(&f, &writer).await;
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["result"]["status"], "uncertain");
    assert_eq!(reply["effect_status"], "effect_indeterminate");
    assert_eq!(reply["rule_saved"], true);
    assert_eq!(reply["message"], SAVED_UNCERTAIN);
    release.send(()).unwrap();
    assert_eq!(audited(&f).await["how"], "sent");
    assert_eq!(allows(&f).await, 1);
}

#[tokio::test]
#[cfg(mail_reviewed)]
async fn mail_command_c11_a_stop_on_either_side_of_issue_keeps_the_saved_rule_and_effect() {
    use super::super::super::disclosure::{declare_v1, projected};
    use crate::{ability_grants::GuardRefusal, TerminalCause};

    for (after_issue, deadline, v1) in [
        (false, true, false),
        (false, false, true),
        (true, false, false),
        (true, true, true),
    ] {
        let (fake, entering, release) = if after_issue {
            pause_with(Send, |fake, hook| {
                *fake = Fake::sole_owner();
                fake.after_issue = Some(hook);
            })
        } else {
            pause_at_pass(FinalReadBack, 1)
        };
        let f = rig_with(&fake);
        if v1 {
            declare_v1(&f);
        }
        let asked = ask(&f, TO_ZOE).await;
        let record = always(&asked.card, "phone.json");
        let (writer, mut outgoing) = asked.answer(record);
        paused(&entering).await;
        if deadline {
            assert!(fake.terminal().stop(TerminalCause::Deadline));
        } else {
            cancel(&f, &writer).await;
        }
        let (_, wire) = receive(&mut outgoing).await;
        let reply = projected(&wire, v1);
        let expected = if after_issue {
            "dispatch_outcome_unknown"
        } else if deadline {
            GuardRefusal::Deadline.code()
        } else {
            "cancelled"
        };
        assert_eq!(reply["outcome"], expected, "{wire}");
        assert_eq!(reply["rule_saved"], true);
        assert!(reply.get("remedy").is_none());
        assert!(reply.get("retryable").is_none());
        if v1 {
            // A named program receives structured error detail, not a
            // successful result, for an arbiter stop.
            assert_eq!(wire["isError"], true);
            assert_eq!(wire["errorCode"], expected);
        }
        if after_issue {
            assert_eq!(reply["result"], json!({"status":"uncertain"}));
            assert_eq!(reply["effect_status"], "effect_indeterminate");
            assert_eq!(reply["message"], SAVED_UNCERTAIN);
            assert!(!wire.to_string().contains("wasn't sent"));
        } else {
            assert_eq!(reply["residual_message"], true);
            assert_eq!(reply["message"], format!("{SAVED_NOT_SENT} {DRAFT_LEFT}"));
        }
        release.send(()).unwrap();
        assert_eq!(
            audited(&f).await["how"],
            if after_issue { "sent" } else { expected }
        );
        writes(&fake, usize::from(after_issue));
        let replay = send(&f, TO_ZOE).await;
        assert_eq!(projected(&replay, v1), reply);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(mail_reviewed)]
async fn mail_command_c4_the_reservation_orders_a_rule_save_against_a_limit() {
    use super::super::super::disclosure::watched_store;
    use crate::ability_grants::mail_limit::replies::Access;
    use crate::ability_grants::GuardRefusal;
    use std::num::NonZeroU64;

    for (after, change) in [
        (false, "limit"),
        (true, "limit"),
        (false, "counter"),
        (false, "other owner"),
    ] {
        let home = ScratchDir::new("rule-reservation-authority");
        let (store, _, watch, _reads) = watched_store(home.path());
        let mut fake = Fake::sole_owner();
        let (entered, holding) = oneshot::channel();
        let (proceed, waiting) = std::sync::mpsc::channel();
        let first = Mutex::new(Some((entered, waiting)));
        let hook = Arc::new(move || {
            let (entered, waiting) = first.lock().unwrap().take().unwrap();
            entered.send(()).unwrap();
            waiting.recv_timeout(HANG_GUARD).unwrap();
        });
        if after {
            fake.checks.after_rule_reservation = Some(hook);
        } else {
            fake.checks.before_rule_reservation = Some(hook);
        }
        let f = with_store(&fake, store, AGENT);
        f.service.report_features(Some(CingulateFeatures {
            transient_preview_once: true,
            option_presence: true,
            ..Default::default()
        }));
        f.store().mail_call_records_opened(true).unwrap();
        let asked = ask(&f, TO_ZOE).await;
        let record = always(&asked.card, "phone.json");
        let (_, mut out) = asked.answer(record);
        super::entered(holding).await;
        let revision = NonZeroU64::MIN;
        if change == "counter" {
            f.store()
                .publish_mail_access(
                    AGENT,
                    *watch.subscribe().borrow(),
                    Access::from_reply(json!({
                        "sync_state": "current", "log_position": "0", "residence": "here",
                        "residence_revision": "0", "restriction_revision": "2",
                        "broad_access_restricted": false, "assignments": [],
                    }))
                    .unwrap(),
                    100,
                    101,
                )
                .unwrap();
        } else {
            let owner = if change == "limit" {
                AGENT
            } else {
                "synthetic-other-owner"
            };
            f.store().observe_mail_limit(owner, revision).unwrap();
            f.store().write_mail_registry_state().unwrap();
        }
        if change == "limit" {
            assert!(!f.store().mail_limit_drained_for_test(AGENT, revision));
        }
        proceed.send(()).unwrap();
        let reply = receive(&mut out).await.1;
        if change == "other owner" {
            assert_eq!(reply["result"]["status"], "sent", "{reply}");
            assert_eq!(rules(&f).await.len(), 1);
            writes(&fake, 1);
        } else {
            let refusal = if change == "limit" {
                GuardRefusal::MailLimited
            } else {
                GuardRefusal::MailLimitUnknown { retryable: false }
            };
            assert_eq!(reply["outcome"], refusal.code(), "{reply}");
            assert_eq!(reply.get("rule_saved"), after.then_some(&Value::Bool(true)));
            assert!(reply.get("retryable").is_none());
            assert_eq!(rules(&f).await.len(), usize::from(after));
            writes(&fake, 0);
            if change == "limit" {
                tokio::time::timeout(HANG_GUARD, async {
                    while !f.store().mail_limit_drained_for_test(AGENT, revision) {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
            }
        }
    }
}
