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
async fn a_rule_change_while_final_read_back_is_outstanding_cannot_undo_the_mark() {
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
    assert_eq!(receive(&mut outgoing).await.1["result"]["status"], "sent");
    assert_eq!(snapshot(&f, "send-key").state, CallState::Replied);
    writes(&fake, 1, 0);
    evidence(&fake, true, true);
    assert_audit(&f, "sent", None).await;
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
