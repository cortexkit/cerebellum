use std::sync::Arc;

use crate::agent_grants::{BrowserTarget, GrantHolder, GrantSubject};
use crate::authorization::{HazardClass, MUTATE_DURABLE};
use crate::cingulate_client::card::{consent_request, CardKind};
use crate::cingulate_client::desk::{ConsentDesk, Ending};
use crate::cingulate_client::double::{Reply, ScriptedCingulate};
use crate::cingulate_client::live_call::{CallHold, LiveCall};
use crate::cingulate_client::wire::Record;
use crate::management::{BrowserGrantChoice, BrowserGrantSettlement, WebsiteAnswer};
use crate::{JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use serde_json::json;

struct Held;
impl CallHold for Held {
    fn held(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn default_isolated_planes_record_agent_browser_answers_in_unified_store() {
    let standing = Arc::new(crate::browser_standing_grants::StandingBrowserGrants::open(
        Arc::new(crate::browser_standing_grants::InMemoryStandingGrantStorage::new()),
        Some("isolated-plane".into()),
    ));
    let planes = Planes::with_browser_config_journaling_and_standing_grants(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
        Some(standing),
    );
    let management = &planes.management;
    let (_, question) = management
        .open_browser_grant_at_tier(
            "conversation",
            vec!["http://127.0.0.1:53967".into()],
            vec![HazardClass::CredentialFormSubmit],
            None,
            true,
            Some("test-agent"),
        )
        .await
        .unwrap();
    let question = question.expect("a recordable store offers a site grant");
    let service = ScriptedCingulate::new();
    service.then(
        "consent.request",
        Reply::Result(json!({"elicitation_id":question.ask_id})),
    );
    let desk = ConsentDesk::new(Arc::new(service));
    let live = LiveCall::new(
        Some(&crate::computer_grants::tests::stamp("test-agent")),
        Arc::new(Held),
    )
    .unwrap();
    let subject = question.subject();
    let card = consent_request(
        CardKind::WebsiteAccessInAdvance,
        &question.body,
        question.deadline,
        None,
        None,
        None,
    )
    .unwrap();
    let mut session = desk.session(&live).await.unwrap();
    let observed = management
        .begin_agent_website(
            &desk,
            live.session(),
            &question,
            &subject,
            &session.delivered_grant_ids(&card),
        )
        .unwrap()
        .unwrap();
    let id = session.raise(card, &subject).await.unwrap();
    management
        .register_agent_website(&question, desk.raised(&id).unwrap(), observed)
        .unwrap();
    let record = Record::parse(json!({"elicitation_id":id,"state":"answered",
        "answered_choice_id":"allow_30m","answered_at_ms":management.agent_grants().now_ms()}))
    .unwrap();
    assert_eq!(
        management
            .settle_browser_grant_sync(
                &question.ask_id,
                Some(&Ending::Granted {
                    choice_id: "allow_30m".into(),
                }),
                Some(WebsiteAnswer {
                    desk: &desk,
                    record: &record
                }),
            )
            .unwrap(),
        BrowserGrantSettlement::Granted(BrowserGrantChoice::SiteThirtyMinutes)
    );
    let store = management.agent_grants();
    let rows = store.live_rows(None, store.now_ms()).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "isolated browser answers must use the production AgentGrants store, not legacy ActionGrant"
    );
    let row = &rows[0];
    assert_eq!(
        row.holder,
        GrantHolder::Head {
            agent_id: "test-agent".into()
        }
    );
    assert_eq!(
        row.subject,
        GrantSubject::Origin("http://127.0.0.1:53967".into())
    );
    assert_eq!(row.browser_target, Some(BrowserTarget::AgentProfile));
    assert_eq!(row.machine_uuid, "isolated-plane");
    assert_eq!(row.card_ref.as_deref(), Some(question.ask_id.as_str()));
    assert_eq!(row.expires_at_ms, Some(row.granted_at_ms + 1_800_000));
    assert_eq!(row.max_level, MUTATE_DURABLE);
    assert_eq!(row.hazards, vec![HazardClass::CredentialFormSubmit]);
    assert_eq!(management.browser_grant_count().await, 0);
}
