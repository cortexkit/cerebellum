use super::*;
use crate::ability_grants::{
    mail_limit::{Evidence, FreshAnswer, FreshAnswers, WatchStamp},
    GuardRefusal,
};
use crate::mail_restrictions::wire::{Access, Inventory, Residence};
use std::{num::NonZeroU64, sync::atomic::AtomicBool, time::Duration};
use tokio::sync::{oneshot, watch, Notify};

const DRAFT_INPUT: &str = r#"{"from":"From@example.net","to":["test@example.com"],"subject":"Synthetic draft","body":"Synthetic text"}"#;

pub(super) fn declare_v1(f: &Fixture) {
    let scope = f.planes.routes.get(CHANNEL, 1).unwrap().scope;
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("command-disclosure-test", "synthetic-session"),
        principal("prefrontal"),
        None,
        Some(&[cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()]),
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(scope);
    facts.effective_capability_scope = Some(vec![ABILITY_USE_CAPABILITY.into()]);
    f.planes.routes.insert(CHANNEL, 1, facts);
}

fn pause_before_queue(f: &Fixture) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (arrive, arrived) = oneshot::channel();
    let (proceed, waiting) = oneshot::channel();
    let mut pause = Some((arrive, waiting));
    *f.planes.egress_deadlines.mail_before_queue.lock().unwrap() = Some(Box::new(move |_| {
        let (arrive, waiting) = pause.take().unwrap();
        Box::pin(async move {
            arrive.send(()).unwrap();
            tokio::time::timeout(HANG_GUARD, waiting)
                .await
                .unwrap()
                .unwrap();
        })
    }));
    (arrived, proceed)
}

async fn start(f: &Fixture, body: &str) -> mpsc::Receiver<Frame> {
    let (writer, out) = mpsc::channel(8);
    crate::handle_frame_for_test(raw(CHANNEL, 7, body), &writer, &f.planes)
        .await
        .unwrap();
    out
}

pub(super) fn projected(reply: &Value, v1: bool) -> &Value {
    if v1 {
        assert!(reply["content"].is_array(), "{reply}");
        &reply["structuredContent"]
    } else {
        reply
    }
}

#[tokio::test]
async fn mail_command_c9_redacts_at_the_final_queue_in_both_encodings_and_on_replay() {
    for v1 in [false, true] {
        let mut f = rig();
        if v1 {
            declare_v1(&f);
        }
        seed(&f);
        let actions = Arc::new(AtomicUsize::new(0));
        let count = actions.clone();
        with_adapter(
            &mut f,
            Arc::new(move |context, _| {
                count.fetch_add(1, Ordering::SeqCst);
                context.terminal.rule_save().saved();
                assert!(context.terminal.begin_mutation().is_ok());
                context.terminal.witness().mark_committed();
                Box::pin(async {
                    Outcome::TextMayRemain {
                        outcome: Box::new(Outcome::Copied {
                            outcome: Box::new(Outcome::SendUncertain),
                            sender: "hidden-copy@example.test".into(),
                        }),
                        signature: Some("hidden-signature".into()),
                    }
                })
            }),
        );
        let req = command("send", INPUT, "", Some("c9"));
        let (at_queue, proceed) = pause_before_queue(&f);
        let mut out = start(&f, &req).await;
        tokio::time::timeout(HANG_GUARD, at_queue)
            .await
            .unwrap()
            .unwrap();
        f.store()
            .observe_mail_limit(AGENT, NonZeroU64::MIN)
            .unwrap();
        proceed.send(()).unwrap();
        let (_, reply) = receive(&mut out).await;
        let body = projected(&reply, v1);
        assert_eq!(
            body,
            &json!({
                "ability": MAIL_DRAFTS, "version": "1.0.0", "action": "send",
                "result": {"status": "uncertain"}, "effect_status": "effect_indeterminate",
                "rule_saved": true,
                "message": "The rule was saved, but it isn't certain that the email was sent. An email's text may still be in Mail's list of signatures. Tell the person."
            })
        );
        assert!(!reply.to_string().contains("hidden-"), "{reply}");
        assert_ne!(reply["isError"], true);
        let (_, repeated) = wire_call(&f, req).await;
        assert_eq!(projected(&repeated, v1), body);
        assert!(!repeated.to_string().contains("hidden-"));
        assert_eq!(actions.load(Ordering::SeqCst), 1);
        assert_eq!(snapshot(&f, "c9").state, CallState::Unknown);
    }
}

