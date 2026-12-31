use std::sync::Arc;

use crate::agent_grants::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
use crate::authorization::HazardClass;
#[cfg(test)]
use crate::authorization::MUTATE_DURABLE;
use crate::browser_standing_grants::ManualWallClock;
use crate::cingulate_client::card::GrantCardRequest;
use crate::cingulate_client::desk::{ConsentDesk, Ending, UserBrowserGrant};
use crate::cingulate_client::double::{Reply, ScriptedCingulate};
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::wire::Record;
#[cfg(test)]
use crate::management::ManagementPlane;
use crate::test_support::live_call::inbound_call;
use crate::website_grants::{BrowserGrantChoice, BrowserGrantSettlement, WebsiteAnswer, Websites};
#[cfg(test)]
use crate::{HealthState, JournalPersistence, Planes};
use serde_json::json;

/// Ask for a 30-minute site grant on `management`, answer it at once, and
/// settle the answer as the in-call wait does. Returns the card's id.
#[cfg(test)]
async fn answer_thirty_minutes(management: &ManagementPlane) -> String {
    let facts = crate::test_support::head_website_facts("conversation", "test-agent");
    let (live, _guard) = inbound_call(Some(&crate::computer_grants::tests::stamp("test-agent")));
    answer_profile(
        &management.websites,
        &facts,
        &live,
        "http://127.0.0.1:53967",
        vec![HazardClass::CredentialFormSubmit],
        None,
    )
    .await
}

/// A separate consent service answers a real card. The test can then count
/// just the requests made by the call it is exercising.
pub async fn approve_site(
    store: &Arc<AgentGrants>,
    holder: &GrantHolder,
    target: BrowserTarget,
    origin: &str,
    tier: u8,
) -> AgentGrant {
    approve_website(
        store,
        holder,
        target,
        GrantSubject::Origin(origin.into()),
        tier,
        None,
    )
    .await
}

pub async fn approve_website(
    store: &Arc<AgentGrants>,
    holder: &GrantHolder,
    target: BrowserTarget,
    subject: GrantSubject,
    tier: u8,
    replacing: Option<&ManualWallClock>,
) -> AgentGrant {
    use crate::permission_scope::{minting_holder, resolve_worker, WORKER_HOLDER};
    let (origin, choice) = match &subject {
        GrantSubject::Origin(site) => (site.as_str(), BrowserGrantChoice::SiteThirtyMinutes),
        GrantSubject::AllSites if target == BrowserTarget::UserBrowser => (
            "https://setup.example.org",
            BrowserGrantChoice::AllSitesThirtyMinutes,
        ),
        _ => panic!("a site or public-site approval is required"),
    };
    let agent = holder.agent_id();
    let stamp = match holder {
        GrantHolder::Head { .. } => crate::computer_grants::tests::stamp(agent),
        GrantHolder::Worker { scope_ref, .. } => {
            let mut stamp = crate::agent_data::test_fixture::worker_stamp();
            stamp.scope_ref.clone_from(scope_ref);
            stamp
        }
    };
    let facts = crate::test_support::head_website_facts("setup", agent).with_scope(Some(stamp));
    let worker = resolve_worker(&facts, async |_, _| {
        let mut description = crate::permission_scope_dispatch::test_support::live_head();
        description["scope"]["attributes"]["agent_id"] = json!(agent);
        Some(description)
    })
    .await
    .unwrap();
    let row = WORKER_HOLDER
        .scope(worker, async {
            assert_eq!(minting_holder(&facts).as_ref(), Some(holder));
            let (_, guard) = inbound_call(facts.scope.as_ref());
            let live = LiveCall::from_accepted(
                &facts,
                &guard,
                Arc::new(crate::computer_grants::AlwaysOpenRoute),
            )
            .unwrap();
            match target {
                BrowserTarget::AgentProfile => {
                    assert!(replacing.is_none());
                    let mut websites = Websites::isolated();
                    websites.use_agent_grants(store.clone());
                    let id =
                        answer_profile(&websites, &facts, &live, origin, vec![], Some(tier)).await;
                    store
                        .live_rows(Some(agent), store.now_ms())
                        .unwrap()
                        .into_iter()
                        .find(|row| row.card_ref.as_ref() == Some(&id))
                        .unwrap()
                }
                BrowserTarget::UserBrowser => ask_chrome(
                    store,
                    holder.clone(),
                    &live,
                    origin,
                    tier,
                    choice,
                    replacing,
                )
                .await
                .settle(cerebellum_permissions::cingulate_client::answer_time::THIRTY_MINUTES_MS),
            }
        })
        .await;
    assert_eq!(&row.holder, holder);
    assert_eq!(row.subject, subject);
    assert_eq!(row.browser_target, Some(target));
    assert_eq!(row.max_level, tier);
    assert!(row.expires_at_ms.is_some());
    row
}

/// Read the approval now. A replay test can let its lease age before settlement.
pub async fn accept_site<'a>(store: &'a AgentGrants, origin: &str) -> ChromeReceipt<'a> {
    let stamp = crate::computer_grants::tests::stamp("test-project");
    let (live, _guard) = inbound_call(Some(&stamp));
    ask_chrome(
        store,
        GrantHolder::Head {
            agent_id: "test-project".into(),
        },
        &live,
        origin,
        3,
        BrowserGrantChoice::SiteThirtyMinutes,
        None,
    )
    .await
}

pub struct ChromeReceipt<'a> {
    store: &'a AgentGrants,
    desk: ConsentDesk,
    card: crate::cingulate_client::desk::RaisedCard,
    record: Record,
    subject: GrantSubject,
}

