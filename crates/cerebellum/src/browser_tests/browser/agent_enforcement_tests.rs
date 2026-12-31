use crate::agent_grants::{AgentGrants, BrowserTarget, GrantDemand, GrantHolder};
use crate::authorization::Severity;
use crate::RouteIdentity;
use cerebellum_browser::for_tests::{admit_current_browser_activity, perform_browser_activity};
use std::sync::Arc;

#[tokio::test]
async fn browser_effect_refuses_a_row_revoked_after_authorization() {
    let store = Arc::new(AgentGrants::in_memory(Some("machine".into())).with_test_website_clock());
    let holder = GrantHolder::Head {
        agent_id: "head".into(),
    };
    let row = crate::isolated_grants_tests::approve_site(
        &store,
        &holder,
        BrowserTarget::AgentProfile,
        "https://example.com",
        3,
    )
    .await;
    let used = store
        .authorize(
            &holder,
            GrantDemand::Browser {
                target: BrowserTarget::AgentProfile,
                origin: "https://example.com".into(),
                severity: Severity::new(3, false, false),
                hazards: Default::default(),
            },
        )
        .unwrap();
    let identity = RouteIdentity::from_accepted_bind(
        &subc_protocol::BindIdentity::new("test", "conversation"),
        &Some(subc_protocol::Principal::Direct),
        Some(&serde_json::json!({"agentProjectId": "test-project", "sessionKind": "primary"})),
    );
    crate::grant_enforcement::scope(crate::CancelHandle::pending(), async {
        crate::grant_enforcement::track(&used);
        assert!(store.revoke(&row.id, store.now_ms()).unwrap());
        let sent = std::cell::Cell::new(false);
        let result = admit_current_browser_activity(&identity).map(|admission| {
            perform_browser_activity(admission, || sent.set(true));
        });
        assert!(matches!(
            result,
            Err(cerebellum_computer::dispatch::MayNotAct::NotPermitted)
        ));
        assert!(!sent.get());
    })
    .await;
}