#[tokio::test]
async fn mail_command_c12_redacts_a_real_sender_refusal_but_not_while_permitted() {
    let fake = crate::ability_use::host_command::mail::tests::Fake::sole_owner();
    let store = Arc::new(AbilityGrants::in_memory());
    store.enable_unrestricted_mail_fixture(AGENT);
    seed_owner(&store, AGENT);
    let f = send::with_store(&fake, store.clone(), AGENT);
    let input = r#"{"from":"hidden-sender@example.test","to":["test@example.com"],"subject":"Synthetic","body":"Synthetic"}"#;
    let full = wire_call(&f, command("send", input, "", Some("permitted")))
        .await
        .1;
    assert_eq!(
        full,
        json!({"outcome": "sender_not_configured", "from": "hidden-sender@example.test"})
    );
    let (at_queue, proceed) = pause_before_queue(&f);
    let req = command("send", input, "", Some("limited"));
    let mut out = start(&f, &req).await;
    tokio::time::timeout(HANG_GUARD, at_queue)
        .await
        .unwrap()
        .unwrap();
    store.observe_mail_limit(AGENT, NonZeroU64::MIN).unwrap();
    proceed.send(()).unwrap();
    let safe = json!({"outcome": "sender_not_configured"});
    assert_eq!(receive(&mut out).await.1, safe);
    assert_eq!(wire_call(&f, req).await.1, safe);
    use crate::ability_use::host_command::mail::tests::Step::Accounts;
    assert_eq!(fake.steps(), [Accounts, Accounts]);
}

pub(super) struct Registry {
    watch: watch::Receiver<WatchStamp>,
    inventory: Arc<Inventory>,
    order: AtomicUsize,
    residence_revision: AtomicUsize,
    silent: AtomicBool,
    refuse: AtomicBool,
    read: mpsc::UnboundedSender<Instant>,
}

impl FreshAnswers for Arc<Registry> {
    fn answer<'a>(
        &'a self,
        store: &'a AbilityGrants,
        owner: &'a str,
        cutoff: Instant,
    ) -> FreshAnswer<'a> {
        Box::pin(async move {
            let _ = self.read.send(cutoff);
            if self.silent.load(Ordering::Acquire) {
                std::future::pending::<()>().await;
            }
            let unknown = || store.mail_refusal(owner);
            if self.refuse.load(Ordering::Acquire) {
                return Err(unknown());
            }
            let stamp = *self.watch.borrow();
            let began = self.order.fetch_add(2, Ordering::SeqCst) as u64 + 1;
            let access = store
                .publish_mail_access(
                    owner,
                    stamp,
                    Access {
                        position: self.inventory.position,
                        residence: Residence::Here,
                        residence_revision: self.residence_revision.load(Ordering::Acquire) as u64,
                        restriction_revision: 0,
                        restricted: false,
                    },
                    began,
                    began + 1,
                )
                .ok_or_else(unknown)?;
            let (proof, _) = store.mail_file_proof(owner).map_err(|_| unknown())?;
            store
                .verify_mail_pair(
                    owner,
                    &Evidence {
                        stamp,
                        inventory: &self.inventory,
                        access: &access,
                    },
                    proof,
                    cutoff,
                )?
                .ok_or_else(unknown)
        })
    }
}

type WatchedStore = (
    Arc<AbilityGrants>,
    Arc<Registry>,
    watch::Sender<WatchStamp>,
    mpsc::UnboundedReceiver<Instant>,
);

pub(super) fn watched_store(home: &std::path::Path) -> WatchedStore {
    let open = || AbilityGrants::at_data_home(home, Some("synthetic-machine".into()));
    // Install the saved grant before startup. The reopened store can only
    // admit with the synthetic registry's current inventory and live answer.
    let setup = open();
    setup.enable_unrestricted_mail_fixture(AGENT);
    seed_owner(&setup, AGENT);
    drop(setup);
    let store = Arc::new(open());
    let stamp = WatchStamp {
        open: true,
        observation: 1,
        connection: 1,
        hard_end: 0,
        ended: false,
    };
    let (watch, observed) = watch::channel(stamp);
    let (read, reads) = mpsc::unbounded_channel();
    let registry = Arc::new(Registry {
        watch: observed.clone(),
        inventory: Arc::new(Inventory {
            position: 0,
            rows: vec![],
        }),
        order: AtomicUsize::new(0),
        residence_revision: AtomicUsize::new(0),
        silent: AtomicBool::new(false),
        refuse: AtomicBool::new(false),
        read,
    });
    assert!(store
        .install_mail_reader(
            registry.clone(),
            observed,
            Some("0123456789abcdef0123456789abcdef"),
            Arc::new(Notify::new()),
            Arc::new(Notify::new())
        )
        .unwrap());
    assert!(store.publish_mail_inventory(stamp, Some(registry.inventory.clone())));
    (store, registry, watch, reads)
}

