use super::{recordings::permissions_list, *};
use crate::{
    email_rules::matching::SendHandoff,
    mail_handoffs::{Signal, Token},
    test_support::mail_vectors,
};

impl Setup {
    /// Keep one Send outstanding, as if its Apple Event call never returned.
    fn outstanding_send(&self, rule: &email_rules::Rule, allows: &[&str]) -> Token {
        self.planes.management.email_rules.handoffs.register(
            AGENT,
            Signal::default(),
            Some(SendHandoff::for_test(rule, allows)),
        )
    }

    async fn revoke_rule(&self, id: &str) -> Value {
        self.planes
            .routes
            .insert(CHANNEL, EPOCH, reserved("cingulate"));
        let reply = self
            .call(crate::permissions::REVOKE, json!({"id":id}))
            .await;
        self.planes.routes.insert(CHANNEL, EPOCH, desktop());
        reply
    }
}

fn unconfirmed() -> Value {
    json!({
        "outcome":"save_unconfirmed",
        "message":"Access is off. Apple Mail may still finish an email or draft that was already handed to it."
    })
}

fn unconfirmed_rule_removal() -> Value {
    json!({
        "outcome":"save_unconfirmed",
        "message":"The rule is removed. Apple Mail may still finish an email or draft that was already handed to it."
    })
}

fn unconfirmed_rule() -> Value {
    json!({
        "outcome":"save_unconfirmed",
        "message":"The rule is saved. Apple Mail may still finish an email or draft that was already handed to it."
    })
}

fn exchange(method: &str, params: &Value, response: &Value) -> Value {
    json!({"request":{"method":method,"params":params},"response":response})
}

/// Make one settings call that waits for an outstanding Send, and end that Send
/// by timing out well before the wait would.
async fn call_until_timeout(f: &Setup, method: &str, params: Value, send: Token) -> Value {
    let (response, ()) = tokio::join!(f.call(method, params), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        send.timed_out();
    });
    response
}

