use super::*;
use crate::cingulate_client::{desk::ConsentDesk, ScriptedCingulate};

mod automation;

use cerebellum_ability_service::for_tests::mail_commands::{
    cancel_only_invocation_after_mark, check_single_mark, Change, Fake, Step, Step::*, TEXT,
};
use std::time::Duration;
use tokio::sync::Notify;

const DRAFT: &str = r#"{"from":"From@example.net","to":["test@example.com","other@example.com"],"subject":"private-message-marker","body":"private-body-marker\n日本語\n"}"#;

fn setup(fake: &Fake) -> Fixture {
    let mut f = rig();
    with_adapter(&mut f, fake.driver());
    seed(&f);
    f
}

async fn draft(f: &Fixture, input: &str) -> Value {
    wire_call(f, command("create_draft", input, "", Some("draft")))
        .await
        .1
}

async fn assert_audit(f: &Fixture, outcome: &str, _residual: bool) {
    let rows = audit(f).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["what"], "create_draft");
    assert_eq!(rows[0]["how"], outcome);
    assert!(rows[0].get("residual_message").is_none());
    for row in rows {
        assert!(!row.to_string().contains("private-account-id"));
        assert!(!row.to_string().contains("From@example.net"));
    }
}

const UNFINISHED: &str =
    "The draft wasn't finished. An incomplete one may be in Drafts in Apple Mail.";

/// The reply when the call gave up after Make.
fn left(mut reply: Value) -> Value {
    reply["residual_message"] = json!(true);
    reply["message"] = json!(UNFINISHED);
    reply
}

/// All steps until the draft is complete, for a message to two recipients.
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

fn assert_evidence(fake: &Fake, marked: bool, issued: bool) {
    let terminal = fake.terminal();
    assert_eq!(terminal.mail_evidence_for_test(), (marked, issued));
}

fn fake_at(step: Step, change: Change) -> Fake {
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(move |actual| (actual == step).then_some(change)));
    fake
}

#[tokio::test]
async fn saves_once_in_order_and_replays_with_no_card_or_account_data() {
    let fake = fake_at(ReadBack, Change::SenderDisplayName);
    let f = setup(&fake);
    let mut request: Value =
        serde_json::from_str(&command("create_draft", DRAFT, "", Some("draft"))).unwrap();
    request["origin"] = json!({
        "carrier": {"kind": "reserved", "module_id": "agent-host"},
        "call_key": "agent:draft-1",
    });
    let request = serde_json::to_vec(&request).unwrap();
    let reply = wire_call(&f, request.clone()).await.1;
    assert_eq!(reply["result"], json!({"status":"created"}));
    assert_eq!(wire_call(&f, request).await.1, reply);
    assert_eq!(snapshot(&f, "draft").state, CallState::Replied);
    assert_evidence(&fake, true, true);
    let mut steps = built();
    steps.extend([FinalReadBack, FinalSignature, Save, Id]);
    assert_eq!(fake.steps(), steps);
    assert_eq!(fake.texts(), ["private-body-marker\n日本語\n"]);
    assert_eq!(fake.signatures(), Vec::<String>::new());
    for (event, target) in fake.events() {
        let expected = event.names_the_message().then_some(0);
        assert_eq!(target, expected, "{event:?}");
    }
    no_card_or_read(&f);
    assert_audit(&f, "created", false).await;
    for marker in [
        "private-message-marker",
        "private-body-marker",
        "private-account-id",
        "private-mail-alias",
    ] {
        assert!(!reply.to_string().contains(marker));
    }
}

#[tokio::test]
async fn omitted_from_drafts_with_the_only_enabled_accounts_only_address() {
    let fake = Fake::single_address();
    let f = setup(&fake);
    let reply = draft(&f, INPUT).await;
    assert_eq!(reply["result"], json!({"status":"created"}), "{reply}");
    assert_eq!(fake.sender().as_deref(), Some("From@EXAMPLE.net"));
    assert!(fake
        .steps()
        .ends_with(&[ReReadAccounts, FinalReadBack, FinalSignature, Save, Id]));
    assert_evidence(&fake, true, true);
    assert!(!reply.to_string().contains("From@EXAMPLE.net"));
    assert!(!reply.to_string().contains("private-account-id"));
    assert_audit(&f, "created", false).await;
}

