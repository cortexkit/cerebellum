use super::*;
use crate::authorization::{self, AuthorizationRequest, StandingCaller};
use crate::management::BrowserGrantChoice::{
    self, AllSitesThirtyMinutes, OriginAlways, SiteThirtyMinutes,
};
use crate::website_access::WebsiteAccessOffer::{self, Browse, Edit, Full};

const FIRST: &str = "https://first.example.org";
const SECOND: &str = "https://second.example.net";

struct Held;
impl crate::cingulate_client::live_call::CallHold for Held {
    fn held(&self) -> bool {
        true
    }
}

fn answer(id: &str, choice: BrowserGrantChoice, at: u64) -> Value {
    json!({"elicitation_id":id,"state":"answered","answered_choice_id":choice.option_id(),"answered_at_ms":at})
}

impl Fixture {
    fn live(&self) -> LiveCall {
        let facts = self.planes.routes.get(4, 1).unwrap();
        LiveCall::new(crate::permission_scope::card_stamp(&facts), Arc::new(Held))
            .unwrap()
            .with_authorizing_agent(Some("browser-tests".into()))
    }

    async fn question(
        &self,
        origins: &[&str],
        offer: WebsiteAccessOffer,
        choices: &[BrowserGrantChoice],
    ) -> Question {
        let facts = self.planes.routes.get(4, 1).unwrap();
        let (_, question) = self
            .planes
            .management
            .open_in_call_browser_grant(
                &facts.identity.conversation_key,
                origins.iter().map(|origin| (*origin).into()).collect(),
                vec![],
                Some(2),
                Some("browser-tests"),
            )
            .await
            .unwrap();
        let mut question = question.unwrap();
        question
            .bind_holder(Some(GrantHolder::Head {
                agent_id: "browser-tests".into(),
            }))
            .unwrap();
        question.freeze_browser_fixture(offer, choices.to_vec());
        question
    }

    async fn file(
        &self,
        id: &str,
        origins: &[&str],
        offer: WebsiteAccessOffer,
        choices: &[BrowserGrantChoice],
    ) {
        let question = self.question(origins, offer, choices).await;
        let live = self.live();
        let mut session = self.planes.consent.session(&live).await.unwrap();
        self.raised(id);
        let (actual, _) = raise(
            &self.planes.management,
            &self.planes.consent,
            &live,
            &mut session,
            CardKind::WebsiteAccessInAdvance,
            &question,
            true,
            false,
        )
        .await
        .unwrap_or_else(|ending| panic!("card {id} ({choices:?}) failed: {ending:?}"));
        assert_eq!(actual, id);
    }

    async fn feed(&self, records: Vec<Value>) {
        self.service.then(
            "consent.answers",
            Reply::Result(json!({"records":records,"cursor":3})),
        );
        self.service
            .then("consent.ack", Reply::Result(json!({"cursor":3})));
        self.call("test.drain", json!({})).await;
    }

    fn rows(&self) -> Vec<AgentGrant> {
        let store = self.planes.management.agent_grants();
        store.live_rows(None, store.now_ms()).unwrap()
    }
}

