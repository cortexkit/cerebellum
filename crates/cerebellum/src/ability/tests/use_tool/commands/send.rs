use super::*;

use crate::{
    ability_use::host_command::mail::tests::{Change, Fake, Step, Step::*},
    cingulate_client::{double::Reply, wire},
    email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount},
};
use std::time::Duration;
use tokio::sync::oneshot;

mod races;
mod review;

const SEND: &str = r#"{"from":"From@example.net","to":["test@example.com","other@example.com"],"subject":"private-message-marker","body":"private-body-marker\n日本語\n"}"#;
const MACHINE: &str = "11223344556677889900aabbccddeeff";
const REQUEST: &str = wire::CONSENT_REQUEST;
const AWAIT: &str = wire::CONSENT_AWAIT;
const WITHDRAW: &str = wire::CONSENT_WITHDRAW;

fn rig_for(fake: &Fake, preview_once: bool) -> Fixture {
    let mut f = rig();
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .email_fixture
        .self_id = ComputerId::from_connected_devices_self(MACHINE.into());
    f.service.report_features(Some(CingulateFeatures {
        transient_preview_once: preview_once,
        ..Default::default()
    }));
    with_adapter(&mut f, fake.driver());
    seed(&f);
    f
}

async fn add(f: &Fixture, effect: Effect) -> String {
    add_for(f, effect, &RecipientScope::Anyone {}).await
}

async fn add_for(f: &Fixture, effect: Effect, recipients: &RecipientScope) -> String {
    f.planes
        .management
        .email_rules
        .add(
            Add {
                agent_id: AGENT,
                computer: &ComputerId::from_connected_devices_self(MACHINE.into()).unwrap(),
                accounts: &[ReviewedAccount {
                    mail_account_id: "private-account-id".into(),
                    addresses: vec!["From@EXAMPLE.net".into()],
                }],
                recipients,
                effect,
                replaces: None,
            },
            || true,
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
        .rule_id
}

async fn send(f: &Fixture, input: &str) -> Value {
    wire_call(f, command("send", input, "", Some("send-key")))
        .await
        .1
}

fn evidence(fake: &Fake, marked: bool, issued: bool) {
    let terminal = fake.terminal();
    assert_eq!(terminal.gate_dispatched.load(Ordering::SeqCst), marked);
    assert_eq!(terminal.witness_committed.load(Ordering::SeqCst), issued);
}

fn writes(fake: &Fake, sends: usize, deletes: usize) {
    let events = fake.events();
    assert_eq!(events.iter().filter(|(s, _)| *s == Send).count(), sends);
    assert_eq!(events.iter().filter(|(s, _)| *s == Delete).count(), deletes);
    assert!(!events.iter().any(|(s, _)| matches!(s, Save | Id)));
    for (event, target) in events {
        let expected = (!matches!(event, Accounts | Make | ReReadAccounts)).then_some(0);
        assert_eq!(target, expected, "{event:?}");
    }
}

fn fake_at(step: Step, change: Change) -> Fake {
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(move |actual| (actual == step).then_some(change)));
    fake
}

async fn assert_audit(f: &Fixture, outcome: &str, review: Option<&str>) {
    let rows = audit(f).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["command"], "send");
    assert_eq!(rows[0]["outcome"], outcome);
    assert_eq!(rows[0]["review_id"].as_str(), review);
    assert!(!rows[0].to_string().contains("private-account-id"));
}