async fn allow(f: &Setup) -> email_rules::Rule {
    let (writer, mut outgoing) = mpsc::channel(8);
    f.start(&writer, RULES_ADD, add("allow")).await;
    f.approve(confirmation(&mut outgoing).await);
    serde_json::from_value(reply(&mut outgoing).await["result"]["rules"][0].clone()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn settings_withdrawals_are_unconfirmed_while_a_mail_call_is_outstanding() {
    let mut samples = Vec::new();

    let f = Setup::new(Some(true), true);
    let rule = allow(&f).await;
    let outstanding = f.outstanding_send(&rule, &[&rule.rule_id]);
    let response = f.revoke_rule(&rule.rule_id).await;
    assert_eq!(response, unconfirmed_rule_removal());
    assert!(f.rows().await.is_empty(), "the withdrawal was not saved");
    // Asking again does not turn the outstanding call into a confirmation.
    assert_eq!(
        f.revoke_rule(&rule.rule_id).await,
        unconfirmed_rule_removal()
    );
    drop(outstanding);
    assert_eq!(
        f.revoke_rule(&rule.rule_id).await,
        json!({"outcome":"not_found"})
    );
    samples.push(exchange(
        crate::permissions::REVOKE,
        &json!({"id":"email_rule_00000000000000000000000000000001"}),
        &response,
    ));

    // A Block matches a Send whether or not an Allow covered it.
    for covered in [true, false] {
        let f = Setup::new(Some(true), true);
        let rule = allow(&f).await;
        let ids = [rule.rule_id.as_str()];
        let outstanding = f.outstanding_send(&rule, if covered { &ids } else { &[] });
        let response = f.call(RULES_ADD, add("block")).await;
        assert_eq!(response, unconfirmed_rule());
        assert_eq!(f.rows().await.len(), 2, "the Block was not saved");
        drop(outstanding);
        let saved = f.call(RULES_ADD, add("block")).await;
        assert_eq!(saved["result"]["rules"][0]["effect"], "block");
        if covered {
            samples.push(exchange(RULES_ADD, &add("block"), &response));
        }
    }

    // Replacing an Allow with a narrower one withdraws the old one.
    let f = Setup::new(Some(true), true);
    let rule = allow(&f).await;
    let _outstanding = f.outstanding_send(&rule, &[&rule.rule_id]);
    let mut narrower = add("allow");
    narrower["recipients"]["value"] = json!("other@example.net");
    narrower["replaces"] = json!(rule.rule_id);
    let (writer, mut outgoing) = mpsc::channel(8);
    f.start(&writer, RULES_ADD, narrower).await;
    f.approve(confirmation(&mut outgoing).await);
    assert_eq!(reply(&mut outgoing).await, unconfirmed_rule());
    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    assert_ne!(rows[0].rule_id, rule.rule_id);

    let params = json!({"agent_id":AGENT,"ability":crate::ability::MAIL_DRAFTS});
    let response = f.call(ability_access::REVOKE, params.clone()).await;
    assert_eq!(response, unconfirmed());
    samples.push(exchange(ability_access::REVOKE, &params, &response));

    mail_vectors::recording("withdrawals-unconfirmed.json", &json!(samples));
}

#[tokio::test(start_paused = true)]
async fn a_change_that_waited_on_a_timed_out_mail_call_is_unconfirmed_once() {
    let f = Setup::new(Some(true), true);
    let rule = allow(&f).await;
    let ids = [rule.rule_id.as_str()];
    let send = f.outstanding_send(&rule, &ids);
    f.planes
        .routes
        .insert(CHANNEL, EPOCH, reserved("cingulate"));
    let params = json!({"id":rule.rule_id});
    let removed = call_until_timeout(&f, crate::permissions::REVOKE, params, send).await;
    assert_eq!(removed, unconfirmed_rule_removal());
    let removed_again = f.revoke_rule(&rule.rule_id).await;
    assert_eq!(removed_again, json!({"outcome":"not_found"}));

    let send = f.outstanding_send(&rule, &[]);
    assert_eq!(
        call_until_timeout(&f, RULES_ADD, add("block"), send).await,
        unconfirmed_rule()
    );
    assert_eq!(
        f.call(RULES_ADD, add("block")).await["result"]["rules"][0]["effect"],
        "block"
    );

    let send = f.outstanding_send(&rule, &[]);
    let params = json!({"agent_id":AGENT,"ability":crate::ability::MAIL_DRAFTS});
    let waited = call_until_timeout(&f, ability_access::REVOKE, params.clone(), send).await;
    assert_eq!(waited, unconfirmed());
    let repeated = f.call(ability_access::REVOKE, params.clone()).await;
    assert_eq!(repeated, json!({"result":{"state":"none"}}));

    let rule_params = json!({"id":"email_rule_00000000000000000000000000000001"});
    mail_vectors::recording(
        "withdrawal-timed-out.json",
        &json!([
            exchange(crate::permissions::REVOKE, &rule_params, &removed),
            exchange(crate::permissions::REVOKE, &rule_params, &removed_again),
            exchange(ability_access::REVOKE, &params, &waited),
            exchange(ability_access::REVOKE, &params, &repeated),
        ]),
    );
}

#[tokio::test(start_paused = true)]
async fn a_removed_rule_stays_listed_until_the_sends_it_allowed_have_returned() {
    let f = Setup::new(Some(true), true);
    let rule = allow(&f).await;
    let params = json!({"agent_id":AGENT});
    let before = permissions_list(&f, &params).await;
    assert_eq!(before["grants"].as_array().unwrap().len(), 1);
    let ids = [rule.rule_id.as_str()];
    let sends = [
        f.outstanding_send(&rule, &ids),
        f.outstanding_send(&rule, &ids),
    ];
    assert_eq!(
        f.revoke_rule(&rule.rule_id).await,
        unconfirmed_rule_removal()
    );
    assert!(f.rows().await.is_empty(), "the rule can still allow a send");
    let during = permissions_list(&f, &params).await;
    assert_eq!(during.to_string(), before.to_string());
    let nobody = json!({"grants":[]});
    let other = permissions_list(&f, &json!({"agent_id":"another-fonso"})).await;
    assert_eq!(other, nobody);

    // The same rule saved again is a new one, listed beside the old one.
    let again = allow(&f).await;
    let listed = |list: &Value| -> std::collections::BTreeSet<String> {
        let rows = list["grants"].as_array().unwrap();
        rows.iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let both = [rule.rule_id.clone(), again.rule_id.clone()];
    assert_eq!(
        listed(&permissions_list(&f, &params).await),
        both.clone().into()
    );
    let [first, second] = sends;
    drop(first);
    assert_eq!(listed(&permissions_list(&f, &params).await), both.into());
    second.timed_out();
    let ended = permissions_list(&f, &params).await;
    assert_eq!(listed(&ended), [again.rule_id.clone()].into());
    assert_eq!(
        f.revoke_rule(&again.rule_id).await,
        json!({"outcome":"revoked"})
    );
    let after = permissions_list(&f, &params).await;
    assert_eq!(after, nobody);

    let mut during = during;
    let row = &mut during["grants"][0];
    row["id"] = json!("email_rule_00000000000000000000000000000001");
    row["granted_at_ms"] = json!(1_000_000);
    mail_vectors::recording(
        "rule-removal-list.json",
        &json!([
            exchange(crate::permissions::LIST, &params, &during),
            exchange(crate::permissions::LIST, &params, &after),
        ]),
    );
}

/// Approvals calls `permissions.revoke` and publishes the same revoke as an
/// event, and either can arrive first.
#[tokio::test(start_paused = true)]
async fn a_direct_revoke_and_its_feed_event_give_one_confirmation_once_the_call_has_ended() {
    use crate::grant_revokes::mail_test_feed::deliver;

    for direct_first in [true, false] {
        let f = Setup::new(Some(true), true);
        let rule = allow(&f).await;
        let id = rule.rule_id.as_str();
        let params = json!({"agent_id":AGENT});
        let before = permissions_list(&f, &params).await;
        let outstanding = f.outstanding_send(&rule, &[id]);

        if direct_first {
            assert_eq!(f.revoke_rule(id).await, unconfirmed_rule_removal());
            assert_eq!(permissions_list(&f, &params).await, before);
            // The event finds the rule gone, which confirms nothing.
            assert_eq!(deliver(&f.planes, id).await, None);
        } else {
            assert_eq!(deliver(&f.planes, id).await, None);
            assert_eq!(permissions_list(&f, &params).await, before);
        }
        assert_eq!(f.revoke_rule(id).await, unconfirmed_rule_removal());
        assert_eq!(permissions_list(&f, &params).await, before);

        // The event is delivered again and is waiting when the call ends.
        let ended = std::cell::Cell::new(false);
        let (confirmation, ()) = tokio::join!(
            async {
                let confirmation = deliver(&f.planes, id).await;
                assert!(ended.get(), "confirmed over an outstanding Send");
                confirmation.expect("the call has ended")
            },
            async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert_eq!(permissions_list(&f, &params).await, before);
                ended.set(true);
                drop(outstanding);
            }
        );
        assert_eq!(confirmation["outcome"], "revoked", "{direct_first}");
        assert_eq!(confirmation["revoke_id"], "mail-fixture-revoke");
        assert_eq!(confirmation["grant_id"], id);
        assert_eq!(permissions_list(&f, &params).await, json!({"grants":[]}));
        assert_eq!(f.revoke_rule(id).await, json!({"outcome":"not_found"}));
    }
}

#[tokio::test(start_paused = true)]
async fn a_replaced_allow_stays_listed_until_the_send_it_allowed_has_returned() {
    let f = Setup::new(Some(true), true);
    let rule = allow(&f).await;
    let outstanding = f.outstanding_send(&rule, &[&rule.rule_id]);
    let mut narrower = add("allow");
    narrower["recipients"]["value"] = json!("other@example.net");
    narrower["replaces"] = json!(rule.rule_id);
    let (writer, mut outgoing) = mpsc::channel(8);
    f.start(&writer, RULES_ADD, narrower).await;
    f.approve(confirmation(&mut outgoing).await);
    assert_eq!(reply(&mut outgoing).await, unconfirmed_rule());
    let stored = f.rows().await;
    assert_eq!(stored.len(), 1);

    let params = json!({"agent_id":AGENT});
    let during = permissions_list(&f, &params).await;
    let rows = during["grants"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for id in [&rule.rule_id, &stored[0].rule_id] {
        assert!(rows.iter().any(|row| row["id"] == **id), "{during}");
    }
    drop(outstanding);
    let after = permissions_list(&f, &params).await;
    let rows = after["grants"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], stored[0].rule_id);
}

#[tokio::test(start_paused = true)]
async fn the_ability_list_marks_an_unconfirmed_mail_withdrawal_until_the_call_returns() {
    let mut f = Setup::new(Some(true), true);
    // Mail is listed only on macOS. The recording is the same on every host.
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .platform = cerebellum_ability::Platform::MacOs;
    let rule = allow(&f).await;
    let outstanding = f.outstanding_send(&rule, &[&rule.rule_id]);
    let params = json!({"agent_id":AGENT,"ability":crate::ability::MAIL_DRAFTS});
    assert_eq!(f.call(ability_access::REVOKE, params).await, unconfirmed());
    let params = json!({"agent_id":AGENT});
    let mut during = f.call(ability_access::LIST, params.clone()).await;
    drop(outstanding);
    let mut after = f.call(ability_access::LIST, params.clone()).await;
    // The recording is about Mail. A build with the Photoshop key as well lists
    // that ability too.
    for reply in [&mut during, &mut after] {
        let abilities = reply["result"]["abilities"].as_array_mut().unwrap();
        abilities.retain(|row| row["ability"] != cerebellum_ability::package::PHOTOSHOP_EXPORT);
    }
    mail_vectors::recording(
        "withdrawal-list.json",
        &json!([
            exchange(ability_access::LIST, &params, &during),
            exchange(ability_access::LIST, &params, &after),
        ]),
    );
    assert!(during.to_string().contains(r#""withdrawal":"unconfirmed""#));
    assert!(!after.to_string().contains("withdrawal"));
}
