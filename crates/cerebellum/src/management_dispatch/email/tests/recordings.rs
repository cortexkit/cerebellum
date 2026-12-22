use super::*;
use crate::test_support::mail_vectors::{self, ACCOUNT, MESSAGE, SCOPE};

fn exchange(method: &str, params: &Value, response: Value) -> Value {
    json!({"request":{"method":method,"params":params},"response":response})
}

pub(super) async fn permissions_list(f: &Setup, params: &Value) -> Value {
    f.planes
        .routes
        .insert(CHANNEL, EPOCH, reserved("cingulate"));
    let response = f.call("permissions.list", params.clone()).await;
    f.planes.routes.insert(CHANNEL, EPOCH, desktop());
    response
}

#[tokio::test]
async fn apple_mail_management_recordings_use_real_provider_rows() {
    let journal = cortexkit_test_support::ScratchDir::new("apple-mail-recording");
    let path = journal.join("email-rules.json");
    let mut f = Setup::new(Some(true), true);
    Arc::get_mut(&mut f.planes.management).unwrap().email_rules =
        crate::email_rules::Store::isolated_disk(path.clone());
    *f.accounts.lock().unwrap() = Ok(vec![
        account(
            "mail-1",
            true,
            &["Unselected@example.test", "Personal@example.test"],
        ),
        account("mail-2", true, &["Work@example.test", "not an address"]),
        account("mail-3", false, &["Disabled@example.test"]),
    ]);
    let agent = json!({"agent_id":AGENT});
    let list = f.call(SENDERS_LIST, agent.clone()).await;
    assert_eq!(list["result"]["accounts"].as_array().unwrap().len(), 3);

    let allow = json!({"agent_id":AGENT,"accounts":[
        {"mail_account_id":"mail-1","addresses":["Personal@example.test"]},
        {"mail_account_id":"mail-2","addresses":["Work@example.test"]}
    ],"recipients":{"kind":"exact","value":SCOPE},"effect":"allow"});
    let (writer, mut outgoing) = mpsc::channel(8);
    f.start(&writer, RULES_ADD, allow.clone()).await;
    let corr = confirmation(&mut outgoing).await;
    f.approve(corr);
    let mut saved = reply(&mut outgoing).await;
    let mut listed = permissions_list(&f, &agent).await;

    let disk = std::fs::read(path).unwrap();
    let audit = f.planes.browser.journal_export_for_test().await;
    // Positive controls: the reviewed scope was really persisted and served,
    // and the journal scan sees the confirmation audit rather than an empty file.
    assert!(std::str::from_utf8(&disk).unwrap().contains(SCOPE));
    assert!(saved.to_string().contains(SCOPE));
    assert!(listed.to_string().contains(SCOPE));
    assert!(audit.contains("operator.confirm"));
    mail_vectors::excludes("sender inventory", list.to_string().as_bytes(), &[SCOPE]);
    mail_vectors::excludes("management audit", audit.as_bytes(), &[SCOPE]);
    for (surface, bytes) in [
        ("email rules file", disk),
        ("management audit", audit.into_bytes()),
        ("sender inventory", serde_json::to_vec(&list).unwrap()),
        ("rule add reply", serde_json::to_vec(&saved).unwrap()),
        ("permissions reply", serde_json::to_vec(&listed).unwrap()),
    ] {
        mail_vectors::excludes(surface, &bytes, MESSAGE);
        mail_vectors::excludes(surface, &bytes, ACCOUNT);
    }

    let grants = listed["grants"].as_array_mut().unwrap();
    assert_eq!(grants.len(), 2);
    grants.sort_by_key(|row| row["email_scope"]["account"]["mail_account_id"].to_string());
    for (i, (rule, row)) in saved["result"]["rules"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(grants)
        .enumerate()
    {
        mail_vectors::assert_email_scope_matches_provider_shape(&row["email_scope"]);
        assert_eq!(row["id"], rule["rule_id"]);
        assert_eq!(row["granted_at_ms"], rule["created_at"]);
        assert_eq!(row["email_scope"]["computer"], SELF_ID);
        assert_eq!(row["email_scope"]["account"], rule["account"]);
        let id = rule["rule_id"]
            .as_str()
            .unwrap()
            .strip_prefix("email_rule_")
            .unwrap();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(rule["created_at"].as_u64().unwrap() > 0);
        // Preserve the link between replies while making random ids and wall
        // time reproducible. Everything else is the actual provider payload.
        rule["rule_id"] = json!(format!("email_rule_{:032x}", i + 1));
        rule["created_at"] = json!(1_000_000 + i);
        row["id"] = rule["rule_id"].clone();
        row["granted_at_ms"] = rule["created_at"].clone();
    }

    let mut refusals = Vec::new();
    for (code, outcome) in [
        ("operator_declined", "operator_confirmation_declined"),
        (
            "operator_presence_unavailable",
            "operator_confirmation_unavailable",
        ),
        (
            "unsupported_control_frame",
            "operator_confirmation_unavailable",
        ),
        (
            "operator_request_not_permitted",
            "operator_confirmation_unavailable",
        ),
        (
            "operator_summary_invalid",
            "operator_confirmation_unavailable",
        ),
    ] {
        f.start(&writer, RULES_ADD, allow.clone()).await;
        let corr = confirmation(&mut outgoing).await;
        f.answer(
            corr,
            FrameType::Error,
            json!({"code":code,"message":"refused"}),
        );
        let response = reply(&mut outgoing).await;
        assert_eq!(response["outcome"], outcome);
        refusals.push(
            json!({"confirmation_error":code,"exchange":exchange(RULES_ADD, &allow, response)}),
        );
    }
    assert_eq!(f.rows().await.len(), 2);
    let before = f.rows().await;
    let save_refusals = save_refusals(&f, &allow).await;
    assert_eq!(f.rows().await, before);
    mail_vectors::recording(
        "management.json",
        &json!({
            "email_senders.list":exchange(SENDERS_LIST, &agent, list),
            "email_rules.add":exchange(RULES_ADD, &allow, saved),
            "permissions.list":exchange("permissions.list", &agent, listed),
            "confirmation_refusals":refusals,
            "save_refusals":save_refusals,
        }),
    );
}

async fn save_refusals(f: &Setup, allow: &Value) -> Vec<Value> {
    let mut cases = Vec::new();
    let mut params = allow.clone();
    params["all_enabled"] = json!(true);
    cases.push((
        "unknown member",
        params,
        ability_access::invalid("/all_enabled", "unknown_field"),
    ));
    for (name, accounts) in [
        ("empty accounts", json!([])),
        (
            "empty addresses",
            json!([{"mail_account_id":"mail-1","addresses":[]}]),
        ),
        (
            "duplicate account ids",
            json!([allow["accounts"][0], allow["accounts"][0]]),
        ),
        (
            "duplicate address",
            json!([{"mail_account_id":"mail-1","addresses":["Personal@example.test","Personal@EXAMPLE.TEST"]}]),
        ),
    ] {
        let mut params = allow.clone();
        params["accounts"] = accounts;
        params["recipients"] = json!({"kind":"domain","value":"gmail.com"});
        cases.push((name, params, refusal("accounts_invalid")));
    }
    let mut params = allow.clone();
    params["recipients"] = json!({"kind":"domain","value":"gmail.com"});
    cases.push(("public domain", params, refusal("domain_public")));
    let mut results = Vec::new();
    let reads = f.reads.load(Ordering::SeqCst);
    for (name, params, expected) in cases {
        let response = f.call(RULES_ADD, params.clone()).await;
        assert_eq!(response, expected, "{name}");
        results.push(json!({"case":name,"exchange":exchange(RULES_ADD, &params, response)}));
    }
    assert_eq!(f.reads.load(Ordering::SeqCst), reads);

    let unchanged = f.accounts.lock().unwrap().clone();
    for (name, mail) in [
        (
            "account removed",
            vec![account("mail-2", true, &["Work@example.test"])],
        ),
        (
            "account disabled",
            vec![
                account("mail-1", false, &["Personal@example.test"]),
                account("mail-2", true, &["Work@example.test"]),
            ],
        ),
        (
            "address moved",
            vec![
                account("mail-1", true, &["Other@example.test"]),
                account(
                    "mail-2",
                    true,
                    &["Work@example.test", "Personal@example.test"],
                ),
            ],
        ),
        (
            "address shared",
            vec![
                account("mail-1", true, &["Personal@example.test"]),
                account(
                    "mail-2",
                    true,
                    &["Work@example.test", "Personal@EXAMPLE.TEST"],
                ),
            ],
        ),
    ] {
        *f.accounts.lock().unwrap() = Ok(mail.clone());
        let response = f.call(RULES_ADD, allow.clone()).await;
        assert_eq!(response["outcome"], "email_scope_changed", "{name}");
        *f.accounts.lock().unwrap() = unchanged.clone();
        let (writer, mut outgoing) = mpsc::channel(8);
        f.start(&writer, RULES_ADD, allow.clone()).await;
        let corr = confirmation(&mut outgoing).await;
        *f.accounts.lock().unwrap() = Ok(mail);
        f.approve(corr);
        assert_eq!(
            reply(&mut outgoing).await,
            response,
            "{name} during confirmation"
        );
        results.push(json!({"case":name,"before_and_during_confirmation":exchange(RULES_ADD, allow, response)}));
        *f.accounts.lock().unwrap() = unchanged.clone();
    }
    for outcome in ["mail_identity_refused", "mail_failed"] {
        *f.accounts.lock().unwrap() = Err(outcome);
        let response = f.call(RULES_ADD, allow.clone()).await;
        assert_eq!(response, refusal(outcome));
        let params = json!({"agent_id":AGENT});
        let list = f.call(SENDERS_LIST, params.clone()).await;
        assert_eq!(list, refusal(outcome));
        results.push(json!({"case":outcome,"add":exchange(RULES_ADD, allow, response),"list":exchange(SENDERS_LIST, &params, list)}));
    }
    let replacement = Setup::new(Some(true), true);
    let old = replacement.seed().await;
    let mut params = add("allow");
    params["replaces"] = old["rule_id"].clone();
    let (writer, mut outgoing) = mpsc::channel(8);
    replacement.start(&writer, RULES_ADD, params.clone()).await;
    let corr = unblock_confirmation(&mut outgoing).await;
    assert!(replacement
        .planes
        .management
        .email_rules
        .revoke(old["rule_id"].as_str().unwrap())
        .await
        .unwrap());
    replacement.approve(corr);
    let response = reply(&mut outgoing).await;
    assert_eq!(response, refusal("rule_unknown"));
    assert!(replacement.rows().await.is_empty());
    params["replaces"] = json!("email_rule_00000000000000000000000000000003");
    results.push(json!({"case":"replacement revoked during confirmation","exchange":exchange(RULES_ADD, &params, response)}));
    results
}
