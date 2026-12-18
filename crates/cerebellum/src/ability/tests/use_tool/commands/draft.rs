use super::*;

use crate::ability_use::host_command::mail::tests::{
    cancel_only_invocation_after_mark, check_single_mark, Change, Fake, Step, Step::*,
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

async fn assert_audit(f: &Fixture, outcome: &str, residual: bool) {
    let rows = audit(f).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["command"], "create_draft");
    assert_eq!(rows[0]["outcome"], outcome);
    assert_eq!(
        rows[0].get("residual_message").and_then(Value::as_bool),
        residual.then_some(true)
    );
    for row in rows {
        assert!(!row.to_string().contains("private-account-id"));
        assert!(!row.to_string().contains("From@example.net"));
    }
}

fn assert_evidence(fake: &Fake, marked: bool, issued: bool) {
    let terminal = fake.terminal();
    assert_eq!(terminal.gate_dispatched.load(Ordering::SeqCst), marked);
    assert_eq!(terminal.witness_committed.load(Ordering::SeqCst), issued);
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
            Save,
            Id
        ]
    );
    for (event, target) in fake.events() {
        let expected = (!matches!(event, Accounts | Make | ReReadAccounts)).then_some(0);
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
        .ends_with(&[ReReadAccounts, FinalReadBack, Save, Id]));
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
        assert_eq!(
            draft(&f, INPUT).await,
            json!({"outcome":"sender_unresolved"}),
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
        json!({"outcome":"sender_unresolved"})
    );
    let steps = fake.steps();
    assert!(steps.starts_with(&[Accounts, Make, SetSender]), "{steps:?}");
    assert!(
        steps.ends_with(&[ReadBack, ReReadAccounts, Delete]),
        "{steps:?}"
    );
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
            vec![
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
                Delete,
            ],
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
async fn compares_all_fields_at_both_read_backs_and_deletes_on_mismatch() {
    for (change, cause) in [
        (Change::Sender, "sender"),
        (Change::ExtraTo, "recipients"),
        (Change::ReorderTo, "recipients"),
        (Change::Cc, "cc_bcc"),
        (Change::Bcc, "cc_bcc"),
        (Change::Attachment, "content"),
        (Change::AppendSignature, "content"),
        (Change::Newlines, "content"),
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
                json!({"outcome":"content_mismatch","cause":cause})
            );
            assert_eq!(snapshot(&f, "draft").state, state);
            assert_evidence(&fake, stage == FinalReadBack, false);
            assert_eq!(fake.events().last(), Some(&(Delete, Some(0))));
            assert!(!fake.steps().contains(&Save));
        }
    }
}

#[tokio::test]
async fn grant_loss_before_mark_during_cas_window_and_after_authority_recheck() {
    for at in ["before_mark", "between_check_and_mark", "after_recheck"] {
        let mut f = rig();
        let store = Arc::clone(f.planes.management.ability_grants.as_ref().unwrap());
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
        assert_eq!(
            match at {
                "after_recheck" => reply["result"]["status"].as_str(),
                _ => reply["outcome"].as_str(),
            },
            Some(if at == "after_recheck" {
                "created"
            } else {
                "withdrawn"
            }),
            "{at}: {reply}"
        );
        let issued = at == "after_recheck";
        let marked = at != "before_mark";
        assert_eq!(
            snapshot(&f, "draft").state,
            if issued {
                CallState::Replied
            } else if marked {
                CallState::Unknown
            } else {
                CallState::Refused
            }
        );
        assert_evidence(&fake, marked, issued);
        assert_eq!(
            fake.steps().iter().filter(|&&s| s == Save).count(),
            usize::from(issued)
        );
        assert_eq!(
            fake.steps().iter().filter(|&&s| s == Delete).count(),
            usize::from(!issued)
        );
        assert_audit(&f, if issued { "created" } else { "withdrawn" }, false).await;
    }
}

#[tokio::test]
async fn failures_respect_the_issue_boundary_and_known_message_target() {
    for (stage, change, outcome, state, deleted, residual, issued) in [
        (
            Accounts,
            Change::NotRunning,
            "mail_not_running",
            CallState::Refused,
            false,
            false,
            false,
        ),
        (
            Accounts,
            Change::LostReply,
            "mail_failed",
            CallState::Refused,
            false,
            false,
            false,
        ),
        (
            Accounts,
            Change::Permission,
            "automation_permission_required",
            CallState::Refused,
            false,
            false,
            false,
        ),
        (
            Make,
            Change::Permission,
            "automation_permission_required",
            CallState::Refused,
            false,
            true,
            false,
        ),
        (
            Make,
            Change::LostReply,
            "mail_failed",
            CallState::Refused,
            false,
            true,
            false,
        ),
        (
            SetContent,
            Change::ObjectGone,
            "mail_failed",
            CallState::Refused,
            false,
            true,
            false,
        ),
        (
            ReReadAccounts,
            Change::LostReply,
            "mail_failed",
            CallState::Refused,
            true,
            false,
            false,
        ),
        (
            ReReadAccounts,
            Change::ObjectGone,
            "mail_failed",
            CallState::Refused,
            true,
            false,
            false,
        ),
        (
            Save,
            Change::Build,
            "mail_failed",
            CallState::Unknown,
            true,
            false,
            false,
        ),
        (
            Save,
            Change::Identity,
            "mail_identity_refused",
            CallState::Unknown,
            false,
            true,
            false,
        ),
        (
            Save,
            Change::Permission,
            "uncertain",
            CallState::Unknown,
            false,
            false,
            true,
        ),
        (
            Id,
            Change::Permission,
            "uncertain",
            CallState::Unknown,
            false,
            false,
            true,
        ),
    ] {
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
        assert_eq!(snapshot(&f, "draft").state, state);
        assert_evidence(&fake, matches!(stage, Save | Id), issued);
        assert_eq!(fake.steps().contains(&Delete), deleted, "{stage:?}");
        assert_eq!(fake.steps().contains(&Save), issued, "{stage:?}");
        assert_audit(&f, outcome, residual).await;
    }
}