#[tokio::test]
async fn omitted_from_refuses_instead_of_choosing_an_account_or_alias() {
    for (shape, change) in [
        ("no enabled accounts", Change::DisableAccount),
        ("two enabled accounts", Change::EnableSecondAccount),
        ("two addresses on one enabled account", Change::AliasAdded),
    ] {
        let mut fake = Fake::single_address();
        fake.hook = Some(Arc::new(move |step| (step == Accounts).then_some(change)));
        let f = setup(&fake);
        let reply = draft(&f, INPUT).await;
        assert_eq!(
            reply,
            json!({
                "outcome": "sender_unresolved",
                "message": "Set 'from' to an address from an enabled Apple Mail account.",
            }),
            "{shape}"
        );
        assert_eq!(fake.steps(), [Accounts], "{shape}");
        assert_evidence(&fake, false, false);
    }
}

#[tokio::test]
async fn omitted_from_refuses_an_alias_added_before_save() {
    let mut fake = Fake::single_address();
    fake.hook = Some(Arc::new(|step| {
        (step == ReReadAccounts).then_some(Change::AliasAdded)
    }));
    let f = setup(&fake);
    assert_eq!(
        draft(&f, INPUT).await,
        left(json!({"outcome":"sender_unresolved"}))
    );
    let steps = fake.steps();
    assert!(
        steps.starts_with(&[Accounts, ListSignatures, Make, SetSender]),
        "{steps:?}"
    );
    assert!(steps.ends_with(&[ReadBack, ReReadAccounts]), "{steps:?}");
    assert_evidence(&fake, false, false);
}

#[tokio::test]
async fn explicit_sender_only_accepts_a_unique_eligible_enabled_address() {
    for (input, change, expected, steps) in [
        (
            DRAFT.replace("From@example.net", "from@example.net"),
            None,
            "sender_not_configured",
            vec![Accounts],
        ),
        (
            DRAFT.replace("From@example.net", "ineligible@example.net"),
            None,
            "sender_not_configured",
            vec![Accounts],
        ),
        (
            DRAFT.into(),
            Some(Change::AliasMoved),
            "sender_unresolved",
            built(),
        ),
    ] {
        let mut fake = Fake::default();
        fake.hook = Some(Arc::new(
            move |step| if step == ReReadAccounts { change } else { None },
        ));
        let f = setup(&fake);
        let reply = draft(&f, &input).await;
        assert_eq!(reply["outcome"], expected, "{reply}");
        if expected == "sender_not_configured" {
            let args: Value = serde_json::from_str(&input).unwrap();
            assert_eq!(reply["from"], args["from"]);
        } else {
            assert!(reply.get("from").is_none());
        }
        assert_eq!(fake.steps(), steps);
        assert_eq!(snapshot(&f, "draft").state, CallState::Refused);
        assert_evidence(&fake, false, false);
    }
}

#[tokio::test]
async fn compares_all_fields_at_both_read_backs_and_stops_on_a_mismatch() {
    for (change, cause) in [
        (Change::Sender, "sender"),
        (Change::ExtraTo, "recipients"),
        (Change::ReorderTo, "recipients"),
        (Change::Cc, "cc_bcc"),
        (Change::Bcc, "cc_bcc"),
        (Change::Attachment, "content"),
        (Change::Content, "content"),
        (Change::Subject, "subject"),
    ] {
        for (stage, state) in [
            (ReadBack, CallState::Refused),
            (FinalReadBack, CallState::Unknown),
        ] {
            let fake = fake_at(stage, change);
            let f = setup(&fake);
            assert_eq!(
                draft(&f, DRAFT).await,
                left(json!({"outcome":"content_mismatch","cause":cause}))
            );
            assert_eq!(snapshot(&f, "draft").state, state);
            assert_evidence(&fake, stage == FinalReadBack, false);
            assert_eq!(fake.events().last(), Some(&(stage, Some(0))));
        }
    }
}

#[tokio::test]
async fn grant_loss_through_final_read_back_prevents_save() {
    for at in ["before_mark", "between_check_and_mark", "after_recheck"] {
        let mut f = rig();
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
        let mut fake = Fake::default();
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
        seed(&f);
        let reply = draft(&f, DRAFT).await;
        assert_eq!(reply["outcome"], "withdrawn", "{at}: {reply}");
        let marked = at != "before_mark";
        assert_eq!(
            snapshot(&f, "draft").state,
            if marked {
                CallState::Unknown
            } else {
                CallState::Refused
            }
        );
        assert_evidence(&fake, marked, false);
        assert!(!fake.steps().iter().any(|s| matches!(s, Save | Id | Send)));
        assert_audit(&f, "withdrawn", true).await;
    }
}

