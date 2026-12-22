use super::*;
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
    assert_eq!(response, unconfirmed());
    assert!(f.rows().await.is_empty(), "the withdrawal was not saved");
    // Asking again does not turn the outstanding call into a confirmation.
    assert_eq!(f.revoke_rule(&rule.rule_id).await, unconfirmed());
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
    assert_eq!(
        call_until_timeout(&f, crate::permissions::REVOKE, params, send).await,
        unconfirmed()
    );
    assert_eq!(
        f.revoke_rule(&rule.rule_id).await,
        json!({"outcome":"not_found"})
    );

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

    mail_vectors::recording(
        "withdrawal-timed-out.json",
        &json!([
            exchange(ability_access::REVOKE, &params, &waited),
            exchange(ability_access::REVOKE, &params, &repeated),
        ]),
    );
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
    let during = f.call(ability_access::LIST, params.clone()).await;
    drop(outstanding);
    let after = f.call(ability_access::LIST, params.clone()).await;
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