#[tokio::test]
async fn mail_c19_a_send_filing_with_an_early_allow_is_withdrawn_if_refresh_fails() {
    use crate::ability_use::host_command::mail::tests::{Fake, Step};
    use crate::cingulate_client::{features::CingulateFeatures, wire, Reply};

    let home = cortexkit_test_support::ScratchDir::new("mail-send-filing");
    let (store, registry, watch, _reads) = watched_store(home.path());
    let fake = Fake::sole_owner();
    let f = send::with_store(&fake, store.clone(), AGENT);
    f.service.report_features(Some(CingulateFeatures {
        transient_preview_once: true,
        ..Default::default()
    }));
    let (called, started) = oneshot::channel();
    let (reply, response) = oneshot::channel();
    let (withdrawing, withdrawn) = oneshot::channel();
    let (withdraw_reply, withdraw_response) = oneshot::channel();
    f.service.then(
        wire::CONSENT_REQUEST,
        Reply::Controlled {
            called,
            reply: response,
        },
    );
    f.service.then(
        wire::CONSENT_WITHDRAW,
        Reply::Controlled {
            called: withdrawing,
            reply: withdraw_response,
        },
    );
    let call = wire_call(
        &f,
        command("send", send::SEND, "", Some("send-failed-refresh")),
    );
    tokio::pin!(call);
    tokio::select! {
        _ = &mut call => panic!("the review must be filed"),
        started = tokio::time::timeout(HANG_GUARD, started) => started.unwrap().unwrap(),
    }
    let current = *watch.borrow();
    let next = WatchStamp {
        observation: current.observation + 1,
        ..current
    };
    registry.refuse.store(true, Ordering::Release);
    watch.send_replace(next);
    assert!(store.publish_mail_inventory(next, Some(registry.inventory.clone())));
    let answered = json!({"elicitation_id":"mail-review-synthetic", "state":"answered", "answered_choice_id":"approve"});
    reply.send(answered.clone()).unwrap();
    let (_, reply) = tokio::time::timeout(HANG_GUARD, &mut call).await.unwrap();
    tokio::time::timeout(HANG_GUARD, withdrawn)
        .await
        .unwrap()
        .unwrap();
    withdraw_reply.send(answered).unwrap();
    assert_eq!(
        reply["outcome"],
        GuardRefusal::MailLimitUnknown { retryable: true }.code()
    );
    assert!(!fake
        .steps()
        .iter()
        .any(|step| matches!(step, Step::Make | Step::Send)));
    assert!(!f.service.methods().contains(&wire::CONSENT_DETACH.into()));
}

#[tokio::test]
async fn mail_command_c8_a_lost_watch_after_make_keeps_the_draft_warning() {
    use crate::ability_use::host_command::mail::tests::{Fake, Step};
    let home = cortexkit_test_support::ScratchDir::new("command-watch-loss");
    let (store, _, watch, _reads) = watched_store(home.path());
    let mut fake = Fake::sole_owner();
    fake.hook = Some(Arc::new(move |step| {
        if step == Step::Make {
            watch.send_modify(|stamp| {
                stamp.open = false;
                stamp.hard_end += 1;
            });
        }
        None
    }));
    let f = send::with_store(&fake, store, AGENT);
    let request = command("create_draft", DRAFT_INPUT, "", Some("c8"));
    let (_, reply) = wire_call(&f, request.clone()).await;
    assert_eq!(
        reply["outcome"],
        GuardRefusal::MailLimitUnknown { retryable: false }.code()
    );
    assert_eq!(reply["residual_message"], true);
    assert!(reply["message"]
        .as_str()
        .unwrap()
        .contains("An incomplete one may be in Drafts"));
    assert!(reply.get("retryable").is_none());
    assert!(reply.get("remedy").is_none());
    assert_eq!(fake.steps().last(), Some(&Step::Make));
    assert_eq!(wire_call(&f, request).await.1, reply);
}

#[tokio::test]
async fn mail_command_c10_the_final_check_freezes_the_renewed_watch_for_reply_and_replay() {
    use crate::ability_use::host_command::mail::tests::{Fake, Step};
    for (before_callback, after_issue) in [(false, false), (false, true), (true, false)] {
        let home = cortexkit_test_support::ScratchDir::new("command-renewed-authority");
        let (store, registry, watch, _reads) = watched_store(home.path());
        let advance = Arc::new({
            let store = store.clone();
            move || {
                watch.send_modify(|stamp| stamp.observation += 1);
                let stamp = *watch.borrow();
                assert!(store.publish_mail_inventory(stamp, Some(registry.inventory.clone())));
            }
        });
        let mut fake = Fake::sole_owner();
        fake.hook = Some(Arc::new({
            let advance = advance.clone();
            move |step| {
                if step
                    == if before_callback {
                        Step::Save
                    } else {
                        Step::Make
                    }
                {
                    advance();
                }
                None
            }
        }));
        if after_issue {
            fake.after_issue = Some(Arc::new(move |step| {
                assert_eq!(step, Step::Save);
                advance();
                None
            }));
        }
        let f = send::with_store(&fake, store, AGENT);
        let request = command("create_draft", DRAFT_INPUT, "", Some("c10-renewed"));
        let reply = wire_call(&f, request.clone()).await.1;
        if before_callback {
            assert!(!fake.steps().contains(&Step::Save));
            assert_eq!(
                reply["outcome"],
                GuardRefusal::MailLimitUnknown { retryable: false }.code()
            );
            assert_eq!(reply["residual_message"], true);
            assert!(reply.get("retryable").is_none());
        } else {
            assert!(
                fake.steps().contains(&Step::Save),
                "{reply}: {:?}",
                fake.steps()
            );
            assert_eq!(reply["result"], json!({"status":"created"}));
            assert_eq!(
                reply["message"].as_str(),
                after_issue.then_some("The draft was created.")
            );
        }
        assert_eq!(wire_call(&f, request).await.1, reply);
        assert_eq!(
            fake.steps()
                .iter()
                .filter(|&&step| step == Step::Make)
                .count(),
            1
        );
    }
}