#[tokio::test]
async fn covered_send_never_files_and_replays_while_block_stops_before_make() {
    let fake = Fake::default();
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let sent = send(&f, SEND).await;
    assert_eq!(sent["result"]["status"], "sent");
    assert_eq!(sent, send(&f, SEND).await);
    assert_eq!(snapshot(&f, "send-key").state, CallState::Replied);
    assert_eq!(
        fake.steps(),
        [
            Accounts,
            Make,
            SetSender,
            SetSubject,
            SetContent,
            AddTo,
            AddTo,
            Signature,
            ReadBack,
            ReReadAccounts,
            FinalReadBack,
            Send
        ]
    );
    evidence(&fake, true, true);
    writes(&fake, 1, 0);
    no_card_or_read(&f);
    assert_audit(&f, "sent", None).await;

    let fake = Fake::default();
    let f = rig_for(&fake, true);
    add(&f, Effect::Allow).await;
    add(&f, Effect::Block).await;
    assert_eq!(send(&f, SEND).await["outcome"], "blocked_by_rule");
    assert_eq!(snapshot(&f, "send-key").state, CallState::Refused);
    assert_eq!(fake.steps(), [Accounts]);
    evidence(&fake, false, false);
    no_card_or_read(&f);
    assert_audit(&f, "blocked_by_rule", None).await;
}

#[tokio::test]
async fn omitted_from_refuses_an_alias_added_before_send() {
    let mut fake = Fake::single_address();
    fake.hook = Some(Arc::new(|step| {
        (step == ReReadAccounts).then_some(Change::AliasAdded)
    }));
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    assert_eq!(
        send(&f, INPUT).await,
        json!({"outcome":"sender_unresolved"})
    );
    let steps = fake.steps();
    assert!(steps.starts_with(&[Accounts, Make, SetSender]), "{steps:?}");
    assert!(
        steps.ends_with(&[ReadBack, ReReadAccounts, Delete]),
        "{steps:?}"
    );
    evidence(&fake, false, false);
    writes(&fake, 0, 1);
}

#[tokio::test]
async fn send_issue_boundary_preserves_call_record_evidence_and_never_deletes_after_send() {
    for (stage, change, expected, marked, issued, deleted) in [
        (
            Accounts,
            Change::Permission,
            "automation_permission_required",
            false,
            false,
            false,
        ),
        (
            Make,
            Change::Permission,
            "automation_permission_required",
            false,
            false,
            false,
        ),
        (Make, Change::LostReply, "mail_failed", false, false, false),
        (
            ReadBack,
            Change::AppendSignature,
            "content_mismatch",
            false,
            false,
            true,
        ),
        (
            ReadBack,
            Change::Attachment,
            "content_mismatch",
            false,
            false,
            true,
        ),
        (
            ReReadAccounts,
            Change::AliasMoved,
            "sender_unresolved",
            false,
            false,
            true,
        ),
        (
            ReReadAccounts,
            Change::LostReply,
            "mail_failed",
            false,
            false,
            true,
        ),
        (
            FinalReadBack,
            Change::ExtraTo,
            "content_mismatch",
            true,
            false,
            true,
        ),
        (
            FinalReadBack,
            Change::Attachment,
            "content_mismatch",
            true,
            false,
            true,
        ),
        (
            Send,
            Change::Identity,
            "mail_identity_refused",
            true,
            false,
            false,
        ),
        (Send, Change::Build, "mail_failed", true, false, true),
        (Send, Change::Permission, "uncertain", true, true, false),
        (Send, Change::Unconfirmed, "uncertain", true, true, false),
        (Send, Change::LostReply, "uncertain", true, true, false),
    ] {
        let fake = fake_at(stage, change);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let reply = send(&f, SEND).await;
        if issued {
            assert_eq!(reply["result"]["status"], expected, "{stage:?}: {reply}");
            assert_eq!(reply["effect_status"], "effect_indeterminate");
            assert!(reply.get("outcome").is_none());
        } else {
            assert_eq!(reply["outcome"], expected, "{stage:?}: {reply}");
        }
        assert_eq!(send(&f, SEND).await, reply);
        evidence(&fake, marked, issued);
        assert_eq!(
            snapshot(&f, "send-key").state,
            if marked {
                CallState::Unknown
            } else {
                CallState::Refused
            }
        );
        writes(&fake, usize::from(issued), usize::from(deleted));
        assert_audit(&f, expected, None).await;
    }
}

