use super::*;
use crate::email_rules::matching::{Path, SendScope};

/// A completed send of one email whose rule was saved from the card.
fn sent_after_saving() -> Vec<Step> {
    let mut steps = vec![
        Accounts,
        ReReadAccounts,
        ListSignatures,
        Make,
        SetSender,
        SetSubject,
        AddTo,
    ];
    steps.extend(TEXT);
    steps.extend([
        ReadBack,
        ReReadAccounts,
        SaveBeforeSend,
        FinalReadBack,
        FinalSignature,
        Send,
    ]);
    steps
}

#[tokio::test]
async fn a_verified_answer_saves_the_rule_before_the_message_is_made_and_then_sends() {
    for surface in ["phone.json", "paired-desktop.json", "local-desktop.json"] {
        let disk = Disk::new();
        let at_make = Arc::new(Mutex::new(None));
        let mut fake = Fake::sole_owner();
        let (seen, path) = (Arc::clone(&at_make), disk.rules.clone());
        fake.hook = Some(Arc::new(move |step| {
            if step == Make {
                let saved = std::fs::read_to_string(&path).unwrap();
                *seen.lock().unwrap() = Some(saved.contains("zoe@example.com"));
            }
            None
        }));
        let mut f = rig_with(&fake);
        disk.install(&mut f);
        let asked = ask(&f, TO_ZOE).await;
        let review = asked.card["requester_ref"].as_str().unwrap().to_owned();
        let record = always(&asked.card, surface);
        let (_writer, mut outgoing) = asked.answer(record);
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(
            result_of(&reply),
            json!({"result": {"status": "sent"}, "rule_saved": true})
        );
        assert_eq!(*at_make.lock().unwrap(), Some(true));
        assert_eq!(fake.steps(), sent_after_saving());
        writes(&fake, 1);
        evidence(&fake, true, true);

        let saved = rules(&f).await;
        let [rule] = &saved[..] else {
            panic!("one rule: {saved:?}");
        };
        assert_eq!(rule.agent_id, AGENT);
        assert_eq!(
            Some(&rule.computer),
            ComputerId::from_connected_devices_self(MACHINE.into()).as_ref()
        );
        assert_eq!(rule.account.mail_account_id, "private-account-id");
        assert_eq!(rule.from, ["From@example.net"]);
        assert_eq!(rule.effect, Effect::Allow);
        assert_eq!(
            rule.recipients,
            RecipientScope::Exact {
                value: "zoe@example.com".into()
            }
        );
        // A restart finds the same rule.
        assert_eq!(disk.open().list(None).await.unwrap(), saved);
        let row = audited(&f).await;
        assert_eq!(row["rule_id"], rule.rule_id);
        assert_eq!(row["rule_source"], "card_answer");
        assert_eq!(row["review_id"], review);

        // The same call key repeats the reply and nothing else.
        assert_eq!(send(&f, TO_ZOE).await, reply);
        assert_eq!(rules(&f).await, saved);
        writes(&fake, 1);
        assert_eq!(f.service.methods(), [REQUEST, AWAIT]);
        assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);
    }
}

/// While the permissions shared between the computers pause, no rule lets an email go. The
/// person has just approved this one, so it goes by their answer.
#[tokio::test]
async fn the_email_goes_by_the_answer_while_no_rule_counts() {
    let fake = Fake::sole_owner();
    let f = rig_with(&fake);
    let phone =
        crate::fleet_permissions::tests::signed_mail::Phone::paired_with(&f.planes.management);
    phone.await.pause().await;
    assert_eq!(
        result_of(&reply_to_always(&f, TO_ZOE).await),
        json!({"result": {"status": "sent"}, "rule_saved": true})
    );
    writes(&fake, 1);
    let saved = rules(&f).await;
    assert_eq!(saved.len(), 1);
    let row = audited(&f).await;
    assert_eq!(row["rule_id"], saved[0].rule_id);
    assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);
    // The rule itself still waits for the pause to end.
    let scope = SendScope {
        agent_id: AGENT,
        mail_account_id: &saved[0].account.mail_account_id,
        sender: &saved[0].from[0],
        recipients: &["zoe@example.com".to_owned()],
    };
    let store = &f.planes.management.email_rules;
    let drain = &f.planes.management.agent_grants().revoke_drain;
    let here = || std::future::ready(Some(saved[0].computer.clone()));
    let cutoff = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let next = store.evaluate(scope, here, drain, cutoff).await.unwrap();
    assert!(matches!(next.path, Path::Review(_)));
}

