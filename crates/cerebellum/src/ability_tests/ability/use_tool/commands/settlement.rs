use super::*;

#[cfg(mail_reviewed)]
#[tokio::test]
async fn mail_release_an_issued_command_stays_uncertain_and_redacts_on_replay() {
    let mut f = rig();
    seed(&f);
    let invocations = Arc::new(AtomicUsize::new(0));
    let count = invocations.clone();
    with_adapter(
        &mut f,
        Arc::new(move |context, _| {
            count.fetch_add(1, Ordering::SeqCst);
            assert!(context.terminal().begin_mutation().is_ok());
            context.terminal().witness().mark_committed();
            Box::pin(async {
                Outcome::TextMayRemain {
                    outcome: Box::new(Outcome::SendUncertain),
                    signature: Some("synthetic-private-signature".into()),
                }
            })
        }),
    );
    let request = command("send", INPUT, "", Some("uncertain-replay"));
    let (ty, full) = wire_call(&f, request.clone()).await;
    assert_eq!(ty, FrameType::Response);
    assert_eq!(full["result"]["status"], "uncertain");
    assert!(
        full.to_string().contains("synthetic-private-signature"),
        "{full}"
    );
    f.store()
        .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
        .unwrap();
    let (ty, redacted) = wire_call(&f, request.clone()).await;
    assert_eq!(ty, FrameType::Response);
    assert_eq!(redacted["result"], json!({"status": "uncertain"}));
    assert_eq!(redacted["effect_status"], "effect_indeterminate");
    assert!(redacted["message"]
        .as_str()
        .unwrap()
        .contains("An email's text may still be in Mail's list of signatures. Tell the person."));
    assert!(!redacted.to_string().contains("synthetic-private-signature"));
    assert_eq!(wire_call(&f, request).await.1, redacted);
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    assert_eq!(audit(&f).await.len(), 1);
}
use crate::journal::call_records::{CallRecords, InMemoryCallRecordStorage};
use cerebellum_ability::app_command::CommandArgs;
use std::time::Duration;
use tokio::sync::Notify;

fn durable(f: &mut Fixture) -> InMemoryCallRecordStorage {
    let storage = InMemoryCallRecordStorage::new();
    f.planes.calls = Arc::new(CallRecords::open(
        Box::new(storage.clone()),
        crate::wall_clock_ms(),
    ));
    storage
}

fn restart(f: &Fixture, storage: InMemoryCallRecordStorage) -> Fixture {
    let mut restarted = rig();
    never_invoke(&mut restarted);
    restarted.planes.routes = Arc::clone(&f.planes.routes);
    restarted.planes.calls = Arc::new(CallRecords::open(Box::new(storage), crate::wall_clock_ms()));
    restarted
}

#[tokio::test]
async fn a_running_key_and_a_restarted_started_record_never_run_a_second_send() {
    let mut f = rig();
    let storage = durable(&mut f);
    seed(&f);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let sends = Arc::new(AtomicUsize::new(0));
    with_adapter(
        &mut f,
        Arc::new({
            let (entered, release, sends) = (entered.clone(), release.clone(), sends.clone());
            move |context, args| {
                assert_eq!(context.key(), Some("running"));
                assert_eq!(context.request(), (CHANNEL, 1, 7));
                assert!(context.deadline().unwrap() > Instant::now());
                assert!(context.has_route());
                assert!(!context.cancel_handle().unwrap().is_cancelled());
                assert!(
                    TerminalArbiter::current().is_none(),
                    "task locals are not inherited"
                );
                assert!(context.guard().check().is_ok());
                let CommandArgs::MailSend(draft) = args else {
                    panic!("wrong decoder")
                };
                assert_eq!(draft.body(), "private-body-marker");
                let (entered, release, sends) = (entered.clone(), release.clone(), sends.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    assert!(context.terminal().begin_mutation().is_ok());
                    context.terminal().witness().mark_committed();
                    sends.fetch_add(1, Ordering::SeqCst);
                    Outcome::Sent
                })
            }
        }),
    );
    let (writer, mut outgoing) = mpsc::channel(8);
    let request = command("send", INPUT, "", Some("running"));
    crate::handle_frame_for_test(raw(CHANNEL, 7, request.clone()), &writer, &f.planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    assert!(audit(&f).await.is_empty());
    let (_, reply) = exchange(&f, raw(CHANNEL, 8, request.clone())).await;
    assert_eq!(reply["code"], "call_in_flight");
    let (_, reply) = wire_call(&restart(&f, storage), request.clone()).await;
    assert_eq!(reply["code"], "call_outcome_unknown");
    assert_eq!(sends.load(Ordering::SeqCst), 0);

    release.notify_one();
    let (_, reply) = receive(&mut outgoing).await;
    assert_eq!(reply["result"]["status"], "sent");
    assert_eq!(snapshot(&f, "running").state, CallState::Replied);
    assert_eq!(wire_call(&f, request.clone()).await.1, reply);

    f.bind(
        CHANNEL + 1,
        "ability-head",
        false,
        Some("another-agent"),
        true,
        ABILITY_USE_CAPABILITY,
    );
    let (ty, other) = exchange(&f, raw(CHANNEL + 1, 8, request.clone())).await;
    assert_eq!(ty, FrameType::Error, "{other}");
    assert!(other.get("result").is_none());
    f.store().revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
    // The permission ended, but the agent still learns that the email went out.
    // Otherwise it could send it again after the person allows Mail again.
    let sent = json!({
        "ability": MAIL_DRAFTS, "version": reply["version"], "action": "send",
        "result": {"status": "sent"},
    });
    assert_eq!(reply, sent);
    assert_eq!(wire_call(&f, request.clone()).await.1, sent);
    seed(&f);
    assert_eq!(wire_call(&f, request).await.1, sent);
    f.store().revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
    // Another agent or another key learns nothing about it.
    let request = command("send", INPUT, "", Some("running"));
    let (ty, other) = exchange(&f, raw(CHANNEL + 1, 8, request)).await;
    assert_eq!(ty, FrameType::Error, "{other}");
    assert!(!other.to_string().contains("sent"), "{other}");
    f.service.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: false,
        ..Default::default()
    }));
    let (_, new_key) = wire_call(&f, command("send", INPUT, "", Some("new-key"))).await;
    assert_eq!(new_key["outcome"], "ability_card_unsupported", "{new_key}");
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    let rows = audit(&f).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["what"], "send");
    assert_eq!(rows[0]["how"], "sent");
    assert_eq!(rows[1]["how"], "ability_card_unsupported");
}

