use super::*;
use crate::email_rules::{
    Add, ComputerId, DenialCheck, Effect, RecipientScope, ReviewedAccount, Store,
};
use cortexkit_test_support::ScratchDir;

#[tokio::test]
async fn rule_permissions_merge_and_revoke_without_needing_a_review_key() {
    let scratch = ScratchDir::new("cerebellum-permissions-email-rules");
    let path = scratch.join("journal").join("email-rules.json");
    let (mut planes, grants, _, _) = fixture(corpus_rows());
    let mut management = management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(grants);
    management.email_rules = Store::isolated_disk(path.clone());
    planes.management = Arc::new(management);

    let self_id = "0123456789abcdef0123456789abcdef";
    let computer = ComputerId::from_connected_devices_self(self_id.into()).unwrap();
    let reviewed = [ReviewedAccount {
        mail_account_id: "mail-1".into(),
        addresses: vec!["Personal@example.test".into(), "Alias@example.test".into()],
    }];
    let add = |agent_id| Add {
        agent_id,
        computer: &computer,
        accounts: &reviewed,
        recipients: &RecipientScope::Anyone {},
        effect: Effect::Allow,
        replaces: None,
    };
    let rows = planes
        .management
        .email_rules
        .add(add("agent-alf"), || true)
        .await
        .unwrap();
    planes
        .management
        .email_rules
        .add(add("agent-elsewhere"), || true)
        .await
        .unwrap();
    let row = &rows[0];
    let (ty, reply) = call(&planes, aggregator(), LIST, json!({"agent_id":"agent-alf"})).await;
    assert_eq!(ty, FrameType::Response);
    let grants = reply["grants"].as_array().unwrap();
    assert_eq!(grants.len(), corpus_rows().len() + 1);
    let served_rule = grants
        .iter()
        .find(|grant| grant["id"] == row.rule_id)
        .unwrap();
    assert_eq!(served_rule["email_scope"]["method"], "apple_mail");
    assert!(served_rule["email_scope"].get("connection_id").is_none());
    assert_eq!(
        grants.iter().find(|grant| grant["id"] == row.rule_id),
        Some(&json!({
            "id":row.rule_id,"agent_id":"agent-alf","holder":{"kind":"agent","agent_id":"agent-alf"},
            "module":"cerebellum","subject_label":"Send email","scope":"email_send",
            "scope_label":"Send email from this account","granted_at_ms":row.created_at,
            "email_scope":{
                "method":"apple_mail","computer":self_id,
                "account":{"mail_account_id":"mail-1","address":"Personal@example.test"},
                "from":["Personal@example.test","Alias@example.test"],"recipients":{"kind":"anyone"},
            },
        }))
    );
    assert!(grants
        .iter()
        .any(|grant| grant["id"] == "grt_01" && grant.get("email_scope").is_none()));
    assert_eq!(
        revoke(
            &planes,
            &row.rule_id,
            Some(row.created_at - 1),
            DenialCheck::Absent
        )
        .await
        .unwrap(),
        (RevokeOutcome::Revoked, false)
    );
    let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":row.rule_id})).await;
    assert_eq!(reply, json!({"outcome":"not_found"}));

    // A missing initialized store makes both inventory and revoke unavailable.
    // The provider must not publish the remaining agent grants alone.
    std::fs::remove_file(path).unwrap();
    for (method, params) in [(LIST, json!({})), (REVOKE, json!({"id":row.rule_id}))] {
        let (ty, reply) = call(&planes, aggregator(), method, params).await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "permissions_unavailable");
        assert!(reply.get("grants").is_none());
    }
}

#[tokio::test]
async fn block_rules_are_listed_as_standing_denials_and_allow_rules_carry_no_effect() {
    let (mut planes, grants, _, _) = fixture(corpus_rows());
    let mut management = management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(grants);
    management.email_rules = Store::default();
    planes.management = Arc::new(management);
    let computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
    let reviewed = [ReviewedAccount {
        mail_account_id: "mail-1".into(),
        addresses: vec!["Personal@example.test".into()],
    }];
    let mut ids = Vec::new();
    for effect in [Effect::Block, Effect::Allow] {
        let rule = planes
            .management
            .email_rules
            .add(
                Add {
                    agent_id: "agent-alf",
                    computer: &computer,
                    accounts: &reviewed,
                    recipients: &RecipientScope::Anyone {},
                    effect,
                    replaces: None,
                },
                || true,
            )
            .await
            .unwrap()
            .pop()
            .unwrap();
        ids.push(rule);
    }
    let (block, allow) = (&ids[0], &ids[1]);
    let (ty, reply) = call(&planes, aggregator(), LIST, json!({})).await;
    assert_eq!(ty, FrameType::Response);
    let row = |id: &str| {
        reply["grants"]
            .as_array()
            .unwrap()
            .iter()
            .find(|grant| grant["id"] == id)
            .unwrap()
            .clone()
    };
    // The standing-denial row of permissions/v1: `effect: "deny"` on the
    // agent holder, and never `group: "danger"`.
    assert_eq!(
        row(&block.rule_id),
        json!({
            "id":block.rule_id,"effect":"deny","agent_id":"agent-alf",
            "holder":{"kind":"agent","agent_id":"agent-alf"},
            "module":"cerebellum","subject_label":"Block email","scope":"email_send",
            "scope_label":"Block email from this account","granted_at_ms":block.created_at,
            "email_scope":{
                "method":"apple_mail","computer":"a".repeat(32),
                "account":{"mail_account_id":"mail-1","address":"Personal@example.test"},
                "from":["Personal@example.test"],"recipients":{"kind":"anyone"},
            },
        })
    );
    let allow_row = row(&allow.rule_id);
    assert_eq!(allow_row["scope_label"], "Send email from this account");
    assert!(allow_row.get("effect").is_none());
}