impl ChromeReceipt<'_> {
    pub fn settle(self, expected_remaining_ms: u64) -> AgentGrant {
        let settlement = self.desk.settlement_lock(&self.card.session);
        let _guard = settlement.try_lock().unwrap();
        assert!(self
            .desk
            .settle_website(&self.card, &self.record, self.store, false)
            .unwrap());
        let row = self
            .store
            .live_rows(None, self.store.now_ms())
            .unwrap()
            .into_iter()
            .find(|row| {
                row.subject == self.subject
                    && row.card_ref.as_ref() == Some(&self.card.elicitation_id)
            })
            .unwrap();
        assert_eq!(
            row.expires_at_ms,
            Some(row.granted_at_ms + expected_remaining_ms)
        );
        row
    }
}

async fn ask_chrome<'a>(
    store: &'a AgentGrants,
    holder: GrantHolder,
    live: &LiveCall,
    origin: &str,
    tier: u8,
    choice: BrowserGrantChoice,
    replacing: Option<&ManualWallClock>,
) -> ChromeReceipt<'a> {
    use crate::permission_cards::website_subject::{encode, WebsiteGrantTerms};
    use crate::website_access::WebsiteAccessOffer;
    let offer = match tier {
        2 => WebsiteAccessOffer::Browse,
        3 => WebsiteAccessOffer::Edit,
        4 => WebsiteAccessOffer::Full,
        _ => panic!("no card offers this tier"),
    };
    let choices = if choice.all_sites() {
        vec![BrowserGrantChoice::SiteThirtyMinutes, choice]
    } else {
        vec![choice]
    };
    let intent = UserBrowserGrant {
        holder,
        origin: origin.into(),
        severity: offer.severity(),
        hazards: offer.hazards().iter().copied().collect(),
        first_insert_choices: Vec::new(),
    };
    let ids = choices
        .iter()
        .map(|item| item.option_id().to_string())
        .collect::<Vec<_>>();
    let subject = encode(
        &crate::cingulate_client::subject::user_browser_site(origin),
        ids.clone(),
        WebsiteGrantTerms {
            severity: intent.severity,
            hazards: intent.hazards.clone(),
        },
        false,
    )
    .unwrap();
    let body = cerebellum_chrome::for_tests::policy::requested_site_question(
        origin,
        tier,
        &intent.hazards,
        &choices,
    );
    let card = GrantCardRequest::user_browser_site(
        &body,
        cerebellum_chrome::for_tests::policy::CONSENT_DEADLINE,
        None,
        None,
    )
    .unwrap();
    let service = ScriptedCingulate::new().advertise_answer_uptime();
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = format!(
        "el_setup_{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    service.then(
        "consent.request",
        Reply::Result(json!({"elicitation_id":id})),
    );
    let desk = ConsentDesk::new(Arc::new(service.clone())).with_store_clock(store);
    let mut session = desk.session(live).await.unwrap();
    let observed = desk
        .begin_website_raise(live.session(), &subject, &ids, &intent, store)
        .unwrap();
    let raised = session
        .raise_with_grant_ids(card, &subject, &ids, store)
        .await
        .unwrap();
    assert_eq!(raised, id);
    let current = observed
        .register(&desk.raised(&id).unwrap(), store)
        .unwrap();
    if let Some(clock) = replacing {
        // The store must be able to order a replacement strictly after the
        // request that observed its predecessor. Two equal stamps prove nothing.
        let before = store.now_ms();
        clock.advance_ms(1);
        assert_eq!(store.now_ms(), before + 1);
    }
    service.then(
        crate::cingulate_client::wire::CONSENT_GET,
        Reply::Result(answer(store, &id, choice)),
    );
    let record = session.get(&id).await.unwrap();
    drop(session);
    ChromeReceipt {
        store,
        desk,
        card: current,
        record,
        subject: if choice.all_sites() {
            GrantSubject::AllSites
        } else {
            GrantSubject::Origin(origin.into())
        },
    }
}

fn answer(store: &AgentGrants, id: &str, choice: BrowserGrantChoice) -> serde_json::Value {
    json!({"elicitation_id":id,"state":"answered",
        "answered_choice_id":choice.option_id(),"answered_at_ms":store.now_ms(),
        "answered_uptime_ms":store.accepted_uptime_ms()})
}

async fn answer_profile(
    websites: &Websites,
    facts: &crate::AcceptedBindFacts,
    live: &LiveCall,
    origin: &str,
    hazards: Vec<HazardClass>,
    tier: Option<u8>,
) -> String {
    let (_, question) = websites
        .open_browser_grant_on(facts, vec![origin.into()], hazards, tier, true)
        .await
        .unwrap();
    let mut question = question.expect("a recordable store offers a site grant");
    question
        .pending
        .bind_for_website_approval(&mut question.body, facts)
        .unwrap();
    let service = ScriptedCingulate::new();
    service.then(
        "consent.request",
        Reply::Result(json!({"elicitation_id":question.ask_id})),
    );
    let desk = ConsentDesk::new(Arc::new(service));
    let store = websites.unified_agent_grants().unwrap();
    let subject = question.pending.subject();
    let card =
        GrantCardRequest::website_access_in_advance(&question.body, question.deadline, None, None)
            .unwrap();
    let mut session = desk.session(live).await.unwrap();
    let observed = websites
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
        .raise_grant(card, &subject, store, false)
        .await
        .unwrap();
    websites
        .register_agent_website(&question.pending, desk.raised(&id).unwrap(), observed)
        .unwrap();
    // Accepted on this computer now, by the clock the grant store reads.
    let record = Record::parse(answer(store, &id, BrowserGrantChoice::SiteThirtyMinutes))
        .unwrap()
        .received_at(store.arrival_uptime_ns());
    assert_eq!(
        websites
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
