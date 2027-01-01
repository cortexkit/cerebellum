use super::*;

use crate::{
    cingulate_client::{double::Reply, wire},
    email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount},
};
use cerebellum_ability_service::for_tests::mail_commands::{Change, Fake, Step, Step::*, TEXT};
use std::time::Duration;
use tokio::sync::oneshot;

mod always;
mod busy_permissions;
mod by_itself;
mod copy;
mod leftovers;
mod order;
mod races;
mod restart;
mod review;
pub(super) use review::cancel as cancel_command;
mod shared;
mod text;

pub(super) const SEND: &str = r#"{"from":"From@example.net","to":["test@example.com","other@example.com"],"subject":"private-message-marker","body":"private-body-marker\n日本語\n"}"#;
const MACHINE: &str = "11223344556677889900aabbccddeeff";
const REQUEST: &str = wire::CONSENT_REQUEST;
const AWAIT: &str = wire::CONSENT_AWAIT;
const WITHDRAW: &str = wire::CONSENT_WITHDRAW;

fn rig_for(fake: &Fake, preview_once: bool) -> Fixture {
    let f = prepare_rig(rig(), fake, preview_once);
    seed(&f);
    f
}

pub(super) fn with_store(fake: &Fake, store: Arc<AbilityGrants>, owner: &str) -> Fixture {
    let mut f = Fixture::with_source(Platform::MacOs, FakeStore::default());
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(store);
    f.bind(
        CHANNEL,
        "command-test-head",
        false,
        Some(owner),
        true,
        ABILITY_USE_CAPABILITY,
    );
    prepare_rig(f, fake, false)
}

pub(super) async fn allow_for_commands(f: &Fixture) {
    add(f, Effect::Allow).await;
}

fn prepare_rig(mut f: Fixture, fake: &Fake, preview_once: bool) -> Fixture {
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .set_mail_computer_fixture(ComputerId::from_connected_devices_self(MACHINE.into()));
    f.service.report_features(Some(CingulateFeatures {
        transient_preview_once: preview_once,
        ..Default::default()
    }));
    with_adapter(&mut f, fake.driver());
    let leftovers = &f.planes.management.abilities.email_rules.leftovers;
    leftovers.connect(fake.remover());
    f
}

async fn add(f: &Fixture, effect: Effect) -> String {
    add_for(f, effect, &RecipientScope::Anyone {}).await
}

async fn add_for(f: &Fixture, effect: Effect, recipients: &RecipientScope) -> String {
    f.planes
        .management
        .abilities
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
    assert_eq!(terminal.mail_evidence_for_test(), (marked, issued));
}

const NOT_SENT: &str = "No email was sent. A draft of it may be in Drafts in Apple Mail.";

/// The reply when the call gave up after Make.
fn left(mut reply: Value) -> Value {
    reply["residual_message"] = json!(true);
    reply["message"] = json!(NOT_SENT);
    reply
}

/// All steps until the email is complete, for a message to two recipients.
fn built() -> Vec<Step> {
    let mut steps = vec![
        Accounts,
        ListSignatures,
        Make,
        SetSender,
        SetSubject,
        AddTo,
        AddTo,
    ];
    steps.extend(TEXT);
    steps.extend([ReadBack, ReReadAccounts]);
    steps
}

/// How many emails went out. Each was saved once before, and nothing is left in
/// the person's list of signatures.
fn writes(fake: &Fake, sends: usize) {
    let steps = fake.steps();
    let at = |wanted: Step| -> Vec<usize> {
        let steps = steps.iter().enumerate();
        steps
            .filter(|(_, step)| **step == wanted)
            .map(|(at, _)| at)
            .collect()
    };
    let (saves, sent) = (at(SaveBeforeSend), at(Send));
    assert_eq!(sent.len(), sends);
    assert!(saves.len() <= 1, "{steps:?}");
    if let [sent] = sent[..] {
        assert!(matches!(saves[..], [saved] if saved < sent), "{steps:?}");
    }
    assert!(!steps.iter().any(|s| matches!(s, Save | Id)));
    assert_eq!(fake.signatures(), Vec::<String>::new());
    for (event, target) in fake.events() {
        let expected = event.names_the_message().then_some(0);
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
    assert_eq!(rows[0]["what"], "send");
    assert_eq!(rows[0]["how"], outcome);
    if let Some(review) = review {
        assert!(!f.planes.activity_lines_for_test().contains(review));
    }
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
    let mut steps = built();
    steps.extend([SaveBeforeSend, FinalReadBack, FinalSignature, Send]);
    assert_eq!(fake.steps(), steps);
    assert_eq!(fake.texts(), ["private-body-marker\n日本語\n"]);
    evidence(&fake, true, true);
    writes(&fake, 1);
    no_card_or_read(&f);
    assert_audit(&f, "sent", None).await;

    let fake = Fake::default();
    let f = rig_for(&fake, true);
    add(&f, Effect::Allow).await;
    add(&f, Effect::Block).await;
    let mut facts = f.planes.routes.get(CHANNEL, 1).unwrap();
    facts.consumer_capabilities =
        vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()];
    f.planes.routes.insert(CHANNEL, 1, facts);
    let blocked = send(&f, SEND).await;
    assert_eq!(blocked["structuredContent"]["outcome"], "blocked_by_rule");
    assert_eq!(blocked["errorCode"], "blocked_by_rule");
    assert_eq!(blocked["isError"], true);
    assert_eq!(blocked["refused"], json!({"by":"policy"}));
    assert!(blocked.get("held").is_none());

    // Ability calls do not return held replies. Exercise the late renderer with
    // the reply produced by the real rule check, not a stand-in for that check.
    let mut late = cortexkit_role_tool_provider::late_results::LateEntry::new(
        "result",
        "prefrontal",
        "ability-scope",
        1,
        "prefrontal",
        "send-key",
        "event",
        1,
    )
    .with_result(blocked["structuredContent"].clone());
    crate::tool_provider::render_late_entry(&mut late, true).unwrap();
    assert_eq!(late.result, Some(blocked));

    assert_eq!(snapshot(&f, "send-key").state, CallState::Refused);
    assert_eq!(fake.steps(), [Accounts]);
    evidence(&fake, false, false);
    no_card_or_read(&f);
    assert_audit(&f, "blocked_by_rule", None).await;
}

