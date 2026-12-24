use super::*;

fn replacing(effect: &str, old: &Value) -> Value {
    let mut params = add(effect);
    params["replaces"] = old["rule_id"].clone();
    params
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_mail_replacement_reports_uncertainty_and_reopens_without_either_allow() {
    let scratch = cortexkit_test_support::ScratchDir::new("mail-rule-replacement");
    let path = scratch.join("journal").join("email-rules.json");
    let mut f = Setup::new(Some(true), true);
    Arc::get_mut(&mut f.planes.management).unwrap().email_rules =
        email_rules::Store::isolated_disk(path.clone());
    let (writer, mut outgoing) = mpsc::channel(8);
    f.start(&writer, RULES_ADD, add("allow")).await;
    f.approve(confirmation(&mut outgoing).await);
    let original = reply(&mut outgoing).await["result"]["rules"][0].clone();
    assert_eq!(original["effect"], "allow");
    assert_eq!(
        serde_json::to_value(f.rows().await).unwrap(),
        json!([original])
    );

    let mut change = replacing("allow", &original);
    change["recipients"]["value"] = json!("replacement@example.org");
    f.start(&writer, RULES_ADD, change).await;
    let check = confirmation(&mut outgoing).await;
    // Fail after the new rows are visible, before the directory confirms them.
    email_rules::fail_next_directory_sync(&path);
    f.approve(check);
    assert_eq!(
        reply(&mut outgoing).await,
        json!({
            "outcome":"save_unconfirmed",
            "message":"Mail couldn’t confirm the change. Check Permissions before trying again."
        })
    );
    assert!(outgoing.try_recv().is_err());
    drop(f);
    let reopened = email_rules::Store::isolated_disk(path);
    assert!(reopened.list(Some(AGENT)).await.unwrap().is_empty());
}

#[tokio::test]
async fn allow_and_block_replacement_confirm_but_narrowing_skips_confirmation() {
    let f = Setup::new(Some(true), true);
    let old = f.seed().await;
    let other = f.seed().await;
    assert_ne!(old["rule_id"], other["rule_id"]);
    let (writer, mut outgoing) = mpsc::channel(8);
    let mut replaces = old;
    for (index, effect) in ["block", "allow"].into_iter().enumerate() {
        let before = f.reads.load(Ordering::SeqCst);
        f.start(&writer, RULES_ADD, replacing(effect, &replaces))
            .await;
        let corr = unblock_confirmation(&mut outgoing).await;
        assert_eq!(f.reads.load(Ordering::SeqCst), before + 1);
        assert_eq!(f.rows().await.len(), 2);
        f.approve(corr);
        let row = reply(&mut outgoing).await["result"]["rules"][0].clone();
        assert_eq!(row["effect"], effect);
        assert_ne!(row["rule_id"], replaces["rule_id"]);
        assert_eq!(f.reads.load(Ordering::SeqCst), before + 2);
        assert!(!f
            .planes
            .management
            .email_rules
            .revoke(replaces["rule_id"].as_str().unwrap())
            .await
            .unwrap());
        assert_eq!(
            serde_json::to_value(f.rows().await).unwrap(),
            json!([other, row])
        );
        replaces = row;
        let audit = f.planes.browser.journal_export_for_test().await;
        let audit: Vec<Value> = audit
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(audit.len(), index + 1);
        assert_eq!(
            audit[index]["detail"],
            json!({"event":"operator.confirm", "operation":RULES_ADD, "outcome":"confirmed"})
        );
    }
    let narrowed =
        f.call(RULES_ADD, replacing("block", &replaces)).await["result"]["rules"][0].clone();
    assert_eq!(narrowed["effect"], "block");
    assert_ne!(narrowed["rule_id"], replaces["rule_id"]);
    assert_eq!(
        serde_json::to_value(f.rows().await).unwrap(),
        json!([other, narrowed])
    );
}

#[tokio::test]
async fn replacing_a_block_rule_asks_the_unblock_check_and_widening_keeps_its_prompt() {
    let f = Setup::new(Some(true), true);
    let block = f.seed().await;
    let (writer, mut outgoing) = mpsc::channel(8);
    // Replacing a Block rule removes a "Don't allow" rule. The request names
    // permissions.unblock with kind operation, and the summary names the rule.
    f.start(&writer, RULES_ADD, replacing("allow", &block))
        .await;
    let check = unblock_confirmation(&mut outgoing).await;
    f.approve(check);
    let allow = reply(&mut outgoing).await["result"]["rules"][0].clone();
    assert_eq!(allow["effect"], "allow");

    // Replacing an Allow rule with another widens sending but removes no
    // denial: the request keeps the older bytes, with no kind or operation.
    f.start(&writer, RULES_ADD, replacing("allow", &allow))
        .await;
    let check = confirmation(&mut outgoing).await;
    f.approve(check);
    assert_eq!(
        reply(&mut outgoing).await["result"]["rules"][0]["effect"],
        "allow"
    );
    assert!(outgoing.try_recv().is_err());
}

#[tokio::test]
async fn scope_changes_are_rejected_before_and_after_confirmation() {
    for changed in [
        vec![],
        vec![account("a", false, &[REVIEWED])],
        vec![
            account("a", true, &["different@example.org"]),
            account("b", true, &[REVIEWED]),
        ],
        vec![
            account("a", true, &[REVIEWED]),
            account("b", true, &["Alias@EXAMPLE.ORG"]),
        ],
        vec![account("a", true, &["alias@example.org"])],
    ] {
        let expected = json!({"outcome":"email_scope_changed","detail":{"accounts":[{"mail_account_id":"a","addresses":[REVIEWED]}]}});
        let f = Setup::new(Some(true), true);
        let old = f.seed().await;
        let baseline = f.rows().await;
        let valid = f.accounts.lock().unwrap().clone();
        *f.accounts.lock().unwrap() = Ok(changed.clone());
        assert_eq!(f.call(RULES_ADD, replacing("allow", &old)).await, expected);
        assert_eq!(f.rows().await, baseline);

        *f.accounts.lock().unwrap() = valid;
        let (writer, mut outgoing) = mpsc::channel(8);
        f.start(&writer, RULES_ADD, replacing("allow", &old)).await;
        let check = unblock_confirmation(&mut outgoing).await;
        *f.accounts.lock().unwrap() = Ok(changed);
        f.approve(check);
        assert_eq!(reply(&mut outgoing).await, expected);
        assert_eq!(f.rows().await, baseline);
        assert!(outgoing.try_recv().is_err());
    }
}

#[tokio::test]
async fn replacement_revoked_during_confirmation_cannot_be_restored() {
    let f = Setup::new(Some(true), true);
    let old = f.seed().await;
    let id = old["rule_id"].as_str().unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    f.start(&writer, RULES_ADD, replacing("block", &old)).await;
    let check = unblock_confirmation(&mut outgoing).await;
    assert!(f.planes.management.email_rules.revoke(id).await.unwrap());
    f.approve(check);
    assert_eq!(reply(&mut outgoing).await, refusal("rule_unknown"));
    assert!(f.rows().await.is_empty());
    assert_eq!(
        f.call(RULES_ADD, replacing("block", &old)).await,
        refusal("rule_unknown")
    );
}

#[tokio::test]
async fn confirmation_refusals_and_audit_failure_leave_the_replaced_row() {
    let f = Setup::new(Some(true), true);
    let old = f.seed().await;
    let baseline = f.rows().await;
    for (ty, answer, expected) in [
        (
            FrameType::Error,
            json!({"code":"operator_declined","message":"refused"}),
            refusal("operator_confirmation_declined"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_declined","message":"refused","detail":{"reason":"caller_cancelled"}}),
            unavailable("cancelled"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_presence_unavailable","message":"refused"}),
            unavailable("presence_unavailable"),
        ),
        (
            FrameType::Error,
            json!({"code":"unsupported_control_frame","message":"refused"}),
            unavailable("unsupported"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_request_not_permitted","message":"refused"}),
            unavailable("not_permitted"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_summary_invalid","message":"refused"}),
            unavailable("summary_invalid"),
        ),
        (
            FrameType::Response,
            json!({"op":"operator.confirm","outcome":"other"}),
            unavailable("not_confirmed"),
        ),
    ] {
        let (writer, mut outgoing) = mpsc::channel(8);
        let before = f.reads.load(Ordering::SeqCst);
        f.start(&writer, RULES_ADD, replacing("allow", &old)).await;
        let check = unblock_confirmation(&mut outgoing).await;
        f.answer(check, ty, answer);
        assert_eq!(reply(&mut outgoing).await, expected);
        assert_eq!(f.rows().await, baseline);
        assert_eq!(f.reads.load(Ordering::SeqCst), before + 1);
        assert!(outgoing.try_recv().is_err());
    }

    f.planes
        .browser
        .with_ability_journal(|store| {
            store.unwrap().faults.arm("advance_allocator", 1);
            Ok(())
        })
        .await
        .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    f.start(&writer, RULES_ADD, replacing("allow", &old)).await;
    let check = unblock_confirmation(&mut outgoing).await;
    f.approve(check);
    assert_eq!(reply(&mut outgoing).await, refusal("journal_unavailable"));
    assert_eq!(f.rows().await, baseline);
}

fn unavailable(reason: &str) -> Value {
    json!({"outcome":"operator_confirmation_unavailable","detail":{"reason":reason}})
}

#[tokio::test(start_paused = true)]
async fn local_confirmation_failures_and_timeout_write_no_row() {
    let f = Setup::new(Some(true), true);
    let old = f.seed().await;
    let baseline = f.rows().await;
    let facts = desktop();
    let request = json!({"method":RULES_ADD,"params":replacing("allow", &old)});
    let frame = frame(FrameType::Request, CHANNEL, EPOCH, 7, request.clone());
    let (writer, mut outgoing) = mpsc::channel(8);
    for reason in ["no_channel", "deadline_too_short"] {
        let run = handle(
            &frame,
            &writer,
            &facts,
            &f.planes,
            RULES_ADD,
            request.as_object().unwrap(),
        );
        if reason == "no_channel" {
            run.await.unwrap();
        } else {
            TerminalArbiter::scope_for_test(
                frame.clone(),
                crate::call_context::CALL_DEADLINE
                    .scope(Instant::now() + Duration::from_secs(3), run),
            )
            .await
            .unwrap();
        }
        assert_eq!(reply(&mut outgoing).await, unavailable(reason));
        assert_eq!(f.rows().await, baseline);
    }
    f.start(&writer, RULES_ADD, replacing("allow", &old)).await;
    let check = unblock_confirmation(&mut outgoing).await;
    tokio::time::advance(Duration::from_secs(290)).await;
    let withdrawal = recv(&mut outgoing).await;
    assert_eq!(
        (withdrawal.header.ty, withdrawal.header.corr),
        (FrameType::Cancel, check)
    );
    assert_eq!(reply(&mut outgoing).await, unavailable("timeout"));
    assert_eq!(f.rows().await, baseline);
}

#[tokio::test]
async fn cancelling_or_losing_route_during_confirmed_read_keeps_the_old_row() {
    for stop in [FrameType::Cancel, FrameType::Goodbye] {
        let mut f = Setup::new(Some(true), true);
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let fixture = &mut Arc::get_mut(&mut f.planes.management)
            .unwrap()
            .email_fixture;
        let read = fixture.read.take().unwrap();
        let reads = f.reads.clone();
        fixture.read = Some(Arc::new({
            let (entered, release) = (entered.clone(), release.clone());
            move |may_ask| {
                let (entered, release, result) = (entered.clone(), release.clone(), read(may_ask));
                let second_read = reads.load(Ordering::SeqCst) == 3;
                Box::pin(async move {
                    if second_read {
                        entered.notify_one();
                        release.notified().await;
                    }
                    result.await
                })
            }
        }));
        let old = f.seed().await;
        let baseline = f.rows().await;
        let (writer, mut outgoing) = mpsc::channel(8);
        f.start(&writer, RULES_ADD, replacing("allow", &old)).await;
        let check = unblock_confirmation(&mut outgoing).await;
        f.approve(check);
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        let corr = if stop == FrameType::Cancel { 7 } else { 0 };
        crate::handle_frame(
            frame(stop, CHANNEL, EPOCH, corr, Value::Null),
            &writer,
            &f.planes,
        )
        .await
        .unwrap();
        release.notify_one();
        if stop == FrameType::Cancel {
            assert_eq!(reply(&mut outgoing).await, refusal("cancelled"));
        }
        tokio::time::timeout(HANG_GUARD, async {
            while f.planes.health.oldest_in_flight_instant().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(f.rows().await, baseline);
        assert!(outgoing.try_recv().is_err());
    }
}