#[tokio::test]
async fn join_errors_after_make_disclose_a_possible_residual_message() {
    for (stage, state) in [
        (SetContent, CallState::Refused),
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
        assert!(!fake.steps().contains(&Delete));
        assert_audit(&f, "mail_failed", true).await;
    }
}

#[tokio::test]
async fn spending_adapter_budget_preserves_the_delete_window() {
    for (stage, deleted) in [
        (Accounts, false),
        (SetContent, true),
        (ReadBack, true),
        (ReReadAccounts, true),
    ] {
        let fake = fake_at(stage, Change::SpendBudget);
        let f = setup(&fake);
        let reply = draft(&f, DRAFT).await;
        assert_eq!(reply["outcome"], "expired", "{stage:?}: {reply}");
        assert_eq!(fake.steps().contains(&Make), deleted);
        assert_eq!(fake.steps().contains(&Delete), deleted);
        assert!(!fake.steps().contains(&Save));
        assert!(reply.get("residual_message").is_none());
        assert_evidence(&fake, false, false);
    }
}

#[tokio::test]
async fn construction_spending_preserves_the_delete_start_margin() {
    let fake = fake_at(SetContent, Change::Spend(Duration::from_millis(19_000)));
    let f = setup(&fake);
    let reply = draft(&f, DRAFT).await;
    assert_eq!(reply["outcome"], "expired", "{reply}");
    assert_eq!(
        fake.delete_budget(),
        Some(Duration::from_millis(1_000)),
        "construction consumed time reserved for Delete and its blocking-task start"
    );
    assert!(fake.delete_time_remaining().unwrap() >= Duration::from_millis(1_000));
    assert!(!fake.steps().contains(&Save));
    assert_evidence(&fake, false, false);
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
async fn cancellation_of_the_invocation_after_mark_is_not_grant_loss() {
    let mut f = rig();
    let fake = Fake::default();
    with_adapter(&mut f, cancel_only_invocation_after_mark(&fake));
    seed(&f);
    assert_eq!(draft(&f, DRAFT).await["result"]["status"], "created");
    assert_eq!(snapshot(&f, "draft").state, CallState::Replied);
    assert!(fake.steps().contains(&Save));
    assert!(!fake.steps().contains(&Delete));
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
        fake.driver_with(move |context| context.terminal.track_consent(Arc::clone(&desk), ASK)),
    );
    seed(&f);
    let reply = draft(&f, DRAFT).await;
    assert_eq!(reply["outcome"], "cancelled");
    assert_eq!(registry.0.load(Ordering::SeqCst), 1);
    let record = snapshot(&f, "draft");
    assert_eq!(record.state, CallState::Refused);
    assert_eq!(record.refusal_reason.as_deref(), Some("cancelled"));
    assert!(!fake.steps().contains(&Save));
    assert_eq!(fake.events().last(), Some(&(Delete, Some(0))));
    assert_evidence(&fake, false, false);
    assert_audit(&f, "cancelled", false).await;
}

#[tokio::test]
async fn a_grant_read_stalling_past_the_cutoff_cannot_mark_or_delay_cleanup() {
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
    let end = Instant::now() + Duration::from_secs(2);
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
    assert_eq!(fake.events().last(), Some(&(Delete, Some(0))));
    let remaining = fake.delete_time_remaining().expect("delete started");
    assert!(
        remaining >= Duration::from_millis(600),
        "only {remaining:?} remained when Delete started"
    );
    assert!(!fake.steps().contains(&Save));
    release.send(()).unwrap();
    tokio::time::timeout(HANG_GUARD, late)
        .await
        .unwrap()
        .unwrap()
        .expect("the grant read must stay stalled until released");
    assert_evidence(&fake, false, false);
    assert_audit(&f, "expired", false).await;
}

#[tokio::test]
async fn route_closed_drops_a_keyed_result_before_and_after_the_mark() {
    for (step, outcome) in [(ReadBack, "withdrawn"), (FinalReadBack, "created")] {
        let entered = Arc::new(Notify::new());
        let (release, blocked) = std::sync::mpsc::channel();
        let mut fake = Fake::default();
        fake.hook = Some(Arc::new({
            let entered = Arc::clone(&entered);
            let blocked = Mutex::new(blocked);
            move |actual| {
                if step == actual {
                    entered.notify_one();
                    blocked.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
                }
                None
            }
        }));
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
        assert_eq!(fake.steps().contains(&Delete), step == ReadBack);
        assert_eq!(fake.steps().contains(&Save), step == FinalReadBack);
        assert_audit(&f, outcome, false).await;
        f.head();
        assert_eq!(
            wire_call(&f, request).await.1["code"],
            "call_outcome_unknown"
        );
    }
}