#[tokio::test]
async fn failures_respect_the_issue_boundary_and_known_message_target() {
    for (stage, change, outcome, state, issued) in [
        (
            Accounts,
            Change::NotRunning,
            "mail_not_running",
            CallState::Refused,
            false,
        ),
        (
            Accounts,
            Change::LostReply,
            "mail_failed",
            CallState::Refused,
            false,
        ),
        (
            Accounts,
            Change::Permission,
            "automation_permission_required",
            CallState::Refused,
            false,
        ),
        (
            Make,
            Change::Permission,
            "automation_permission_required",
            CallState::Refused,
            false,
        ),
        (
            Make,
            Change::LostReply,
            "mail_failed",
            CallState::Refused,
            false,
        ),
        (
            SetSignature,
            Change::ObjectGone,
            "mail_failed",
            CallState::Refused,
            false,
        ),
        (
            ReReadAccounts,
            Change::LostReply,
            "mail_failed",
            CallState::Refused,
            false,
        ),
        (
            ReReadAccounts,
            Change::ObjectGone,
            "mail_failed",
            CallState::Refused,
            false,
        ),
        (
            Save,
            Change::Build,
            "mail_failed",
            CallState::Unknown,
            false,
        ),
        (
            Save,
            Change::Identity,
            "mail_identity_refused",
            CallState::Unknown,
            false,
        ),
        (
            Save,
            Change::Permission,
            "uncertain",
            CallState::Unknown,
            true,
        ),
        (
            Id,
            Change::Permission,
            "uncertain",
            CallState::Unknown,
            true,
        ),
    ] {
        // The automation denial proves that Mail did not receive the Make event.
        let residual = stage != Accounts
            && !issued
            && !(stage == Make && matches!(change, Change::Permission));
        let fake = fake_at(stage, change);
        let f = setup(&fake);
        let reply = draft(&f, DRAFT).await;
        if issued {
            assert_eq!(reply["result"]["status"], outcome, "{stage:?}");
            assert_eq!(reply["effect_status"], "effect_indeterminate");
            assert!(reply.get("outcome").is_none());
        } else {
            assert_eq!(reply["outcome"], outcome, "{stage:?}: {reply}");
        }
        assert_eq!(
            reply.get("residual_message").and_then(Value::as_bool),
            residual.then_some(true)
        );
        assert_eq!(
            reply["message"] == UNFINISHED,
            residual,
            "{stage:?}: {reply}"
        );
        assert_eq!(snapshot(&f, "draft").state, state);
        assert_evidence(&fake, matches!(stage, Save | Id), issued);
        assert_eq!(fake.steps().contains(&Save), issued, "{stage:?}");
        assert_audit(&f, outcome, residual).await;
    }
}

#[tokio::test]
async fn join_errors_after_make_disclose_a_possible_residual_message() {
    for (stage, state) in [
        (SetSignature, CallState::Refused),
        (FinalReadBack, CallState::Unknown),
    ] {
        let fake = fake_at(stage, Change::Panic);
        let f = setup(&fake);
        let reply = draft(&f, DRAFT).await;
        assert_eq!(reply["outcome"], "mail_failed", "{stage:?}: {reply}");
        assert_eq!(reply["residual_message"], true, "{stage:?}: {reply}");
        assert_eq!(draft(&f, DRAFT).await, reply);
        assert_eq!(snapshot(&f, "draft").state, state);
        assert_evidence(&fake, stage == FinalReadBack, false);
        let message = reply["message"].as_str().unwrap();
        assert!(message.starts_with(UNFINISHED), "{message}");
        // A panic is the one way out that doesn't even try to delete the text.
        assert_eq!(message == UNFINISHED, fake.signatures().is_empty());
        assert_audit(&f, "mail_failed", true).await;
    }
}