#[tokio::test]
async fn evicted_and_restarted_records_reply_from_their_state_not_the_adapter() {
    let mut f = rig();
    let storage = durable(&mut f);
    seed(&f);
    let invocations = Arc::new(AtomicUsize::new(0));
    with_adapter(
        &mut f,
        Arc::new({
            let invocations = invocations.clone();
            move |context, args| {
                invocations.fetch_add(1, Ordering::SeqCst);
                let outcome = match context.key().unwrap() {
                    "blocked" => Outcome::Refused("blocked_by_rule"),
                    "sender" => Outcome::Refused("sender_not_configured"),
                    key => {
                        assert!(context.terminal().begin_mutation().is_ok());
                        if key == "never-issued" {
                            Outcome::Refused("content_mismatch")
                        } else {
                            context.terminal().witness().mark_committed();
                            match args {
                                CommandArgs::MailCreateDraft(_) => Outcome::Created,
                                CommandArgs::MailSend(_) if key == "uncertain" => {
                                    Outcome::Uncertain
                                }
                                CommandArgs::MailSend(_) => Outcome::Sent,
                                CommandArgs::PhotoshopDocuments
                                | CommandArgs::PhotoshopExport(_) => {
                                    panic!("the Mail fixture received a Photoshop command")
                                }
                            }
                        }
                    }
                };
                Box::pin(async move { outcome })
            }
        }),
    );
    let cases = [
        (
            "create_draft",
            "draft",
            CallState::Replied,
            "call_result_not_retained",
        ),
        (
            "send",
            "send",
            CallState::Replied,
            "call_result_not_retained",
        ),
        (
            "send",
            "blocked",
            CallState::Refused,
            "call_result_not_retained",
        ),
        (
            "send",
            "sender",
            CallState::Refused,
            "call_result_not_retained",
        ),
        (
            "send",
            "uncertain",
            CallState::Unknown,
            "call_outcome_unknown",
        ),
        (
            "send",
            "never-issued",
            CallState::Unknown,
            "call_outcome_unknown",
        ),
    ];
    for (action, key, state, _) in cases {
        let (_, reply) = wire_call(&f, command(action, INPUT, "", Some(key))).await;
        if key == "uncertain" {
            assert_eq!(reply["result"]["status"], "uncertain");
            assert_eq!(reply["effect_status"], "effect_indeterminate");
            assert!(reply.get("outcome").is_none());
        }
        assert_eq!(snapshot(&f, key).state, state, "{reply}");
    }
    f.store().revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
    for (key, reason) in [
        ("blocked", "blocked_by_rule"),
        ("sender", "sender_not_configured"),
    ] {
        let (_, reply) = wire_call(&f, command("send", INPUT, "", Some(key))).await;
        assert_eq!(reply, json!({"outcome":reason}));
    }
    let facts = f.planes.routes.get(CHANNEL, 1).unwrap();
    f.planes
        .calls
        .end_conversation(&facts.identity.conversation_key);
    let restarted = restart(&f, storage);
    for (action, key, state, expected) in cases {
        for plane in [&f, &restarted] {
            let row = snapshot(plane, key);
            assert_eq!(row.state, state);
            assert!(row.reply.is_none());
            let (ty, reply) = wire_call(plane, command(action, INPUT, "", Some(key))).await;
            assert_eq!(ty, FrameType::Error, "{reply}");
            assert_eq!(reply["code"], expected);
            if let Some(reason) = row.refusal_reason {
                assert!(reply["message"].as_str().unwrap().contains(&reason));
            }
        }
    }
    assert_eq!(invocations.load(Ordering::SeqCst), cases.len());
}

