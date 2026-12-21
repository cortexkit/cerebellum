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
    writes(&fake, 0, 1);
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
        writes(&fake, usize::from(issued), usize::from(!issued));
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
    writes(&fake, 0, 1);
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
    writes(&fake, 1, 0);
}

#[tokio::test]
async fn stuck_native_send_is_reported_uncertain_when_the_revoke_bound_expires() {
    let (fake, entered, release) = pause_adapter(Send, true);
    let f = rig_for(&fake, false);
    let allow = add(&f, Effect::Allow).await;
    let (_writer, mut outgoing) = start(&f, SEND).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    tokio::time::pause();

    let revoke = revoke_allow_from_feed(&f, &allow);
    tokio::pin!(revoke);
    assert!(poll_once(revoke.as_mut()).await.is_pending());
    tokio::time::advance(Duration::from_millis(600)).await;
    assert!(poll_once(revoke.as_mut()).await.is_pending());
    tokio::time::advance(Duration::from_millis(101)).await;
    assert!(
        poll_once(revoke.as_mut()).await.is_ready(),
        "withdrawal still waiting after its bound"
    );

    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["result"]["status"], "uncertain");
    assert_eq!(reply["effect_status"], "effect_indeterminate");
    assert_audit(&f, "uncertain", None).await;
    release.send(()).unwrap();
    writes(&fake, 1, 0);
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
    writes(&fake, 1, 0);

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
            assert_eq!(reply, json!({"outcome":"withdrawn"}));
            assert_eq!(fake.events().last(), Some(&(Delete, Some(0))));
            "withdrawn"
        };
        writes(&fake, usize::from(after_issue), usize::from(!after_issue));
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
        json!({"outcome":"withdrawn"})
    );
    writes(&fake, 0, 1);
    evidence(&fake, true, false);
    assert_audit(&f, "withdrawn", None).await;
}

async fn revoke_mail_ability(f: &Fixture, agent: &str, channel: u16) {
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
            serde_json::to_vec(&json!({
                "method": "ability_access.revoke",
                "params": {"agent_id": agent, "ability": MAIL_DRAFTS},
            }))
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(kind, FrameType::Response);
    assert_eq!(reply, json!({"result":{"state":"none"}}));
    assert!(f
        .store()
        .snapshot(agent, MAIL_DRAFTS)
        .unwrap()
        .row
        .is_none());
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
                assert!(!steps.contains(&Delete));
                assert_eq!(steps.contains(&Id), event == Save);
                success
            } else {
                assert_eq!(reply, json!({"outcome":"withdrawn"}));
                assert_eq!(snapshot(&f, "mail-issue").state, CallState::Unknown);
                assert!(steps.ends_with(&[FinalReadBack, Delete]), "{steps:?}");
                assert_eq!(fake.events().last(), Some(&(Delete, Some(0))));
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
async fn real_terminal_before_or_after_mark_does_not_replace_worker_cleanup_and_audit() {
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
        writes(&fake, usize::from(after_mark), usize::from(!after_mark));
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
                writes(&fake, 1, 0);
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
async fn adapter_budget_preserves_the_delete_window_only_until_send_is_issued() {
    for (stage, change, delete) in [
        (Accounts, Change::Spend(Duration::from_secs(19)), false),
        (SetContent, Change::SpendBudget, true),
        (ReadBack, Change::SpendBudget, true),
        (ReReadAccounts, Change::SpendBudget, true),
    ] {
        let fake = fake_at(stage, change);
        let f = rig_for(&fake, false);
        add(&f, Effect::Allow).await;
        assert_eq!(send(&f, SEND).await["outcome"], "expired", "{stage:?}");
        assert_eq!(fake.steps().contains(&Make), delete);
        writes(&fake, 0, usize::from(delete));
        evidence(&fake, false, false);
        assert_audit(&f, "expired", None).await;
    }
}