#[tokio::test]
async fn a_spent_budget_ends_the_call_and_the_signature_is_still_deleted() {
    for stage in [
        Accounts,
        SetSubject,
        MakeSignature,
        ReadSignature,
        SetSignature,
        NameSignature,
        ReadBack,
        ReReadAccounts,
    ] {
        let fake = fake_at(stage, Change::SpendBudget);
        let f = setup(&fake);
        let reply = draft(&f, DRAFT).await;
        let made = stage != Accounts;
        // The last event of the text may use up its time without harm: only
        // the deletion follows, and that has its own.
        if stage == NameSignature {
            assert_eq!(reply["result"]["status"], "created", "{reply}");
        } else {
            assert_eq!(reply["outcome"], "expired", "{stage:?}: {reply}");
            assert_eq!(reply["residual_message"] == true, made, "{stage:?}");
            assert!(!fake.steps().contains(&Save));
            assert_evidence(&fake, false, false);
        }
        assert_eq!(fake.steps().contains(&Make), made);
        assert_eq!(fake.signatures(), Vec::<String>::new(), "{stage:?}");
    }
}

#[tokio::test]
async fn a_commit_claim_cannot_take_a_second_mark() {
    let mut f = rig();
    with_adapter(&mut f, check_single_mark());
    seed(&f);
    assert_eq!(draft(&f, DRAFT).await["outcome"], "cancelled");
    assert_eq!(snapshot(&f, "draft").state, CallState::Unknown);
    assert_audit(&f, "cancelled", false).await;
}

#[tokio::test]
async fn mail_command_c2_a_make_that_could_not_reach_mail_has_no_residual_warning() {
    let fake = fake_at(Make, Change::NotRunning);
    let f = setup(&fake);
    let reply = draft(&f, DRAFT).await;
    assert_eq!(reply["outcome"], "mail_not_running", "{reply}");
    assert!(reply.get("residual_message").is_none());
    assert!(!fake.steps().contains(&Save));
}

#[tokio::test]
async fn cancellation_of_the_invocation_after_mark_is_not_grant_loss() {
    let mut f = rig();
    let fake = Fake::default();
    with_adapter(&mut f, cancel_only_invocation_after_mark(&fake));
    seed(&f);
    assert_eq!(draft(&f, DRAFT).await["result"]["status"], "created");
    assert_eq!(snapshot(&f, "draft").state, CallState::Replied);
    assert!(fake.steps().contains(&Save));
    assert_audit(&f, "created", false).await;
}

#[tokio::test]
async fn desk_refusal_without_an_outer_stop_delivers_one_cancelled_terminal() {
    use crate::cingulate_client::{
        card::CardKind,
        desk::{CardLifecycle, RaisedCard, RegistryStore},
        live_call::SessionKey,
    };

    struct RejectDispatch(AtomicUsize);
    impl RegistryStore for RejectDispatch {
        fn load(&self) -> Result<Vec<RaisedCard>, String> {
            Ok(vec![RaisedCard {
                elicitation_id: ASK.into(),
                session: SessionKey {
                    owner: "owner".into(),
                    scope_ref: "scope".into(),
                    scope_epoch: 1,
                },
                kind: CardKind::AbilityTurnOn,
                subject: MAIL_DRAFTS.into(),
                grant_ids: vec![],
                decline_id: "deny".into(),
                next_steps: Default::default(),
                applied: true,
                lifecycle: CardLifecycle {
                    answered: true,
                    ..Default::default()
                },
            }])
        }

        fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
            if cards.iter().any(|card| {
                card.lifecycle.dispatch_started && card.lifecycle.final_report.is_none()
            }) {
                self.0.fetch_add(1, Ordering::SeqCst);
                return Err("dispatch could not be persisted".into());
            }
            Ok(())
        }
    }

    let registry = Arc::new(RejectDispatch(AtomicUsize::new(0)));
    let desk = Arc::new(ConsentDesk::with_store(
        Arc::new(ScriptedCingulate::new()),
        registry.clone(),
    ));
    let fake = Fake::default();
    let mut f = rig();
    with_adapter(
        &mut f,
        fake.driver_with(move |context| {
            context
                .terminal_for_test()
                .track_consent_for_test(Arc::clone(&desk), ASK)
        }),
    );
    seed(&f);
    let reply = draft(&f, DRAFT).await;
    assert_eq!(reply["outcome"], "cancelled");
    assert_eq!(registry.0.load(Ordering::SeqCst), 1);
    let record = snapshot(&f, "draft");
    assert_eq!(record.state, CallState::Refused);
    assert_eq!(record.refusal_reason.as_deref(), Some("cancelled"));
    assert!(!fake.steps().contains(&Save));
    assert_eq!(fake.steps(), built());
    assert_evidence(&fake, false, false);
    assert_audit(&f, "cancelled", true).await;
}

