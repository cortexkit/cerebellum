use super::*;
use crate::email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount, Store};
use cortexkit_test_support::ScratchDir;

#[tokio::test]
async fn rule_permissions_merge_and_revoke_without_needing_a_review_key() {
    let scratch = ScratchDir::new("cerebellum-permissions-email-rules");
    let path = scratch.join("journal").join("email-rules.json");
    let (mut planes, grants, _, _) = live_example(Example::Corpus);
    let mut management = management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(grants);
    management.abilities.email_rules = Arc::new(Store::isolated_disk(path.clone()));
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
    };
    let rows = planes
        .management
        .abilities
        .email_rules
        .add(add("agent-alf"), || true)
        .await
        .unwrap();
    planes
        .management
        .abilities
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
            "words":{
                "subject_label":{"code":"send_email"},
                "scope_label":{"code":"send_email_from_this_account"},
            },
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
        revoke_without_device_check(&planes, &row.rule_id, Some(row.created_at - 1))
            .await
            .unwrap(),
        (RevokeOutcome::Revoked, false)
    );
    let (_, reply) = call(&planes, aggregator(), REVOKE, json!({"id":row.rule_id})).await;
    assert_eq!(reply, json!({"outcome":"not_found"}));

    let never = "email_rule_00000000000000000000000000000000";
    assert_eq!(
        revoke_without_device_check(&planes, never, Some(row.created_at))
            .await
            .unwrap(),
        (RevokeOutcome::NotFound, false)
    );
    let (ty, reply) = call(&planes, aggregator(), REVOKE, json!({"id":never})).await;
    assert_eq!(ty, FrameType::Response);
    assert_eq!(reply, json!({"outcome":"not_found"}));

    // A missing initialized store makes both inventory and revoke unavailable.
    // The provider must not publish the remaining agent grants alone.
    std::fs::remove_file(path).unwrap();
    for (method, params) in [(LIST, json!({})), (REVOKE, json!({"id":row.rule_id}))] {
        let (ty, reply) = call(&planes, aggregator(), method, params).await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "permissions_unavailable");
        if method == REVOKE {
            let name = "permissions.revoke.email_rules_unavailable";
            crate::test_support::cause_samples::sample(name, ty, &reply);
        }
        assert!(reply.get("grants").is_none());
    }
}

#[tokio::test]
async fn block_rules_are_listed_as_standing_denials_and_allow_rules_carry_no_effect() {
    let (mut planes, grants, _, _) = live_example(Example::Corpus);
    let mut management = management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(grants);
    management.abilities.email_rules = Arc::default();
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
            .abilities
            .email_rules
            .add(
                Add {
                    agent_id: "agent-alf",
                    computer: &computer,
                    accounts: &reviewed,
                    recipients: &RecipientScope::Anyone {},
                    effect,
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
            "words":{
                "subject_label":{"code":"block_email"},
                "scope_label":{"code":"block_email_from_this_account"},
            },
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

/// Store one Block rule, send Approvals' direct `permissions.revoke` for it
/// with `opener` reporting Cingulate's capabilities, and return the reply and
/// the rules still stored.
async fn direct_block_revoke(
    opener: Arc<dyn crate::cingulate_client::route::CingulateOpener>,
) -> (Value, String, Vec<crate::email_rules::Rule>) {
    let (planes, id) = block_rule_with_catalog(opener).await;
    let (ty, reply) = call(&planes, aggregator(), REVOKE, json!({"id":id})).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    let stored = planes
        .management
        .abilities
        .email_rules
        .list(None)
        .await
        .unwrap();
    (reply, id, stored)
}

async fn block_rule_with_catalog(
    opener: Arc<dyn crate::cingulate_client::route::CingulateOpener>,
) -> (Planes, String) {
    let (mut planes, grants, _, _) = live_example(Example::Corpus);
    let mut management = management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(grants);
    management.abilities.email_rules = Arc::default();
    planes.management = Arc::new(management);
    planes.consent = Arc::new(crate::cingulate_client::desk::ConsentDesk::new(opener));
    let computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
    let reviewed = [ReviewedAccount {
        mail_account_id: "mail-1".into(),
        addresses: vec!["Personal@example.test".into()],
    }];
    let block = planes
        .management
        .abilities
        .email_rules
        .add(
            Add {
                agent_id: "agent-alf",
                computer: &computer,
                accounts: &reviewed,
                recipients: &RecipientScope::Anyone {},
                effect: Effect::Block,
            },
            || true,
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    (planes, block.rule_id)
}

fn scripted(
    features: Option<crate::cingulate_client::features::CingulateFeatures>,
) -> Arc<dyn crate::cingulate_client::route::CingulateOpener> {
    let service = crate::cingulate_client::ScriptedCingulate::new();
    service.report_features(features);
    Arc::new(service)
}

#[tokio::test]
async fn wrong_principal_and_non_email_revoke_do_not_read_approvals_features() {
    use crate::cingulate_client::features::CingulateFeatures;
    use crate::cingulate_client::live_call::LiveCall;
    use crate::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};

    struct NoCatalog;
    impl CingulateOpener for NoCatalog {
        fn open<'a>(
            &'a self,
            _: &'a LiveCall,
        ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
            panic!("a revoke does not open a consent route");
        }

        fn features(&self) -> BoxFuture<'_, Option<CingulateFeatures>> {
            panic!("no catalog lookup for this revoke");
        }
    }

    let (planes, id) = block_rule_with_catalog(Arc::new(NoCatalog)).await;
    let (ty, reply) = call(&planes, facts(Principal::Direct), REVOKE, json!({"id":id})).await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "permissions_operator_required");
    assert_eq!(
        planes
            .management
            .abilities
            .email_rules
            .list(None)
            .await
            .unwrap()[0]
            .rule_id,
        id
    );
    let (ty, reply) = call(&planes, aggregator(), REVOKE, json!({"id":"grt_02"})).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply, json!({"outcome":"revoked"}));
}

