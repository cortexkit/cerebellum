use super::ScriptedConsent;
use crate::agent_grants::AgentGrants;
use crate::cingulate_client::card::{CardKind, GrantCardRequest};
use crate::cingulate_client::desk::{
    CardLifecycle, ConsentDesk, ExecutionReport, RaisedCard, RegistryStore,
};
use crate::cingulate_client::wire::{Execution, CONSENT_REQUEST};
use crate::test_support::live_call::inbound_call;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn reused_process_id_does_not_retry_a_previous_fixtures_report_before_raising() {
    let scratch = ScriptedConsent::new();
    let stale = ScriptedConsent::in_temp_dir(scratch.dir(), &AtomicU64::new(1));
    let stamp = crate::computer_grants::tests::stamp("test-project");
    let (live, _guard) = inbound_call(Some(&stamp));
    let old_card = RaisedCard {
        elicitation_id: "old-card".into(),
        session: live.session().clone(),
        kind: CardKind::WebsiteAccessInAdvance,
        subject: "https://old.example".into(),
        grant_ids: vec!["allow_30m".into()],
        decline_id: "deny".into(),
        next_steps: Default::default(),
        applied: true,
        lifecycle: CardLifecycle {
            answered: true,
            report_attempted: true,
            final_report: Some(ExecutionReport {
                execution: Execution::Executed,
                reason: None,
            }),
            ..Default::default()
        },
    };
    stale.store().save(std::slice::from_ref(&old_card)).unwrap();

    // A later libtest process can get the same PID and start its counter over
    // while the first process's registry still exists in the temp directory.
    let fresh = ScriptedConsent::in_temp_dir(scratch.dir(), &AtomicU64::new(1));
    fresh.raises("new-card");
    let desk =
        ConsentDesk::with_store(Arc::new(Arc::clone(&fresh.script)), Arc::new(fresh.store()));
    let mut session = desk.session(&live).await.unwrap();
    let body = crate::website_grants::website_offer::requested_question(
        &["https://new.example".to_owned()],
        &Default::default(),
        crate::authorization::Severity::new(1, false, false),
        crate::consent_card::Urgency::Normal,
        &[crate::website_grants::BrowserGrantChoice::SiteThirtyMinutes],
    );
    let request =
        GrantCardRequest::website_access_in_advance(&body, Duration::from_secs(60), None, None)
            .unwrap();
    let grants = AgentGrants::in_memory(Some("machine-test".into()));
    assert_eq!(
        session
            .raise_grant(request, "https://new.example", &grants, false)
            .await
            .unwrap(),
        "new-card"
    );
    assert_eq!(fresh.methods(), [CONSENT_REQUEST]);
    assert_eq!(stale.store().load().unwrap(), [old_card]);
}

#[test]
fn dropping_the_script_handle_keeps_the_directory_until_the_last_store_drops() {
    let consent = ScriptedConsent::new();
    let dir = consent.dir().to_owned();
    let store = consent.store();

    drop(consent);
    assert!(
        dir.is_dir(),
        "a live store still owns the scratch directory"
    );
    drop(store);
    assert!(
        !dir.exists(),
        "dropping the last store cleans up the directory"
    );
}