#[tokio::test]
async fn rollback_held_browse_uses_the_service_time_and_never_promotes_to_edit() {
    let fixture = Fixture::new(false);
    let question = fixture
        .question(&[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    let live = fixture.live();
    let mut session = fixture.planes.consent.session(&live).await.unwrap();
    fixture.service.then(
        "consent.request",
        Reply::Result(json!({"elicitation_id":"held"})),
    );
    let (id, completion) = raise(
        &fixture.planes.management,
        &fixture.planes.consent,
        &live,
        &mut session,
        CardKind::WebsiteAccessInCall,
        &question,
        false,
        false,
    )
    .await
    .unwrap();
    fixture.clock.advance_ms(29 * 60_000);
    fixture.service.then(
        "consent.await",
        Reply::Result(answer(&id, SiteThirtyMinutes, 101)),
    );
    let (_, settled) = park(
        &fixture.planes,
        &mut session,
        &id,
        completion,
        HANG_GUARD,
        std::future::pending(),
    )
    .await;
    assert_eq!(settled, BrowserGrantSettlement::Granted(SiteThirtyMinutes));
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].max_level, 2);
    assert_eq!(rows[0].granted_at_ms, 101);
    assert_eq!(rows[0].expires_at_ms, Some(1_800_101));
    authorization::with_standing_caller(Some(StandingCaller { holder: rows[0].holder.clone() }), async {
        let grants = fixture.planes.management.browser_grants();
        let grants = grants.lock().await;
        let read = grants.authorize_document(AuthorizationRequest::snapshot("conv", "read", "browser-tests"), FIRST, false).unwrap();
        assert!(grants.commit(&read).is_ok());
        use crate::classification::{classify_click, ElementClassificationInput, NodeIdentityInput, NonTypeClassificationInput, TargetKind};
        let target = classify_click(&NonTypeClassificationInput::new(1,
            ElementClassificationInput::new(NodeIdentityInput::new("target", "frame", 1), TargetKind::Input).input_type("text"), FIRST)).unwrap();
        let typing = AuthorizationRequest {
            conversation_key: "conv", action: authorization::Action::Type,
            requested_severity: authorization::Action::Type.floor(), invocation_id: "type",
            bind_identity: "browser-tests", signed_in_profile: "default", classification: Some(&target),
        };
        assert!(matches!(grants.authorize_document(typing, FIRST, false),
            Err(authorization::AuthorizationError::NoGrantForAction { required, .. }) if required.tier == 3));
    }).await;
    fixture.clock.advance_ms(60_001);
    assert!(fixture.rows().is_empty());
}

#[tokio::test]
async fn rollback_mixed_full_grants_only_the_frozen_public_edit_alternative() {
    let fixture = Fixture::new(false);
    fixture
        .file(
            "mixed",
            &[FIRST, SECOND],
            Full,
            &[SiteThirtyMinutes, AllSitesThirtyMinutes],
        )
        .await;
    fixture.clock.advance_ms(10);
    fixture
        .feed(vec![answer("mixed", AllSitesThirtyMinutes, 105)])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject, GrantSubject::AllSites);
    assert_eq!(rows[0].max_level, 3);
    assert!(rows[0].hazards.is_empty());
    assert_eq!(rows[0].expires_at_ms, Some(1_800_105));
}

#[tokio::test]
async fn rollback_rejects_a_frozen_offer_if_delivery_would_remove_a_grant_id() {
    let fixture = Fixture::new(false);
    let question = fixture
        .question(&[FIRST], Full, &[SiteThirtyMinutes, AllSitesThirtyMinutes])
        .await;
    fixture.service.report_features(None);
    let live = fixture.live();
    let mut session = fixture.planes.consent.session(&live).await.unwrap();
    let result = raise(
        &fixture.planes.management,
        &fixture.planes.consent,
        &live,
        &mut session,
        CardKind::WebsiteAccessInAdvance,
        &question,
        true,
        false,
    )
    .await;
    assert!(matches!(result, Err(Ending::DeliveryFailed)));
    assert!(fixture.service.methods().is_empty());
    assert_eq!(
        fixture
            .planes
            .management
            .browser_grant_pending_count()
            .await,
        0
    );
    assert!(fixture.rows().is_empty());
}

