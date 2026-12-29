use std::sync::Arc;

use crate::agent_grants::{BrowserTarget, GrantHolder, GrantSubject};
use crate::authorization::{HazardClass, MUTATE_DURABLE};
use crate::cingulate_client::card::GrantCardRequest;
use crate::cingulate_client::desk::{ConsentDesk, Ending};
use crate::cingulate_client::double::{Reply, ScriptedCingulate};
use crate::cingulate_client::live_call::{CallHold, LiveCall};
use crate::cingulate_client::wire::Record;
use crate::management::ManagementPlane;
use crate::website_grants::{BrowserGrantChoice, BrowserGrantSettlement, WebsiteAnswer};
use crate::{JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use serde_json::json;

struct Held;
impl CallHold for Held {
    fn held(&self) -> bool {
        true
    }
}

/// Ask for a 30-minute site grant on `management`, answer it at once, and
/// settle the answer as the in-call wait does. Returns the card's id.
async fn answer_thirty_minutes(management: &ManagementPlane) -> String {
    let facts = crate::test_support::head_website_facts("conversation", "test-agent");
    let (_, question) = management
        .websites
        .open_browser_grant_on(
            &facts,
            vec!["http://127.0.0.1:53967".into()],
            vec![HazardClass::CredentialFormSubmit],
            None,
            true,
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
    let live = LiveCall::with_hold_for_test(
        Some(&crate::computer_grants::tests::stamp("test-agent")),
        Arc::new(Held),
    )
    .unwrap();
    let subject = question.pending.subject();
    let card =
        GrantCardRequest::website_access_in_advance(&question.body, question.deadline, None, None)
            .unwrap();
    let mut session = desk.session(&live).await.unwrap();
    let observed = management
        .websites
        .begin_agent_website(
            &desk,
            live.session(),
            &question.pending,
            &subject,
            &session.delivered_grant_ids(&card),
        )
        .unwrap()
        .unwrap();
    let id = session
        .raise_grant(card, &subject, management.agent_grants(), false)
        .await
        .unwrap();
    management
        .websites
        .register_agent_website(&question.pending, desk.raised(&id).unwrap(), observed)
        .unwrap();
    // Accepted on this computer now, by the clock the grant store reads.
    let store = management.agent_grants();
    let record = Record::parse(json!({"elicitation_id":id,"state":"answered",
        "answered_choice_id":"allow_30m","answered_at_ms":store.now_ms(),
        "answered_uptime_ms":store.accepted_uptime_ms()}))
    .unwrap()
    .received_at(store.arrival_uptime_ns());
    assert_eq!(
        management
            .websites
            .settle_browser_grant_sync(
                &question.ask_id,
                Some(&Ending::Granted {
                    choice_id: "allow_30m".into(),
                }),
                Some(WebsiteAnswer {
                    desk: &desk,
                    record: &record,
                    store,
                }),
            )
            .unwrap(),
        BrowserGrantSettlement::Granted(BrowserGrantChoice::SiteThirtyMinutes)
    );
    question.ask_id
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
    let ask_id = answer_thirty_minutes(management).await;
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
    assert_eq!(row.card_ref.as_deref(), Some(ask_id.as_str()));
    // These planes read the real wall and boot clocks, whose readings are not
    // whole milliseconds apart. The exact 30-minute expiry of an ordinary
    // answer is pinned on synthetic clocks by
    // `an_answer_on_coherent_clocks_expires_exactly_thirty_minutes_later`.
    assert!(row.expires_at_ms.is_some());
    assert_eq!(row.max_level, MUTATE_DURABLE);
    assert_eq!(row.hazards, vec![HazardClass::CredentialFormSubmit]);
    assert_eq!(management.websites.browser_grant_count().await, 0);
}

/// The same answer and settlement as
/// `default_isolated_planes_record_agent_browser_answers_in_unified_store`,
/// on synthetic clocks: its row ends exactly 30 minutes after the answer.
#[tokio::test]
async fn an_answer_on_coherent_clocks_expires_exactly_thirty_minutes_later() {
    let clock = Arc::new(crate::browser_standing_grants::ManualWallClock::at(999));
    let store = Arc::new(
        crate::agent_grants::AgentGrants::in_memory(Some("isolated-plane".into()))
            .with_clock(clock)
            .with_test_website_clock(),
    );
    let management = ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ))
    .with_agent_grants(store.clone());
    let ask_id = answer_thirty_minutes(&management).await;
    let [row] = store.live_rows(None, 999).unwrap().try_into().unwrap();
    assert_eq!(row.card_ref.as_deref(), Some(ask_id.as_str()));
    assert_eq!(row.granted_at_ms, 999);
    assert_eq!(row.expires_at_ms, Some(999 + 1_800_000));
}