#[tokio::test]
async fn other_capital_letters_do_not_pass_a_dont_allow() {
    let fake = Fake::default();
    let f = rig_for(&fake, true);
    add(&f, Effect::Allow).await;
    let other = RecipientScope::parse("exact", Some("Other@example.com")).unwrap();
    add_for(&f, Effect::Block, &other).await;
    assert_eq!(send(&f, SEND).await["outcome"], "blocked_by_rule");
    assert_eq!(fake.steps(), [Accounts]);
    no_card_or_read(&f);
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
        left(json!({"outcome":"sender_unresolved"}))
    );
    let steps = fake.steps();
    assert!(
        steps.starts_with(&[Accounts, ListSignatures, Make, SetSender]),
        "{steps:?}"
    );
    assert!(steps.ends_with(&[ReadBack, ReReadAccounts]), "{steps:?}");
    evidence(&fake, false, false);
    writes(&fake, 0);
}

#[tokio::test]
async fn send_issue_boundary_preserves_call_record_evidence_and_says_what_is_left() {
    for (stage, change, expected, marked, issued) in [
        (
            Accounts,
            Change::Permission,
            "automation_permission_required",
            false,
            false,
        ),
        (
            Make,
            Change::Permission,
            "automation_permission_required",
            false,
            false,
        ),
        (Make, Change::LostReply, "mail_failed", false, false),
        (ReadBack, Change::Content, "content_mismatch", false, false),
        (
            ReadBack,
            Change::Attachment,
            "content_mismatch",
            false,
            false,
        ),
        (
            ReReadAccounts,
            Change::AliasMoved,
            "sender_unresolved",
            false,
            false,
        ),
        (
            ReReadAccounts,
            Change::LostReply,
            "mail_failed",
            false,
            false,
        ),
        (
            FinalReadBack,
            Change::ExtraTo,
            "content_mismatch",
            true,
            false,
        ),
        (
            FinalReadBack,
            Change::Attachment,
            "content_mismatch",
            true,
            false,
        ),
        (
            SaveBeforeSend,
            Change::TimedOut,
            "mail_failed",
            false,
            false,
        ),
        (
            SaveBeforeSend,
            Change::ObjectGone,
            "mail_failed",
            false,
            false,
        ),
        (Send, Change::Identity, "mail_identity_refused", true, false),
        (Send, Change::Build, "mail_failed", true, false),
        (Send, Change::Permission, "uncertain", true, true),
        (Send, Change::Unconfirmed, "uncertain", true, true),
        (Send, Change::LostReply, "uncertain", true, true),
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
            let made =
                stage != Accounts && !(stage == Make && matches!(change, Change::Permission));
            assert_eq!(
                reply["residual_message"] == true,
                made,
                "{stage:?}: {reply}"
            );
            assert_eq!(reply["message"] == NOT_SENT, made, "{stage:?}: {reply}");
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
        writes(&fake, usize::from(issued));
        assert_audit(&f, expected, None).await;
    }
}

#[tokio::test]
async fn join_errors_after_make_disclose_a_possible_residual_message() {
    for (stage, state) in [
        (SetSignature, CallState::Refused),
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
        let message = reply["message"].as_str().unwrap();
        assert!(message.starts_with(NOT_SENT), "{message}");
        // A panic is the one way out that doesn't even try to delete it.
        assert_eq!(message == NOT_SENT, fake.signatures().is_empty());
        evidence(&fake, stage == FinalReadBack, false);
        fake.clear_signatures();
        writes(&fake, 0);
        assert_audit(&f, "mail_failed", None).await;
    }
}

#[tokio::test]
async fn grant_loss_through_final_read_back_prevents_send() {
    for at in ["before_mark", "between_check_and_mark", "after_recheck"] {
        let mut fake = Fake::default();
        let mut f = rig_for(&fake, true);
        let store = Arc::clone(
            f.planes
                .management
                .abilities
                .ability_grants
                .as_ref()
                .unwrap(),
        );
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
        writes(&fake, 0);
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