/// Nobody waits for an automation, so its draft or email never makes macOS ask the
/// person whether this program may control Mail.
#[tokio::test]
async fn only_a_call_that_a_fonso_makes_itself_may_raise_macos_question_about_mail() {
    let mut f = rig();
    let flow = CHANNEL + 1;
    let capability = ABILITY_USE_CAPABILITY;
    f.bind(flow, "commands-flow", true, Some(AGENT), true, capability);
    seed(&f);
    let asks = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asks);
    let adapter = move |context: crate::ability_use::host_command::Context, _| {
        seen.lock().unwrap().push(context.macos_may_ask());
        Box::pin(async { Outcome::Refused("automation_permission_required") }) as _
    };
    with_adapter(&mut f, Arc::new(adapter));
    for action in ["create_draft", "send"] {
        for (channel, may_ask) in [(CHANNEL, true), (flow, false)] {
            let key = format!("{action}-{channel}");
            let frame = raw(channel, 7, command(action, INPUT, "", Some(&key)));
            let (_, reply) = exchange(&f, frame).await;
            assert_eq!(reply["outcome"], "automation_permission_required");
            let asked = asks.lock().unwrap().pop();
            assert_eq!(asked, Some(may_ask), "{action} on {channel}");
        }
    }
}

#[tokio::test]
async fn keyless_drafts_remain_separate_invocations_with_their_own_request_identity() {
    let mut f = rig();
    f.bind(
        CHANNEL,
        "sessionless-draft-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    seed(&f);
    let requests = Arc::new(Mutex::new(Vec::new()));
    with_adapter(
        &mut f,
        Arc::new({
            let requests = requests.clone();
            move |context, input| {
                assert!(matches!(input, CommandArgs::MailCreateDraft(_)));
                assert!(context.key().is_none());
                assert!(context.terminal().begin_mutation().is_ok());
                context.terminal().witness().mark_committed();
                requests.lock().unwrap().push(context.request());
                Box::pin(async { Outcome::Created })
            }
        }),
    );
    for corr in [7, 8] {
        let (_, reply) = exchange(
            &f,
            raw(CHANNEL, corr, command("create_draft", INPUT, "", None)),
        )
        .await;
        assert_eq!(reply["result"]["status"], "created");
    }
    assert_eq!(
        *requests.lock().unwrap(),
        [(CHANNEL, 1, 7), (CHANNEL, 1, 8)]
    );
    assert_eq!(f.planes.calls.record_count(), 0);
    no_card_or_read(&f);
}

#[tokio::test]
async fn late_worker_ends_its_guard_and_audits_actual_outcome_after_the_outer_terminal() {
    let mut f = rig();
    seed(&f);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let guard = Arc::new(Mutex::new(None));
    with_adapter(
        &mut f,
        Arc::new({
            let (entered, release, guard) = (entered.clone(), release.clone(), guard.clone());
            move |context, _| {
                *guard.lock().unwrap() = Some(context.guard().clone());
                context.take_over_activity_for_test();
                let (entered, release) = (entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    assert!(context.terminal().stopped());
                    assert!(context.cancel_handle().unwrap().is_cancelled());
                    Outcome::Refused("withdrawn")
                })
            }
        }),
    );
    let request = command("send", INPUT, "", Some("late"));
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(raw(CHANNEL, 7, request.clone()), &writer, &f.planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    let cancel = Frame::build(
        FrameType::Cancel,
        crate::control_flags(),
        CHANNEL,
        1,
        7,
        Vec::new(),
    )
    .unwrap();
    crate::handle_frame_for_test(cancel, &writer, &f.planes)
        .await
        .unwrap();
    let (_, terminal) = receive(&mut outgoing).await;
    assert_eq!(terminal["outcome"], "cancelled", "{terminal}");
    assert!(
        audit(&f).await.is_empty(),
        "the outer stop does not own the worker audit"
    );
    assert!(f.planes.health.detached_workers() > 0);

    // Let the adapter finish after both the release wait and the two-second
    // grace normally allowed for an in-flight packaged ability action.
    tokio::time::sleep(Duration::from_millis(
        crate::budgets::RELEASE_BUDGET_MS.max(2000) + 10,
    ))
    .await;
    release.notify_one();
    let audit = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let rows = audit(&f).await;
            if !rows.is_empty() {
                break rows;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["what"], "send");
    assert_eq!(audit[0]["how"], "withdrawn");
    assert_eq!(
        guard
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .check()
            .unwrap_err()
            .code(),
        "withdrawn"
    );
    assert!(
        outgoing.try_recv().is_err(),
        "late completion must not send a second terminal"
    );
    f.store().revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
    assert_eq!(wire_call(&f, request).await.1, terminal);
}