#[tokio::test]
async fn the_same_site_in_both_browsers_has_independent_answer_order() {
    use crate::cingulate_client::{desk::UserBrowserGrant, subject};
    use crate::permission_cards::website_subject::{encode, WebsiteGrantTerms};
    let fixture = Fixture::new(false);
    let live = fixture.live();
    let desk = &fixture.planes.consent;
    let store = fixture.planes.management.agent_grants();
    let intent = UserBrowserGrant {
        holder: GrantHolder::Head {
            agent_id: "browser-tests".into(),
        },
        origin: FIRST.into(),
        severity: Edit.severity(),
        hazards: Default::default(),
        first_insert_choices: Vec::new(),
    };
    let ids = vec![SiteThirtyMinutes.option_id().into()];
    let subject = encode(
        &subject::user_browser_site(FIRST),
        ids.clone(),
        WebsiteGrantTerms {
            severity: intent.severity,
            hazards: intent.hazards.clone(),
        },
        false,
    )
    .unwrap();
    let observed = desk
        .begin_website_raise(live.session(), &subject, &ids, &intent, store)
        .unwrap();
    let body = crate::user_browser::site_question_with_choices(
        FIRST,
        3,
        &intent.hazards,
        &[SiteThirtyMinutes],
        false,
    );
    let request = consent_request(
        CardKind::UserBrowserSite,
        &body,
        Duration::from_secs(60),
        None,
        None,
    )
    .unwrap();
    fixture.raised("chrome");
    let mut session = desk.session(&live).await.unwrap();
    let id = session.raise_detached(request, &subject).await.unwrap();
    observed
        .register(&desk.raised(&id).unwrap(), store)
        .unwrap();
    fixture
        .file("agent", &[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    fixture.clock.advance_ms(10);
    fixture
        .feed(vec![
            answer("chrome", SiteThirtyMinutes, 105),
            answer("agent", SiteThirtyMinutes, 104),
        ])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 2);
    for (target, id, tier, at) in [
        (BrowserTarget::UserBrowser, "chrome", 3, 105),
        (BrowserTarget::AgentProfile, "agent", 2, 104),
    ] {
        let row = rows
            .iter()
            .find(|row| row.browser_target == Some(target))
            .unwrap();
        assert_eq!(row.subject, GrantSubject::Origin(FIRST.into()));
        assert_eq!(row.card_ref.as_deref(), Some(id));
        assert_eq!(row.max_level, tier);
        assert_eq!(row.granted_at_ms, at);
    }
}

#[tokio::test]
async fn held_calls_join_asked_ahead_only_on_equal_frozen_terms() {
    let fixture = Fixture::new(false);
    fixture
        .file("ahead", &[FIRST, SECOND], Browse, &[SiteThirtyMinutes])
        .await;
    let question = fixture
        .question(&[SECOND, FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    let live = fixture.live();
    let mut session = fixture.planes.consent.session(&live).await.unwrap();
    let (id, _) = raise(
        &fixture.planes.management,
        &fixture.planes.consent,
        &live,
        &mut session,
        CardKind::WebsiteAccessInCall,
        &question,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(id, "ahead");
    assert_eq!(
        fixture.service.methods(),
        ["consent.request", "consent.detach"]
    );
    fixture
        .file("unlike", &[FIRST, SECOND], Edit, &[SiteThirtyMinutes])
        .await;
    assert_eq!(
        fixture
            .planes
            .management
            .browser_grant_pending_count()
            .await,
        2
    );
}

#[tokio::test]
async fn overlap_requires_a_complete_feed_in_answer_order() {
    for duplicate in [false, true] {
        let fixture = Fixture::new(false);
        fixture
            .file("first", &[FIRST], Browse, &[SiteThirtyMinutes])
            .await;
        fixture
            .file("second", &[FIRST, SECOND], Edit, &[SiteThirtyMinutes])
            .await;
        fixture.clock.advance_ms(10);
        let first = answer("first", SiteThirtyMinutes, 102);
        fixture.service.then(
            "consent.answers",
            Reply::Result(json!({"records":[first],"cursor":90,"continuation":90})),
        );
        fixture.service.then(
            "consent.answers",
            Reply::Result(
                json!({"records":[answer("second", SiteThirtyMinutes, 103)], "cursor":91,
            "continuation": if duplicate { Some(91) } else { None }}),
            ),
        );
        if duplicate {
            // A duplicate elsewhere in the walk invalidates both rows' proof,
            // not the isolated first insert from a different card id.
            let unrelated = json!({"elicitation_id":"untracked","state":"expired"});
            fixture.service.then(
                "consent.answers",
                Reply::Result(json!({"records":[unrelated, unrelated], "cursor":93})),
            );
        }
        fixture
            .service
            .then("consent.ack", Reply::Result(json!({"cursor":93})));
        fixture.call("test.drain", json!({})).await;
        let rows = fixture.rows();
        assert_eq!(rows.len(), if duplicate { 1 } else { 2 });
        assert_eq!(
            rows.iter()
                .find(|row| row.subject == GrantSubject::Origin(FIRST.into()))
                .unwrap()
                .max_level,
            if duplicate { 2 } else { 3 }
        );
    }
}

#[tokio::test]
async fn later_answer_then_revoke_does_not_restore_delayed_older_batch() {
    let fixture = Fixture::new(false);
    fixture
        .file("older", &[FIRST, SECOND], Full, &[SiteThirtyMinutes])
        .await;
    fixture
        .file("newer", &[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    fixture.clock.advance_ms(10);
    fixture
        .feed(vec![answer("newer", SiteThirtyMinutes, 104)])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    let store = fixture.planes.management.agent_grants();
    assert!(store.revoke(&rows[0].id, store.now_ms()).unwrap());
    let writes = fixture.writes();
    fixture
        .feed(vec![answer("older", SiteThirtyMinutes, 103)])
        .await;
    assert!(fixture.rows().is_empty());
    assert_eq!(fixture.writes(), writes);
}

#[tokio::test]
async fn a_request_after_revoke_can_observe_the_absence_and_exact_receipt() {
    let fixture = Fixture::new(false);
    fixture
        .file("older", &[FIRST, SECOND], Full, &[SiteThirtyMinutes])
        .await;
    fixture
        .file("newer", &[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    fixture.clock.advance_ms(10);
    fixture
        .feed(vec![answer("newer", SiteThirtyMinutes, 104)])
        .await;
    let store = fixture.planes.management.agent_grants();
    let rows = fixture.rows();
    assert!(store.revoke(&rows[0].id, store.now_ms()).unwrap());
    fixture
        .file("fresh", &[FIRST], Edit, &[SiteThirtyMinutes])
        .await;
    fixture.clock.advance_ms(10);
    fixture
        .feed(vec![answer("fresh", SiteThirtyMinutes, 113)])
        .await;
    fixture
        .feed(vec![answer("older", SiteThirtyMinutes, 103)])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].card_ref.as_deref(), Some("fresh"));
    assert_eq!(rows[0].max_level, 3);
}

#[tokio::test]
async fn always_deduplicates_two_eligible_hosts_of_one_domain() {
    let fixture = Fixture::new(false);
    fixture
        .file(
            "domain",
            &["https://a.example.org", "https://b.example.org"],
            Browse,
            &[OriginAlways],
        )
        .await;
    fixture.clock.advance_ms(5);
    fixture
        .feed(vec![answer("domain", OriginAlways, 104)])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject, GrantSubject::Domain("example.org".into()));
    assert_eq!(rows[0].expires_at_ms, None);
}

#[tokio::test]
async fn rollback_asked_ahead_has_no_grant_when_the_memory_record_is_lost() {
    for choice in [SiteThirtyMinutes, AllSitesThirtyMinutes] {
        let mut fixture = Fixture::new(false);
        let choices = [SiteThirtyMinutes, AllSitesThirtyMinutes];
        fixture.file("lost", &[FIRST], Browse, &choices).await;
        let store = Arc::new(
            AgentGrants::open(
                fixture.grant_storage.clone(),
                fixture.grant_storage.as_ref(),
                Some("machine-test".into()),
            )
            .with_clock(fixture.clock.clone())
            .with_test_website_clock(),
        );
        fixture.planes.management = Arc::new(
            ManagementPlane::new(Arc::new(crate::management::PlatformResolver::new()))
                .with_agent_grants(store),
        );
        fixture.planes = fixture.planes.clone().with_cingulate(
            Arc::new(fixture.service.clone()),
            Arc::new(FileRegistryStore::new(fixture.root.join("registry.json"))),
        );
        assert!(fixture.planes.consent.raised("lost").is_some());
        assert!(
            !fixture
                .planes
                .management
                .browser_grant_question_open("lost")
                .await
        );
        fixture.clock.advance_ms(5);
        let record = answer("lost", choice, 104);
        fixture
            .service
            .then("consent.get", Reply::Result(record.clone()));
        fixture.feed(vec![record]).await;
        assert!(fixture.rows().is_empty());
        fixture.file("fresh", &[FIRST], Browse, &choices).await;
        fixture.clock.advance_ms(2);
        fixture.feed(vec![answer("fresh", choice, 106)]).await;
        let [row] = fixture.rows().try_into().unwrap();
        assert_eq!(row.card_ref.as_deref(), Some("fresh"));
    }
}

#[tokio::test]
async fn legacy_batch_with_one_conflicting_row_inserts_neither_site() {
    let fixture = Fixture::new(false);
    fixture.raised("legacy");
    let opened = fixture
        .call(
            crate::management::OPEN_GRANT,
            json!({"origins":[FIRST,SECOND],"hazards":[]}),
        )
        .await;
    assert_eq!(opened["ask_id"], "legacy");
    let conflicting = fixture.grant(GrantSubject::Origin(SECOND.into()), None);
    let writes = fixture.writes();
    fixture
        .feed(vec![
            json!({"elicitation_id":"legacy","state":"answered","answered_choice_id":"allow_30m"}),
        ])
        .await;
    assert_eq!(fixture.rows(), [conflicting]);
    assert_eq!(fixture.writes(), writes);
}

#[tokio::test]
async fn removed_private_origin_shapes_only_the_choices_it_still_needs() {
    let fixture = Fixture::new(false);
    let private = "http://127.0.0.1:8080";
    let mut existing = fixture.grant(GrantSubject::Origin(private.into()), Some(500));
    let store = fixture.planes.management.agent_grants();
    existing.max_level = 3;
    store.seed_grant(existing, store.now_ms()).unwrap();
    fixture.raised("uncovered");
    let opened = fixture
        .call(
            crate::management::OPEN_GRANT,
            json!({"origins":[private,FIRST],"severity_tier":3,"hazards":[]}),
        )
        .await;
    assert_eq!(
        opened,
        crate::management::website_offer::website_pending_reply("uncovered")
    );
    let request = &fixture.service.calls()[0].1;
    assert_eq!(request["scope"], json!({"origins":[FIRST],"tier":3}));
    assert!(request["options"]
        .as_array()
        .unwrap()
        .iter()
        .any(|option| option["id"] == AllSitesThirtyMinutes.option_id()));
    fixture.clock.advance_ms(500);
    fixture
        .feed(vec![answer("uncovered", AllSitesThirtyMinutes, 599)])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject, GrantSubject::AllSites);
    assert_eq!(rows[0].max_level, 3);
    let demand = |origin: &str| crate::agent_grants::GrantDemand::Browser {
        target: BrowserTarget::AgentProfile,
        origin: origin.into(),
        severity: authorization::Severity::new(3, false, false),
        hazards: Default::default(),
    };
    assert!(store
        .authorize(&rows[0].holder, demand(FIRST))
        .unwrap()
        .is_live());
    assert!(store.authorize(&rows[0].holder, demand(private)).is_none());
}

#[tokio::test]
async fn always_on_a_trailing_dot_host_covers_the_page_that_asked() {
    for (origin, saved) in [
        (
            "https://shop.example.org.",
            GrantSubject::Origin("https://shop.example.org.".into()),
        ),
        (
            "https://shop.example.org",
            GrantSubject::Domain("example.org".into()),
        ),
    ] {
        let fixture = Fixture::new(false);
        fixture
            .file("always", &[origin], Browse, &[OriginAlways])
            .await;
        fixture.clock.advance_ms(5);
        fixture
            .feed(vec![answer("always", OriginAlways, 104)])
            .await;
        let rows = fixture.rows();
        assert_eq!(rows.len(), 1, "{origin}");
        assert_eq!(rows[0].subject, saved, "{origin}");
        assert_eq!(rows[0].expires_at_ms, None);
        authorization::with_standing_caller(
            Some(StandingCaller {
                holder: rows[0].holder.clone(),
            }),
            async {
                let grants = fixture.planes.management.browser_grants();
                let grants = grants.lock().await;
                // The page that produced the card is covered.
                let read = grants.authorize_document(
                    AuthorizationRequest::snapshot("conv", "read", "browser-tests"),
                    origin,
                    false,
                );
                assert!(read.is_ok(), "{origin}: {:?}", read.as_ref().err());
            },
        )
        .await;
    }
}