#[tokio::test]
async fn a_grant_read_stalling_past_the_cutoff_cannot_mark_or_delay_the_reply() {
    let mut fake = Fake::default();
    let (release, stalled) = std::sync::mpsc::channel();
    let stalled = Mutex::new(stalled);
    let (returned, late) = tokio::sync::oneshot::channel();
    let returned = Mutex::new(Some(returned));
    fake.checks.read_grant = Some(Arc::new(move || {
        let result = stalled.lock().unwrap().recv_timeout(HANG_GUARD);
        returned
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .send(result)
            .unwrap();
    }));
    let f = setup(&fake);
    let request = raw(
        CHANNEL,
        7,
        command("create_draft", DRAFT, "", Some("draft")),
    );
    let terminal = Arc::new(TerminalArbiter::new(request.clone()));
    let cancellation = f.planes.cancellations.register((CHANNEL, 1, 7));
    let guard = Arc::new(f.planes.health.enter_request());
    let (proxy, frames) = mpsc::channel(8);
    let (writer, mut outgoing) = mpsc::channel(8);
    let planes = f.planes.clone();
    let end = Instant::now() + Duration::from_secs(4);
    crate::run_arbitrated_route(
        async move { crate::handle_keyed_tool_request(request, &proxy, &planes).await },
        frames,
        writer,
        f.planes.clone(),
        cancellation,
        guard,
        terminal,
        end,
        end,
    )
    .await;
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "expired");
    assert_eq!(snapshot(&f, "draft").state, CallState::Refused);
    assert_eq!(fake.steps(), built());
    release.send(()).unwrap();
    tokio::time::timeout(HANG_GUARD, late)
        .await
        .unwrap()
        .unwrap()
        .expect("the grant read must stay stalled until released");
    assert_evidence(&fake, false, false);
    assert_audit(&f, "expired", true).await;
}

#[tokio::test]
async fn route_closed_drops_a_keyed_result_before_and_after_issue() {
    for (step, outcome) in [
        (ReadBack, "withdrawn"),
        (FinalReadBack, "withdrawn"),
        (Save, "created"),
    ] {
        let entered = Arc::new(Notify::new());
        let (release, blocked) = std::sync::mpsc::channel();
        let mut fake = Fake::default();
        let pause = Arc::new({
            let entered = Arc::clone(&entered);
            let blocked = Mutex::new(blocked);
            move |actual| {
                if step == actual {
                    entered.notify_one();
                    blocked.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
                }
                None
            }
        });
        if step == Save {
            fake.after_issue = Some(pause);
        } else {
            fake.hook = Some(pause);
        }
        let f = setup(&fake);
        let request = command("create_draft", DRAFT, "", Some("draft"));
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(raw(CHANNEL, 7, request.clone()), &writer, &f.planes)
            .await
            .unwrap();
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        let goodbye = Frame::build(
            FrameType::Goodbye,
            crate::control_flags(),
            CHANNEL,
            1,
            0,
            Vec::new(),
        )
        .unwrap();
        crate::handle_frame_for_test(goodbye, &writer, &f.planes)
            .await
            .unwrap();
        release.send(()).unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            while f.planes.cancellations.get((CHANNEL, 1, 7)).is_some()
                || snapshot(&f, "draft").state != CallState::Unknown
                || audit(&f).await.is_empty()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(snapshot(&f, "draft").reply.is_none());
        // Goodbye can trigger a control-plane scope lookup, but the writer
        // must not receive a response to the closed Mail request.
        while let Ok(frame) = outgoing.try_recv() {
            assert_ne!((frame.header.channel, frame.header.corr), (CHANNEL, 7));
        }
        assert_eq!(fake.steps().contains(&Save), step == Save);
        assert_audit(&f, outcome, step != Save).await;
        f.head();
        assert_eq!(
            wire_call(&f, request).await.1["code"],
            "call_outcome_unknown"
        );
    }
}