#[tokio::test]
async fn a_plain_send_on_the_same_card_saves_nothing() {
    let fake = Fake::sole_owner();
    let f = rig_with(&fake);
    let asked = ask(&f, TO_ZOE).await;
    assert_eq!(asked.card["options"].as_array().unwrap().len(), 3);
    let record = requester_approve(&asked.card, "local-desktop.json");
    let (_writer, mut outgoing) = asked.answer(record);
    assert_eq!(
        result_of(&receive(&mut outgoing).await.1),
        json!({"result": {"status": "sent"}})
    );
    assert!(rules(&f).await.is_empty());
    assert_eq!(
        fake.steps()
            .iter()
            .filter(|s| **s == ReReadAccounts)
            .count(),
        1
    );
    let row = audited(&f).await;
    assert!(row.get("rule_id").is_none() && row.get("rule_source").is_none());
}

#[tokio::test]
async fn an_answer_without_the_check_or_the_offer_neither_saves_nor_sends() {
    for (offered, presence) in [
        (true, None),
        (true, Some(json!("not_offered"))),
        (true, Some(json!("Verified"))),
        (true, Some(json!(true))),
        (false, Some(json!("verified"))),
    ] {
        let fake = Fake::sole_owner();
        let f = rig_with(&fake);
        if !offered {
            f.service.report_features(Some(CingulateFeatures {
                transient_preview_once: true,
                ..Default::default()
            }));
        }
        let asked = ask(&f, TO_ZOE).await;
        let options = asked.card["options"].as_array().unwrap().len();
        assert_eq!(options, if offered { 3 } else { 2 });
        f.service.then(
            WITHDRAW,
            Reply::Result(json!({"elicitation_id": "el_1", "state": "answered"})),
        );
        let mut record = always(&asked.card, "phone.json");
        match &presence {
            Some(value) => record["presence"] = value.clone(),
            None => drop(record.as_object_mut().unwrap().remove("presence")),
        }
        let (_writer, mut outgoing) = asked.answer(record);
        assert_eq!(
            receive(&mut outgoing).await.1,
            json!({"outcome": "consent_unavailable", "retryable": true}),
            "{presence:?}"
        );
        assert_eq!(fake.steps(), [Accounts]);
        assert!(rules(&f).await.is_empty());
        assert!(audited(&f).await.get("rule_id").is_none());
    }
}