fn start_arbitrated(
    f: &Fixture,
    req: Frame,
    deadline: Instant,
) -> (
    Arc<TerminalArbiter>,
    mpsc::Receiver<Frame>,
    tokio::task::JoinHandle<()>,
) {
    let planes = f.planes.clone();
    let terminal = Arc::new(TerminalArbiter::new(req.clone()));
    let guard = Arc::new(planes.health.enter_request());
    let cancel = planes.cancellations.register((CHANNEL, 1, req.header.corr));
    let (writer, out) = mpsc::channel(8);
    let (proxy, outgoing) = mpsc::channel(8);
    let route_planes = planes.clone();
    let task = tokio::spawn(crate::run_arbitrated_route(
        async move { crate::handle_keyed_tool_request(req, &proxy, &route_planes).await },
        outgoing,
        writer,
        planes,
        cancel,
        guard,
        terminal.clone(),
        deadline,
        deadline + Duration::from_secs(2),
    ));
    (terminal, out, task)
}

#[tokio::test]
async fn mail_command_c10_silent_replay_uses_its_own_cutoff_and_marker_does_not_wait() {
    for interruption in ["silent", "marker", "lost watch", "changed residence"] {
        let home = cortexkit_test_support::ScratchDir::new("command-replay-authority");
        let (store, registry, watch, mut reads) = watched_store(home.path());
        let stamp = *watch.borrow();
        let fake = crate::ability_use::host_command::mail::tests::Fake::sole_owner();
        let mut f = send::with_store(&fake, store, AGENT);
        let issued = Arc::new(AtomicUsize::new(0));
        let count = issued.clone();
        with_adapter(
            &mut f,
            Arc::new(move |context, _| {
                count.fetch_add(1, Ordering::SeqCst);
                assert!(context.terminal.begin_mutation().is_ok());
                context.terminal.witness().mark_committed();
                Box::pin(async {
                    Outcome::Copied {
                        outcome: Box::new(Outcome::Sent),
                        sender: "hidden-copy@example.test".into(),
                    }
                })
            }),
        );
        let body = command("send", INPUT, "", Some("c10"));
        let first = wire_call(&f, body.clone()).await.1;
        assert_eq!(
            first["result"],
            json!({"status":"sent","copy_to_sender":true}),
            "{first}"
        );
        while reads.try_recv().is_ok() {}
        if interruption == "changed residence" {
            registry.residence_revision.store(1, Ordering::Release);
        } else {
            registry.silent.store(true, Ordering::Release);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let (_, mut out, task) = start_arbitrated(&f, raw(CHANNEL, 8, body.as_str()), deadline);
        let cutoff = tokio::time::timeout(HANG_GUARD, reads.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cutoff, deadline - crate::mail_address::reads::REPLY_RESERVE);
        match interruption {
            "marker" => watch.send_replace(WatchStamp {
                observation: 2,
                ..stamp
            }),
            "lost watch" => watch.send_replace(WatchStamp {
                open: false,
                hard_end: 1,
                ..stamp
            }),
            _ => stamp,
        };
        let end = if interruption == "silent" {
            deadline
        } else {
            cutoff - Duration::from_millis(100)
        };
        let (_, reply) = tokio::time::timeout_at(end, receive(&mut out))
            .await
            .unwrap();
        if interruption == "silent" {
            assert!(Instant::now() >= cutoff);
        }
        task.await.unwrap();
        assert_eq!(reply["result"], json!({"status":"sent"}), "{reply}");
        assert!(!reply.to_string().contains("hidden-copy"));
        assert!(
            reads.try_recv().is_err(),
            "one fresh answer, never a renewed wait"
        );
        registry.silent.store(false, Ordering::Release);
        assert_eq!(wire_call(&f, body).await.1, reply);
        assert_eq!(issued.load(Ordering::SeqCst), 1);
    }
}