#[tokio::test]
async fn join_errors_after_make_disclose_a_possible_residual_message() {
    for (stage, state) in [
        (SetContent, CallState::Refused),
        (FinalReadBack, CallState::Unknown),
    ] {
        let fake = fake_at(stage, Change::Panic);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        let reply = send(&f, SEND).await;
        assert_eq!(reply["outcome"], "mail_failed", "{stage:?}: {reply}");
        assert_eq!(reply["residual_message"], true, "{stage:?}: {reply}");
        assert_eq!(send(&f, SEND).await, reply);
        assert_eq!(snapshot(&f, "send-key").state, state);
        evidence(&fake, stage == FinalReadBack, false);
        writes(&fake, 0, 0);
        assert_audit(&f, "mail_failed", None).await;
    }
}

#[tokio::test]
async fn grant_loss_through_final_read_back_prevents_send() {
    for at in ["before_mark", "between_check_and_mark", "after_recheck"] {
        let mut fake = Fake::default();
        let mut f = rig_for(&fake, true);
        let store = Arc::clone(f.planes.management.ability_grants.as_ref().unwrap());
        let revoke = Arc::new(move || {
            store.revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
        });
        match at {
            "before_mark" => fake.checks.before_mark_check = Some(revoke),
            "between_check_and_mark" => fake.checks.after_mark_check = Some(revoke),
            _ => {
                fake.hook = Some(Arc::new(move |step| {
                    if step == FinalReadBack {
                        revoke();
                    }
                    None
                }))
            }
        }
        with_adapter(&mut f, fake.driver());
        add(&f, Effect::Allow).await;
        let reply = send(&f, SEND).await;
        let marked = at != "before_mark";
        assert_eq!(reply["outcome"], "withdrawn", "{at}: {reply}");
        assert_eq!(
            snapshot(&f, "send-key").state,
            if marked {
                CallState::Unknown
            } else {
                CallState::Refused
            }
        );
        evidence(&fake, marked, false);
        writes(&fake, 0, 1);
        assert_audit(&f, "withdrawn", None).await;
    }
}

fn controlled(
    f: &Fixture,
    method: &'static str,
) -> (oneshot::Receiver<()>, oneshot::Sender<Value>) {
    let (called, entered) = oneshot::channel();
    let (answer, reply) = oneshot::channel();
    f.service.then(method, Reply::Controlled { called, reply });
    (entered, answer)
}

async fn entered(signal: oneshot::Receiver<()>) {
    tokio::time::timeout(HANG_GUARD, signal)
        .await
        .unwrap()
        .unwrap();
}

type Paused = (Fake, Arc<tokio::sync::Notify>, std::sync::mpsc::Sender<()>);

fn pause_at(step: Step) -> Paused {
    pause_adapter(step, false)
}

fn pause_adapter(step: Step, after_issue: bool) -> Paused {
    pause_with(step, |fake, hook| {
        if after_issue {
            fake.after_issue = Some(hook);
        } else {
            fake.hook = Some(hook);
        }
    })
}

/// Stop the worker where the system could deschedule it: the handoff is
/// registered and every lock released, but the event is not sent yet.
fn pause_before_event(step: Step) -> Paused {
    pause_with(step, |fake, hook| fake.before_event = Some(hook))
}

type PauseHook = Arc<dyn Fn(Step) -> Option<Change> + std::marker::Send + Sync>;

fn pause_with(step: Step, install: impl FnOnce(&mut Fake, PauseHook)) -> Paused {
    let entering = Arc::new(tokio::sync::Notify::new());
    let (release, pause) = std::sync::mpsc::channel();
    let pause = Mutex::new(pause);
    let mut fake = Fake::default();
    let ready = Arc::clone(&entering);
    let hook = Arc::new(move |actual| {
        if actual == step {
            ready.notify_one();
            pause.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
        }
        None
    });
    install(&mut fake, hook);
    (fake, entering, release)
}