#[tokio::test]
async fn the_rule_covers_only_this_sender_recipient_and_agent() {
    let fake = Fake::sole_owner();
    let f = rig_with(&fake);
    assert_eq!(reply_to_always(&f, TO_ZOE).await["rule_saved"], true);
    // Without this capability a send that needs a card is refused.
    f.service.report_features(None);
    for (number, (from, to, covered)) in [
        ("From@example.net", json!(["zoe@example.com"]), true),
        ("From@example.net", json!(["zoe@EXAMPLE.com"]), true),
        ("From@example.net", json!(["ada@example.com"]), false),
        ("From@example.net", json!(["Zoe@example.com"]), false),
        (
            "From@example.net",
            json!(["zoe@example.com", "ada@example.com"]),
            false,
        ),
        (
            "private-mail-alias@example.net",
            json!(["zoe@example.com"]),
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let input = json!({"from": from, "to": to, "subject": "Next", "body": "Next"});
        let key = format!("next-{number}");
        let reply = wire_call(&f, command("send", &input.to_string(), "", Some(&key)))
            .await
            .1;
        if covered {
            let sent = json!({"result": {"status": "sent"}});
            assert_eq!(result_of(&reply), sent, "{from} to {to}");
        } else {
            let asked = json!({"outcome": "consent_unavailable", "retryable": true});
            assert_eq!(reply, asked, "{from} to {to}");
        }
    }
    assert_eq!(fake.steps().iter().filter(|s| **s == Send).count(), 3);
    assert_eq!(rules(&f).await.len(), 1);

    let management = &f.planes.management;
    for (agent_id, covered) in [(AGENT, true), ("another-fonso", false)] {
        let evaluation = management
            .email_rules
            .evaluate(
                SendScope {
                    agent_id,
                    mail_account_id: "private-account-id",
                    sender: "From@example.net",
                    recipients: &["zoe@example.com".into()],
                },
                || std::future::ready(ComputerId::from_connected_devices_self(MACHINE.into())),
                &management.agent_grants().revoke_drain,
                Instant::now() + HANG_GUARD,
            )
            .await
            .unwrap();
        assert_eq!(matches!(evaluation.path, Path::Covered(_)), covered);
    }
}

/// `permissions.list` as the Permissions pages get it.
async fn listed(f: &Fixture) -> Vec<Value> {
    use subc_protocol::{BindIdentity, Principal, RouteTarget};
    let facts = crate::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "permissions"),
        Some(Principal::Reserved {
            module_id: "cingulate".into(),
        }),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    f.planes.routes.insert(CHANNEL + 5, 1, facts);
    let request = json!({"method": "permissions.list", "params": {"agent_id": AGENT}});
    let (kind, reply) = exchange(f, raw(CHANNEL + 5, 9, request.to_string())).await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    let grants = reply["grants"].as_array().unwrap();
    grants
        .iter()
        .filter(|grant| grant.get("email_scope").is_some())
        .cloned()
        .collect()
}

#[tokio::test]
async fn the_rule_is_listed_and_withdrawn_like_one_from_the_permissions_page() {
    let f = rig_with(&Fake::sole_owner());
    assert_eq!(reply_to_always(&f, TO_ZOE).await["rule_saved"], true);
    let from_card = rules(&f).await.pop().unwrap();
    let exact = RecipientScope::parse("exact", Some("zoe@example.com")).unwrap();
    let from_page = add_for(&f, Effect::Allow, &exact).await;
    let mut rows = listed(&f).await;
    assert_eq!(rows.len(), 2);
    for row in &mut rows {
        let id = row["id"].take();
        assert!(id == from_card.rule_id.as_str() || id == from_page.as_str());
        row["granted_at_ms"] = json!(0);
        // The page's fixture writes the same address with capitals.
        let shown = row["email_scope"].to_string().replace("EXAMPLE", "example");
        row["email_scope"] = serde_json::from_str(&shown).unwrap();
    }
    assert_eq!(rows[0], rows[1]);

    let store = &f.planes.management.email_rules;
    assert!(store.revoke(&from_page).await.unwrap());
    let revoked = crate::grant_revokes::mail_test_feed::revoke(&f.planes, &from_card.rule_id).await;
    assert_eq!(revoked["outcome"], "revoked");
    assert!(listed(&f).await.is_empty());
    f.service.report_features(None);
    let again = wire_call(&f, command("send", TO_ZOE, "", Some("after")))
        .await
        .1;
    assert_eq!(again["outcome"], "consent_unavailable");
}

fn not_saved() -> Value {
    json!({"outcome": "rule_not_saved", "message": "Not sent. The rule couldn't be saved."})
}

/// Nothing was saved, made or sent.
pub(super) async fn assert_nothing_happened(f: &Fixture, fake: &Fake, outcome: &str) {
    assert_eq!(fake.steps(), [Accounts, ReReadAccounts]);
    evidence(fake, false, false);
    let row = audited(f).await;
    assert_eq!(row["outcome"], outcome);
    assert!(row.get("rule_id").is_none());
}