#[tokio::test]
async fn direct_block_revoke_removes_the_rule_when_approvals_promises_the_device_check() {
    let (reply, id, stored) = direct_block_revoke(scripted(Some(
        crate::cingulate_client::features::CingulateFeatures {
            deny_revoke_check: true,
            ..Default::default()
        },
    )))
    .await;
    assert_eq!(reply, json!({"outcome":"revoked"}));
    assert!(stored.iter().all(|rule| rule.rule_id != id), "{stored:?}");
}

#[tokio::test]
async fn direct_block_revoke_keeps_the_rule_when_approvals_does_not_promise_the_device_check() {
    // Every other capability is advertised; only the deny-revoke promise is
    // missing.
    let (reply, id, stored) = direct_block_revoke(scripted(Some(
        crate::cingulate_client::features::CingulateFeatures {
            option_group: true,
            single_use: true,
            no_expiry: true,
            secret_use_approval: true,
            card_picks: true,
            card_pick_layers: false,
            card_presence: true,
            transient_preview_once: true,
            option_presence: false,
            deny_revoke_check: false,
            answer_uptime: true,
            card_check_setting: false,
            permissions_sign: false,
            option_grant: false,
            own_cards: false,
            history_removals: None,
            history_given: None,
            card_words: false,
            withdraw_person_stopped: false,
        },
    )))
    .await;
    assert_eq!(reply, json!({"outcome":"check_required"}));
    assert_eq!(
        stored.iter().map(|rule| &rule.rule_id).collect::<Vec<_>>(),
        [&id]
    );
}

#[tokio::test]
async fn direct_block_revoke_keeps_the_rule_when_the_catalog_cannot_be_read() {
    let scratch = ScratchDir::new("cerebellum-permissions-deny-revoke-catalog");
    // The production opener, pointed at a connection file that doesn't
    // exist, so its catalog read fails; and a peer that reports nothing.
    let unreadable: [Arc<dyn crate::cingulate_client::route::CingulateOpener>; 2] = [
        Arc::new(crate::cingulate_client::route::DaemonCingulate::new(
            scratch.join("missing-connection.json"),
            "cerebellum".into(),
            None,
        )),
        scripted(None),
    ];
    for opener in unreadable {
        let (reply, id, stored) = direct_block_revoke(opener).await;
        assert_eq!(reply, json!({"outcome":"check_required"}));
        assert_eq!(
            stored.iter().map(|rule| &rule.rule_id).collect::<Vec<_>>(),
            [&id]
        );
    }
}