#[tokio::test]
async fn a_rule_that_cannot_be_saved_sends_nothing() {
    for damaged in ["floor", "pending", "rules"] {
        let disk = Disk::new();
        let mut fake = Fake::sole_owner();
        let path = match damaged {
            "floor" => disk.floor(),
            "pending" => disk.beside(".pending"),
            _ => disk.rules.clone(),
        };
        fake.hook = Some(Arc::new(move |step| {
            if step == ReReadAccounts {
                std::fs::write(&path, "damaged").unwrap();
            }
            None
        }));
        let mut f = rig_with(&fake);
        disk.install(&mut f);
        let reply = reply_to_always(&f, TO_ZOE).await;
        assert_eq!(reply, not_saved(), "{damaged}");
        assert_eq!(send(&f, TO_ZOE).await, reply);
        assert_nothing_happened(&f, &fake, "rule_not_saved").await;
        assert_eq!(f.planes.management.email_rules.open_review_count().await, 0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_save_that_may_have_worked_sends_nothing_and_says_that_it_is_not_certain() {
    let fake = Fake::sole_owner();
    let mut f = rig_with(&fake);
    let disk = Disk::new();
    disk.install(&mut f);
    let asked = ask(&f, TO_ZOE).await;
    crate::email_rules::fail_next_directory_sync(&disk.beside(".pending"));
    let record = always(&asked.card, "phone.json");
    let (_writer, mut outgoing) = asked.answer(record);
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(
        reply,
        json!({
            "outcome": "save_unconfirmed",
            "message": "Not sent. It isn't certain that the rule was saved. Check Permissions before trying again.",
        })
    );
    assert_eq!(send(&f, TO_ZOE).await, reply);
    assert_nothing_happened(&f, &fake, "save_unconfirmed").await;
    // The store's own recovery then drops the unconfirmed rule.
    assert!(disk.open().list(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn accounts_that_changed_while_the_card_was_open_save_and_send_nothing() {
    for (change, cause) in [
        (Change::AliasMoved, Some("email_scope_changed")),
        (Change::DisableAccount, Some("email_scope_changed")),
        (
            Change::AddressInDisabledAccount,
            Some("email_scope_changed"),
        ),
        (Change::NotRunning, Some("mail_not_running")),
        (Change::LostReply, Some("mail_failed")),
        (Change::Permission, Some("automation_permission_required")),
        (Change::Panic, None),
    ] {
        let fake = change_at_pass(ReReadAccounts, 1, change);
        let f = rig_with(&fake);
        let reply = reply_to_always(&f, TO_ZOE).await;
        let mut expected = not_saved();
        if let Some(cause) = cause {
            expected["cause"] = json!(cause);
        }
        if matches!(change, Change::Permission) {
            expected["message"] = json!(format!(
                "Not sent. The rule couldn't be saved. {}",
                crate::email_rules::AUTOMATION_PERMISSION_REMEDY
            ));
        }
        assert_eq!(reply, expected);
        assert!(rules(&f).await.is_empty());
        assert_nothing_happened(&f, &fake, "rule_not_saved").await;
    }

    // Without `from`, the sender is the only address there is.
    let mut fake = change_at_pass(ReReadAccounts, 1, Change::EnableSecondAccount);
    fake.only_address();
    let f = rig_with(&fake);
    let input = TO_ZOE.replace(r#""from":"From@example.net","#, "");
    let mut expected = not_saved();
    expected["cause"] = json!("sender_unresolved");
    assert_eq!(reply_to_always(&f, &input).await, expected);
    assert!(rules(&f).await.is_empty());
}

/// What a reply says about the text that is still among Mail's signatures.
fn text_left(fake: &Fake) -> String {
    let signatures = fake.signatures();
    let [left] = &signatures[..] else {
        panic!("one text must be left: {signatures:?}");
    };
    format!(
        "Its text may still be in Mail's list of signatures as “{left}”. Alfonso removes it as \
        soon as it can. Tell the person, who can also delete it in Mail's settings under \
        Signatures."
    )
}

#[tokio::test]
async fn a_send_that_fails_after_the_save_says_that_the_rule_stays() {
    let left = format!("{SAVED_NOT_SENT} {DRAFT_LEFT}");
    let nothing_made =
        format!("{SAVED_NOT_SENT} No draft was created and no email was sent in Apple Mail.");
    let uncertain = SAVED_UNCERTAIN.to_owned();
    for (step, pass, change, outcome, message) in [
        (Make, 1, Change::Build, "mail_failed", &nothing_made),
        (Make, 1, Change::LostReply, "mail_failed", &left),
        (Make, 1, Change::Panic, "mail_failed", &left),
        (SetSignature, 1, Change::Panic, "mail_failed", &left),
        (ReadBack, 1, Change::Content, "content_mismatch", &left),
        (
            ReReadAccounts,
            2,
            Change::AliasMoved,
            "sender_unresolved",
            &left,
        ),
        (SaveBeforeSend, 1, Change::TimedOut, "mail_failed", &left),
        (FinalReadBack, 1, Change::ExtraTo, "content_mismatch", &left),
        (FinalReadBack, 1, Change::Panic, "mail_failed", &left),
        (Send, 1, Change::Identity, "mail_identity_refused", &left),
        (Send, 1, Change::LostReply, "uncertain", &uncertain),
        (Send, 1, Change::Unconfirmed, "uncertain", &uncertain),
    ] {
        let fake = change_at_pass(step, pass, change);
        let mut f = rig_with(&fake);
        let disk = Disk::new();
        disk.install(&mut f);
        let reply = reply_to_always(&f, TO_ZOE).await;
        assert_eq!(reply["rule_saved"], true, "{step:?}: {reply}");
        let mut message = message.clone();
        if matches!((step, change), (SetSignature, Change::Panic)) {
            // The worker ended before it could delete the text.
            message = format!("{message} {}", text_left(&fake));
        }
        assert_eq!(reply["message"], message, "{step:?}: {reply}");
        let shown = match outcome {
            "uncertain" => &reply["result"]["status"],
            _ => &reply["outcome"],
        };
        assert_eq!(shown, outcome, "{step:?}: {reply}");
        assert_eq!(send(&f, TO_ZOE).await, reply);
        let saved = disk.open().list(None).await.unwrap();
        assert_eq!(saved.len(), 1, "{step:?}");
        let row = audited(&f).await;
        assert_eq!(row["outcome"], outcome);
        assert_eq!(row["rule_id"], saved[0].rule_id);
        fake.clear_signatures();
        writes(&fake, usize::from(outcome == "uncertain"));
    }
}

/// The rule's sentence replaces only what Mail's worker said about the email.
#[tokio::test]
async fn a_reply_after_the_save_still_says_that_the_text_may_be_left_in_mail() {
    let refused = format!("{SAVED_NOT_SENT} {DRAFT_LEFT}");
    for (step, change, before) in [
        // A send never asks for the id, so nothing else goes wrong here.
        (Id, Change::LostReply, "The email was sent."),
        (ReadBack, Change::Content, &refused),
        (Send, Change::LostReply, SAVED_UNCERTAIN),
    ] {
        let mut fake = Fake::sole_owner();
        fake.hook = Some(Arc::new(move |actual| match actual {
            DeleteSignature => Some(Change::LostReply),
            _ => (actual == step).then_some(change),
        }));
        let f = rig_with(&fake);
        let reply = reply_to_always(&f, TO_ZOE).await;
        assert_eq!(reply["rule_saved"], true, "{reply}");
        assert_eq!(reply["message"], format!("{before} {}", text_left(&fake)));
    }
}
