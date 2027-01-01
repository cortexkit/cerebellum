use super::*;
use crate::authorization::{self, AuthorizationRequest, HazardClass, StandingCaller};
use crate::cingulate_client::desk::{
    AppliedWebsite, ConsentDesk, RegistryStore, WebsiteEffect, WebsiteScope,
};
use crate::website_access::WebsiteAccessOffer::{self, Browse, Edit, Full};
use crate::website_grants::BrowserGrantChoice::{
    self, AllSitesAlways, AllSitesThirtyMinutes, OriginAlways, SiteThirtyMinutes,
};

const FIRST: &str = "https://first.example.org";
const SECOND: &str = "https://second.example.net";
const STARTED: u64 = 101;
const SETTLED: u64 = 102;
const EXPIRES: u64 = STARTED + crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;

fn answer(id: &str, choice: BrowserGrantChoice, at: u64) -> Value {
    json!({"elicitation_id":id,"state":"answered","answered_choice_id":choice.option_id(),"answered_at_ms":at})
}

impl Fixture {
    /// An answer stamped `at` on the wall clock that this computer accepted
    /// at the matching suspend-inclusive reading.
    fn answer(&self, id: &str, choice: BrowserGrantChoice, at: u64) -> Value {
        let mut record = answer(id, choice, at);
        record["answered_uptime_ms"] = json!(self.accepted_at_ms(at));
        record
    }

    async fn question(
        &self,
        origins: &[&str],
        offer: WebsiteAccessOffer,
        choices: &[BrowserGrantChoice],
        timing: WebsiteTiming,
    ) -> Question {
        use crate::website_access::WebsiteAccessMode;

        // Ask to browse at tier 2, then use the setting to offer full site
        // access. A sign-in request would hide the public-sites alternative.
        let mut settings = self.planes.approval_settings();
        settings.website_access = match offer {
            Browse | Edit => WebsiteAccessMode::ByLevel,
            Full => WebsiteAccessMode::FullSite,
        };
        let tier = if offer == Edit { 3 } else { 2 };
        let facts = self.planes.routes.get(4, 1).unwrap();
        let (_, question) = self
            .planes
            .management
            .websites
            .open_in_call_browser_grant(
                &facts,
                origins.iter().map(|origin| (*origin).into()).collect(),
                vec![],
                Some(tier),
            )
            .await
            .unwrap();
        let mut question = Question::from(question.unwrap());
        question.bind_for_website_approval(&facts).unwrap();
        let live = self.live();
        let session = self.planes.consent.session(&live).await.unwrap();
        self.planes
            .management
            .freeze_browser_offer(&mut question, &session, timing, settings, None)
            .unwrap();
        let card = timing
            .build(&question.body, question.deadline, None)
            .unwrap();
        let delivered = session.delivered_grant_ids(&card);
        for choice in choices {
            assert!(
                delivered.iter().any(|id| id == choice.option_id()),
                "{choice:?} not in {delivered:?}"
            );
        }
        question
    }

    async fn file(
        &self,
        id: &str,
        origins: &[&str],
        offer: WebsiteAccessOffer,
        choices: &[BrowserGrantChoice],
    ) {
        let question = self
            .question(origins, offer, choices, WebsiteTiming::InAdvance)
            .await;
        let live = self.live();
        let mut session = self.planes.consent.session(&live).await.unwrap();
        self.raised(id);
        let (actual, _) = raise(
            &self.planes.management,
            &self.planes.consent,
            &live,
            &mut session,
            WebsiteTiming::InAdvance,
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

    pub(super) fn registry_path(&self) -> std::path::PathBuf {
        self.root.join("registry.json")
    }

    /// The effect as the live desk, the saved bytes and a re-opened desk
    /// each read it. All three must agree.
    pub(super) fn effect(&self, id: &str) -> Option<WebsiteEffect> {
        let live = self
            .planes
            .consent
            .raised(id)
            .unwrap()
            .lifecycle
            .website_effect;
        let saved = FileRegistryStore::new(self.registry_path())
            .load()
            .unwrap()
            .into_iter()
            .find(|card| card.elicitation_id == id)
            .unwrap()
            .lifecycle
            .website_effect;
        let reopened = ConsentDesk::with_store(
            Arc::new(ScriptedCingulate::new()),
            Arc::new(FileRegistryStore::new(self.registry_path())),
        )
        .raised(id)
        .unwrap()
        .lifecycle
        .website_effect;
        assert_eq!(saved, live, "saved bytes differ from the live desk");
        assert_eq!(
            reopened, live,
            "a re-opened desk differs from the live desk"
        );
        live
    }

    /// Raise an in-call card and answer it while the call still holds it.
    /// `between` runs after the card is filed and before the answer is read.
    async fn in_call(
        &self,
        choice: BrowserGrantChoice,
        between: impl FnOnce(),
    ) -> (InCall, BrowserGrantSettlement) {
        let question = self
            .question(&[FIRST], Browse, &[choice], WebsiteTiming::InCall)
            .await;
        let live = self.live();
        let mut session = self.planes.consent.session(&live).await.unwrap();
        self.service.then(
            "consent.request",
            Reply::Result(json!({"elicitation_id":"held"})),
        );
        let (id, completion) = raise(
            &self.planes.management,
            &self.planes.consent,
            &live,
            &mut session,
            WebsiteTiming::InCall,
            &question,
            false,
            false,
        )
        .await
        .unwrap();
        assert_eq!(id, "held");
        between();
        self.advance_ms(2);
        self.service.then(
            "consent.await",
            Reply::Result(self.answer(&id, choice, STARTED)),
        );
        park(
            &self.planes,
            &mut session,
            &id,
            completion,
            HANG_GUARD,
            std::future::pending(),
        )
        .await
    }
}

fn applied(
    scopes: Vec<WebsiteScope>,
    ceiling: u8,
    hazards: &[HazardClass],
    expires: Option<u64>,
) -> AppliedWebsite {
    AppliedWebsite {
        target: BrowserTarget::AgentProfile,
        scopes,
        ceiling,
        hazards: hazards.iter().copied().collect(),
        started_at_ms: if expires.is_some() { SETTLED } else { STARTED },
        expires_no_later_than_ms: expires,
    }
}

#[tokio::test]
async fn a_drained_answer_records_exactly_the_rows_the_store_accepted() {
    const PORT: &str = "https://first.example.org:8443";
    let origin = |site: &str| WebsiteScope::Origin(site.into());
    let cases: [(&[&str], _, _, AppliedWebsite); 6] = [
        (
            &[FIRST, SECOND],
            Browse,
            SiteThirtyMinutes,
            applied(vec![origin(FIRST), origin(SECOND)], 2, &[], Some(EXPIRES)),
        ),
        (
            &[PORT],
            Browse,
            OriginAlways,
            applied(vec![origin(PORT)], 2, &[], None),
        ),
        (
            &[FIRST],
            Full,
            SiteThirtyMinutes,
            applied(vec![origin(FIRST)], 4, &HazardClass::ALL, Some(EXPIRES)),
        ),
        (
            &[FIRST],
            Full,
            AllSitesThirtyMinutes,
            applied(vec![WebsiteScope::AllPublicSites], 3, &[], Some(EXPIRES)),
        ),
        (
            &[FIRST],
            Full,
            AllSitesAlways,
            applied(vec![WebsiteScope::AllPublicSites], 3, &[], None),
        ),
        (
            &[FIRST],
            Browse,
            OriginAlways,
            applied(
                vec![WebsiteScope::Domain("example.org".into())],
                2,
                &[],
                None,
            ),
        ),
    ];
    for (origins, offer, choice, mut expected) in cases {
        let fixture = Fixture::new(false);
        let choices = if choice.all_sites() {
            vec![SiteThirtyMinutes, choice]
        } else {
            vec![choice]
        };
        fixture.file("ahead", origins, offer, &choices).await;
        assert_eq!(
            fixture.effect("ahead"),
            None,
            "a pending card has no effect"
        );
        fixture.advance_ms(2);
        fixture
            .feed(vec![fixture.answer("ahead", choice, STARTED)])
            .await;
        let rows = fixture.rows();
        assert_eq!(rows.len(), expected.scopes.len(), "{choice:?}");
        for row in &rows {
            assert_eq!(row.max_level, expected.ceiling);
            assert_eq!(row.granted_at_ms, expected.started_at_ms);
            assert_eq!(row.expires_at_ms, expected.expires_no_later_than_ms);
        }
        let Some(WebsiteEffect::Applied(mut got)) = fixture.effect("ahead") else {
            panic!("{choice:?}: no applied effect");
        };
        got.scopes.sort_by_key(|scope| format!("{scope:?}"));
        expected.scopes.sort_by_key(|scope| format!("{scope:?}"));
        assert_eq!(got, expected, "{choice:?}");
        assert_eq!(fixture.writes(), 1);
    }
}

#[tokio::test]
async fn the_saved_effect_names_only_the_installed_scope_and_terms() {
    let fixture = Fixture::new(false);
    fixture
        .file("ahead", &[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    fixture.advance_ms(2);
    fixture
        .feed(vec![fixture.answer("ahead", SiteThirtyMinutes, STARTED)])
        .await;
    let raw: Value =
        serde_json::from_slice(&std::fs::read(fixture.registry_path()).unwrap()).unwrap();
    let card = raw["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["elicitation_id"] == "ahead")
        .unwrap();
    assert_eq!(
        card["lifecycle"]["website_effect"],
        json!({"outcome":"applied","target":"agent_profile",
            "scopes":[{"kind":"origin","value":FIRST}],
            "ceiling":2,"hazards":[],"started_at_ms":SETTLED,
            "expires_no_later_than_ms":EXPIRES})
    );
}

#[tokio::test]
async fn a_settled_answer_that_installed_nothing_records_not_applied() {
    for case in [
        "declined",
        "expired",
        "store_refused",
        "expired_during_save",
    ] {
        let fixture = Fixture::new(false);
        fixture
            .file("ahead", &[FIRST], Browse, &[SiteThirtyMinutes])
            .await;
        fixture.advance_ms(2);
        let mut record = fixture.answer("ahead", SiteThirtyMinutes, STARTED);
        match case {
            "declined" => {
                record["answered_choice_id"] =
                    json!(fixture.planes.consent.raised("ahead").unwrap().decline_id);
            }
            "expired" => fixture.advance_ms(31 * 60_000),
            "store_refused" => fixture
                .grant_storage
                .refuse
                .store(true, std::sync::atomic::Ordering::SeqCst),
            _ => {
                // One millisecond is left when the grant write begins.
                let now = fixture.planes.management.agent_grants().now_ms();
                fixture.advance_ms(EXPIRES - 1 - now);
                *fixture.grant_storage.advance_on_save.lock().unwrap() =
                    Some(fixture.clock.clone());
                *fixture.grant_storage.suspend_on_save.lock().unwrap() =
                    Some(fixture.uptime.clone());
            }
        }
        fixture.feed(vec![record.clone()]).await;
        if case == "expired_during_save" {
            assert_eq!(fixture.writes(), 1, "the rows were written");
            assert_eq!(fixture.planes.management.agent_grants().now_ms(), EXPIRES);
        }
        assert!(fixture.rows().is_empty(), "{case}");
        assert_eq!(
            fixture.effect("ahead"),
            Some(WebsiteEffect::NotApplied),
            "{case}"
        );
        assert!(fixture.planes.consent.raised("ahead").unwrap().applied);
        let writes = fixture.writes();
        fixture.feed(vec![record]).await;
        assert_eq!(fixture.writes(), writes, "{case}: replay wrote a grant");
        assert!(fixture.rows().is_empty(), "{case}");
        assert_eq!(fixture.effect("ahead"), Some(WebsiteEffect::NotApplied));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_in_call_answer_write_failure_uses_the_pending_recovery_remedy_only_while_fenced() {
    use crate::agent_grants::{
        clear_grant_write_faults, fail_grant_write_at, FaultPoint, PENDING_GRANT_RECOVERY_REMEDY,
    };
    const OPEN_AND_RETRY: &str =
        "call open_grant with the arguments in detail.grant_request, then retry";

    for fenced in [false, true] {
        clear_grant_write_faults();
        let fixture = Fixture::new(false);
        let (ended, settled) = fixture
            .in_call(SiteThirtyMinutes, || {
                if fenced {
                    let store = fixture.planes.management.agent_grants();
                    let now = store.now_ms();
                    fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
                    assert!(store
                        .upsert(
                            AgentGrant {
                                id: String::new(),
                                holder: GrantHolder::Head {
                                    agent_id: "browser-tests".into(),
                                },
                                subject: GrantSubject::Origin(
                                    "https://unrelated.example.org".into(),
                                ),
                                browser_target: Some(BrowserTarget::AgentProfile),
                                machine_uuid: "machine-test".into(),
                                granted_at_ms: now,
                                expires_at_ms: None,
                                card_ref: Some("el-existing-fence".into()),
                                max_level: 2,
                                hazards: Vec::new(),
                                team_id: None,
                                designated_requirement: None,
                            },
                            now,
                        )
                        .is_err());
                    assert!(store.pending_recovery_remedy().is_some());
                    // The card was offered while writable. Its answer now meets
                    // the pending-write marker another call left, and this
                    // recovery attempt fails.
                    fail_grant_write_at(&[FaultPoint::RecoveryBefore]);
                } else {
                    fail_grant_write_at(&[FaultPoint::Grant]);
                }
            })
            .await;
        clear_grant_write_faults();
        assert!(matches!(ended, InCall::Settled(Ending::Granted { .. })));
        assert!(matches!(
            settled,
            BrowserGrantSettlement::NotRecorded {
                reason: "grant_storage_unavailable"
            }
        ));
        let store = fixture.planes.management.agent_grants();
        assert_eq!(store.pending_recovery_remedy().is_some(), fenced);

        // This is the original authorization refusal whose remedy the
        // production in-call ending path rewrites after settlement.
        let mut reply = json!({
            "outcome":"authorization_denied",
            "detail":{"decision":"unavailable","grant_request":{
                "origins":[FIRST],"hazards":[],"severity_tier":2
            }},
            "remedy":OPEN_AND_RETRY,
        });
        crate::tool_dispatch::apply_in_call_grant_remedy(
            &mut reply,
            "unavailable",
            &settled,
            store,
        );
        let expected = if fenced {
            PENDING_GRANT_RECOVERY_REMEDY
        } else {
            OPEN_AND_RETRY
        };
        assert_eq!(reply["remedy"], expected, "fenced={fenced}: {reply}");
        assert_eq!(reply["detail"]["decision"], "unavailable");
        assert_eq!(
            reply["detail"].get("grant_request").is_some(),
            !fenced,
            "a fenced reply cannot offer another grant write: {reply}"
        );
        if !fenced {
            assert!(fixture.rows().is_empty());
        }
    }
}

#[test]
fn every_fenced_in_call_ending_uses_recovery_and_unfenced_bytes_stay_the_same() {
    use crate::agent_grants::{
        AgentGrants, FilesystemAgentGrantStorage, LegacyGrantStores, AGENT_GRANT_STORE_FILE,
        PENDING_GRANT_RECOVERY_REMEDY,
    };

    const OPEN_AND_RETRY: &str =
        "call open_grant with the arguments in detail.grant_request, then retry";
    let endings = [
        (
            "declined",
            BrowserGrantSettlement::NotGranted,
            "the person declined this grant; ask again only if they change their mind",
        ),
        (
            "no_answer",
            BrowserGrantSettlement::NotGranted,
            "the person was asked but did not answer in time; retry this action when they are available",
        ),
        (
            "unrecognized_answer",
            BrowserGrantSettlement::UnrecognizedAnswer,
            "the answer was not one this question offered; retry this action to ask again",
        ),
        (
            "unavailable",
            BrowserGrantSettlement::NotRecorded { reason: "answer_lost" },
            OPEN_AND_RETRY,
        ),
    ];
    for fenced in [false, true] {
        let scratch = cortexkit_test_support::ScratchDir::new("fenced-non-storage-endings");
        let store = if fenced {
            let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
            std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
            AgentGrants::open(
                Arc::new(
                    FilesystemAgentGrantStorage::new(&path)
                        .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
                ),
                &LegacyGrantStores::beside(&path),
                Some("machine-test".into()),
            )
        } else {
            AgentGrants::in_memory(Some("machine-test".into()))
        };
        assert_eq!(store.pending_recovery_remedy().is_some(), fenced);

        for (decision, settled, unfenced_remedy) in &endings {
            let mut reply = json!({
                "outcome":"authorization_denied",
                "detail":{"decision":decision,"grant_request":{
                    "origins":[FIRST],"hazards":[],"severity_tier":2
                }},
                "remedy":OPEN_AND_RETRY,
            });
            crate::tool_dispatch::apply_in_call_grant_remedy(&mut reply, decision, settled, &store);
            assert_eq!(reply["detail"]["decision"], json!(decision));
            if fenced {
                assert_eq!(
                    reply["remedy"], PENDING_GRANT_RECOVERY_REMEDY,
                    "{decision}: {reply}"
                );
                assert!(
                    reply["detail"].get("grant_request").is_none(),
                    "{decision}: {reply}"
                );
            } else {
                assert_eq!(
                    reply["remedy"],
                    json!(unfenced_remedy),
                    "{decision}: {reply}"
                );
                assert!(
                    reply["detail"].get("grant_request").is_some(),
                    "{decision}: {reply}"
                );
                assert_eq!(
                    reply,
                    json!({
                        "outcome":"authorization_denied",
                        "detail":{"decision":decision,"grant_request":{
                            "origins":[FIRST],"hazards":[],"severity_tier":2
                        }},
                        "remedy":unfenced_remedy,
                    }),
                    "{decision}: unfenced reply bytes changed"
                );
            }
        }
    }
}

#[tokio::test]
async fn an_in_call_answer_records_its_effect_once_across_replay() {
    let fixture = Fixture::new(false);
    let (ended, settled) = fixture.in_call(SiteThirtyMinutes, || {}).await;
    assert!(matches!(ended, InCall::Settled(Ending::Granted { .. })));
    assert_eq!(settled, BrowserGrantSettlement::Granted(SiteThirtyMinutes));
    let expected = Some(WebsiteEffect::Applied(applied(
        vec![WebsiteScope::Origin(FIRST.into())],
        2,
        &[],
        Some(EXPIRES),
    )));
    assert_eq!(fixture.effect("held"), expected);
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    fixture
        .feed(vec![fixture.answer("held", SiteThirtyMinutes, STARTED)])
        .await;
    assert_eq!(fixture.rows(), rows);
    assert_eq!(fixture.writes(), 1);
    assert_eq!(fixture.effect("held"), expected);
}

#[tokio::test]
async fn a_failed_effect_save_keeps_the_grant_and_a_replay_never_reapplies_it() {
    let fixture = Fixture::new(false);
    let path = fixture.registry_path();
    let kept = fixture.root.join("kept.json");
    let (ended, settled) = fixture
        .in_call(OriginAlways, || {
            // The applied mark's registry save cannot replace a directory.
            std::fs::rename(&path, &kept).unwrap();
            std::fs::create_dir(&path).unwrap();
        })
        .await;
    assert!(matches!(ended, InCall::Settled(Ending::Granted { .. })));
    assert_eq!(settled, BrowserGrantSettlement::Granted(OriginAlways));
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(fixture.writes(), 1);
    let expected = Some(WebsiteEffect::Applied(applied(
        vec![WebsiteScope::Domain("example.org".into())],
        2,
        &[],
        None,
    )));
    assert_eq!(
        fixture
            .planes
            .consent
            .raised("held")
            .unwrap()
            .lifecycle
            .website_effect,
        expected
    );
    let on_disk = FileRegistryStore::new(kept.clone()).load().unwrap();
    let held = on_disk
        .iter()
        .find(|card| card.elicitation_id == "held")
        .unwrap();
    assert_eq!(held.lifecycle.website_effect, None, "unknown until saved");

    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&kept, &path).unwrap();
    fixture
        .feed(vec![fixture.answer("held", OriginAlways, STARTED)])
        .await;
    assert_eq!(fixture.rows(), rows);
    assert_eq!(fixture.writes(), 1, "the replay wrote no grant");
    assert_eq!(fixture.effect("held"), expected);
    assert!(fixture.planes.consent.raised("held").unwrap().applied);
}

#[tokio::test]
async fn rollback_held_browse_uses_the_service_time_and_never_promotes_to_edit() {
    let fixture = Fixture::new(false);
    let question = fixture
        .question(
            &[FIRST],
            Browse,
            &[SiteThirtyMinutes],
            WebsiteTiming::InCall,
        )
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
        WebsiteTiming::InCall,
        &question,
        false,
        false,
    )
    .await
    .unwrap();
    fixture.advance_ms(29 * 60_000);
    fixture.service.then(
        "consent.await",
        Reply::Result(fixture.answer(&id, SiteThirtyMinutes, 101)),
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
    assert_eq!(rows[0].granted_at_ms, 100 + 29 * MINUTE);
    assert_eq!(rows[0].expires_at_ms, Some(1_800_101));
    authorization::with_standing_caller(Some(StandingCaller { holder: rows[0].holder.clone() }), async {
        let grants = fixture.planes.management.websites.browser_grants();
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
    fixture.advance_ms(60_001);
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
    fixture.advance_ms(10);
    fixture
        .feed(vec![fixture.answer("mixed", AllSitesThirtyMinutes, 105)])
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
        .question(
            &[FIRST],
            Full,
            &[SiteThirtyMinutes, AllSitesThirtyMinutes],
            WebsiteTiming::InAdvance,
        )
        .await;
    fixture.service.report_features(None);
    let live = fixture.live();
    let mut session = fixture.planes.consent.session(&live).await.unwrap();
    let result = raise(
        &fixture.planes.management,
        &fixture.planes.consent,
        &live,
        &mut session,
        WebsiteTiming::InAdvance,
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
            .websites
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
    let body = cerebellum_chrome::for_tests::policy::requested_site_question(
        FIRST,
        3,
        &intent.hazards,
        &[SiteThirtyMinutes],
    );
    let request =
        GrantCardRequest::user_browser_site(&body, Duration::from_secs(60), None, None).unwrap();
    fixture.raised("chrome");
    let mut session = desk.session(&live).await.unwrap();
    let id = session
        .raise_grant(request, &subject, store, true)
        .await
        .unwrap();
    observed
        .register(&desk.raised(&id).unwrap(), store)
        .unwrap();
    fixture
        .file("agent", &[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    fixture.advance_ms(10);
    fixture
        .feed(vec![
            fixture.answer("chrome", SiteThirtyMinutes, 105),
            fixture.answer("agent", SiteThirtyMinutes, 104),
        ])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 2);
    for (target, id, tier) in [
        (BrowserTarget::UserBrowser, "chrome", 3),
        (BrowserTarget::AgentProfile, "agent", 2),
    ] {
        let row = rows
            .iter()
            .find(|row| row.browser_target == Some(target))
            .unwrap();
        assert_eq!(row.subject, GrantSubject::Origin(FIRST.into()));
        assert_eq!(row.card_ref.as_deref(), Some(id));
        assert_eq!(row.max_level, tier);
        assert_eq!(row.granted_at_ms, 110);
    }
}

#[tokio::test]
async fn held_calls_join_asked_ahead_only_on_equal_frozen_terms() {
    let fixture = Fixture::new(false);
    fixture
        .file("ahead", &[FIRST, SECOND], Browse, &[SiteThirtyMinutes])
        .await;
    let question = fixture
        .question(
            &[SECOND, FIRST],
            Browse,
            &[SiteThirtyMinutes],
            WebsiteTiming::InCall,
        )
        .await;
    let live = fixture.live();
    let mut session = fixture.planes.consent.session(&live).await.unwrap();
    let (id, _) = raise(
        &fixture.planes.management,
        &fixture.planes.consent,
        &live,
        &mut session,
        WebsiteTiming::InCall,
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
            .websites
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
        fixture.advance_ms(10);
        let first = fixture.answer("first", SiteThirtyMinutes, 102);
        fixture.service.then(
            "consent.answers",
            Reply::Result(json!({"records":[first],"cursor":90,"continuation":90})),
        );
        fixture.service.then(
            "consent.answers",
            Reply::Result(
                json!({"records":[fixture.answer("second", SiteThirtyMinutes, 103)], "cursor":91,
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
    fixture.advance_ms(10);
    fixture
        .feed(vec![fixture.answer("newer", SiteThirtyMinutes, 104)])
        .await;
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    let store = fixture.planes.management.agent_grants();
    assert!(store.revoke(&rows[0].id, store.now_ms()).unwrap());
    let writes = fixture.writes();
    fixture
        .feed(vec![fixture.answer("older", SiteThirtyMinutes, 103)])
        .await;
    assert!(fixture.rows().is_empty());
    assert_eq!(fixture.writes(), writes);
    // Neither receipt grants anything now. Only the newer answer ever did.
    use crate::cingulate_client::desk::{RegistryStore, WebsiteEffect};
    let cards = FileRegistryStore::new(fixture.root.join("registry.json"))
        .load()
        .unwrap();
    let effect = |id: &str| {
        let card = cards.iter().find(|card| card.elicitation_id == id).unwrap();
        assert!(card.applied && card.lifecycle.answered, "{id}");
        card.lifecycle.website_effect.clone()
    };
    assert!(matches!(effect("newer"), Some(WebsiteEffect::Applied(_))));
    assert_eq!(effect("older"), Some(WebsiteEffect::NotApplied));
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
    fixture.advance_ms(10);
    fixture
        .feed(vec![fixture.answer("newer", SiteThirtyMinutes, 104)])
        .await;
    let store = fixture.planes.management.agent_grants();
    let rows = fixture.rows();
    assert!(store.revoke(&rows[0].id, store.now_ms()).unwrap());
    fixture
        .file("fresh", &[FIRST], Edit, &[SiteThirtyMinutes])
        .await;
    fixture.advance_ms(10);
    fixture
        .feed(vec![fixture.answer("fresh", SiteThirtyMinutes, 113)])
        .await;
    fixture
        .feed(vec![fixture.answer("older", SiteThirtyMinutes, 103)])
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
    fixture.advance_ms(5);
    fixture
        .feed(vec![fixture.answer("domain", OriginAlways, 104)])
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
            .with_fixture_clock(fixture.uptime.clone()),
        );
        fixture.planes.management = Arc::new(
            ManagementPlane::new(Arc::new(
                crate::computer_capability::apps::PlatformResolver::new(),
            ))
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
                .websites
                .browser_grant_question_open("lost")
                .await
        );
        fixture.advance_ms(5);
        let record = fixture.answer("lost", choice, 104);
        fixture
            .service
            .then("consent.get", Reply::Result(record.clone()));
        fixture.feed(vec![record]).await;
        assert!(fixture.rows().is_empty());
        fixture.file("fresh", &[FIRST], Browse, &choices).await;
        fixture.advance_ms(2);
        fixture
            .feed(vec![fixture.answer("fresh", choice, 106)])
            .await;
        let [row] = fixture.rows().try_into().unwrap();
        assert_eq!(row.card_ref.as_deref(), Some("fresh"));
    }
}

#[tokio::test]
async fn legacy_batch_with_one_conflicting_row_inserts_neither_site() {
    let fixture = Fixture::new(false);
    let facts = fixture.planes.routes.get(4, 1).unwrap();
    let (_, question) = fixture
        .planes
        .management
        .websites
        .open_in_call_browser_grant(&facts, vec![FIRST.into(), SECOND.into()], vec![], None)
        .await
        .unwrap();
    let question = Question::from(question.unwrap());
    let live = fixture.live();
    let mut session = fixture.planes.consent.session(&live).await.unwrap();
    fixture.raised("legacy");
    let (id, _) = raise(
        &fixture.planes.management,
        &fixture.planes.consent,
        &live,
        &mut session,
        WebsiteTiming::InAdvance,
        &question,
        true,
        false,
    )
    .await
    .unwrap();
    assert_eq!(id, "legacy");
    let conflicting = fixture.grant(GrantSubject::Origin(SECOND.into()));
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
    let store = fixture.planes.management.agent_grants();
    let existing = crate::isolated_grants_tests::approve_site(
        store,
        &GrantHolder::Head {
            agent_id: "browser-tests".into(),
        },
        BrowserTarget::AgentProfile,
        private,
        3,
    )
    .await;
    // The existing private origin still has 400 ms when the card is raised,
    // but expires before the other site's answer reaches the store.
    fixture.uptime.advance_ms(1_800_000 - 400);
    assert_eq!(fixture.rows(), [existing]);
    fixture.raised("uncovered");
    let opened = fixture
        .call(
            crate::management::OPEN_GRANT,
            json!({"origins":[private,FIRST],"severity_tier":3,"hazards":[]}),
        )
        .await;
    assert_eq!(
        opened,
        crate::website_grants::website_offer::website_pending_reply("uncovered")
    );
    let request = &fixture.service.calls()[0].1;
    assert_eq!(request["scope"], json!({"origins":[FIRST],"tier":3}));
    assert!(request["options"]
        .as_array()
        .unwrap()
        .iter()
        .any(|option| option["id"] == AllSitesThirtyMinutes.option_id()));
    fixture.advance_ms(500);
    fixture
        .feed(vec![fixture.answer(
            "uncovered",
            AllSitesThirtyMinutes,
            599,
        )])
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
        fixture.advance_ms(5);
        fixture
            .feed(vec![fixture.answer("always", OriginAlways, 104)])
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
                let grants = fixture.planes.management.websites.browser_grants();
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

mod elapsed_only;

const MINUTE: u64 = 60_000;

/// Whether the test holder may still read `FIRST` in the agent's profile.
fn reads_first(fixture: &Fixture) -> bool {
    let holder = GrantHolder::Head {
        agent_id: "browser-tests".into(),
    };
    let demand = crate::agent_grants::GrantDemand::Browser {
        target: BrowserTarget::AgentProfile,
        origin: FIRST.into(),
        severity: authorization::Severity::new(2, false, false),
        hazards: Default::default(),
    };
    fixture
        .planes
        .management
        .agent_grants()
        .authorize(&holder, demand)
        .is_some_and(|grant| grant.is_live())
}

/// A 30-minute answer ends 30 elapsed minutes after this computer accepted
/// it, whatever its wall stamp says, and its rows never show a later expiry
/// than the settlement's wall time plus the elapsed time left. Times are in
/// minutes after the request, on the suspend-inclusive clock (`elapsed`) and
/// the wall clock (`wall`), which reads 100 ms at the request.
#[tokio::test]
async fn a_timed_profile_answer_ends_thirty_elapsed_minutes_after_it_was_accepted() {
    // (case, accepted elapsed, wall stamp, settled elapsed, settled wall,
    //  expiry elapsed, expiry wall)
    let cases = [
        // The wall clock ran fast when the answer was stamped and was right
        // again by the time the answer arrived.
        ("fast wall stamp", 10, 25, 26, 26, 40, 40),
        // Waiting for the person is not charged to the window.
        ("long wait before the answer", 20, 20, 21, 21, 50, 50),
        ("delayed delivery", 10, 10, 26, 26, 40, 40),
        // The wall clock did not count 16 minutes of sleep before delivery.
        ("suspend before delivery", 10, 10, 26, 10, 40, 24),
        // The wall clock read 15 minutes ahead at the request and was set
        // back after the answer.
        ("wall corrected back", 10, 10, 26, 11, 40, 25),
    ];
    for (case, accepted, stamped, settled_elapsed, settled_wall, end_elapsed, end_wall) in cases {
        for choice in [SiteThirtyMinutes, AllSitesThirtyMinutes] {
            let case = format!("{case}, {choice:?}");
            let fixture = Fixture::new(false);
            fixture.uptime.set_ms(MINUTE);
            fixture
                .file(
                    "ahead",
                    &[FIRST],
                    Full,
                    &[SiteThirtyMinutes, AllSitesThirtyMinutes],
                )
                .await;
            let mut record = answer("ahead", choice, 100 + stamped * MINUTE);
            record["answered_uptime_ms"] = json!(MINUTE + accepted * MINUTE);
            fixture.uptime.advance_ms(settled_elapsed * MINUTE);
            fixture.clock.advance_ms(settled_wall * MINUTE);
            fixture.feed(vec![record]).await;
            let [row] = fixture.rows().try_into().unwrap();
            assert_eq!(row.granted_at_ms, 100 + settled_wall * MINUTE, "{case}");
            assert_eq!(row.expires_at_ms, Some(100 + end_wall * MINUTE), "{case}");
            let Some(WebsiteEffect::Applied(effect)) = fixture.effect("ahead") else {
                panic!("{case}: no applied effect");
            };
            assert_eq!(
                effect.expires_no_later_than_ms,
                Some(100 + end_wall * MINUTE),
                "{case}"
            );

            // Both clocks advance together from here.
            let left = (end_elapsed - settled_elapsed) * MINUTE;
            assert_eq!(left, (end_wall - settled_wall) * MINUTE, "{case}");
            fixture.advance_ms(left - 1);
            assert!(reads_first(&fixture), "{case}: ended early");
            assert_eq!(fixture.rows().len(), 1, "{case}");
            fixture.advance_ms(1);
            assert!(!reads_first(&fixture), "{case}: still usable");
            assert!(fixture.rows().is_empty(), "{case}");
        }
    }
}

/// Only a positive reading taken between the request and the settlement, at
/// the reading's own millisecond precision, can start a 30-minute window.
/// Without one the answer grants nothing, records that it was not applied,
/// and a new request can ask again and be granted.
#[tokio::test]
async fn a_timed_profile_answer_without_usable_elapsed_evidence_grants_nothing() {
    // The request reads one minute after boot and the settlement 13 minutes.
    let cases = [
        ("missing", None, false),
        ("text", Some(json!("660000")), false),
        ("negative", Some(json!(-1)), false),
        ("fraction", Some(json!(660_000.5)), false),
        ("zero", Some(json!(0)), false),
        ("before the request", Some(json!(MINUTE - 1)), false),
        ("after the settlement", Some(json!(13 * MINUTE + 1)), false),
        ("overflowing", Some(json!(u64::MAX)), false),
        (
            "overflowing in nanoseconds",
            Some(json!(u64::MAX / 1_000_000)),
            false,
        ),
        ("the request's own millisecond", Some(json!(MINUTE)), true),
        (
            "the settlement's own millisecond",
            Some(json!(13 * MINUTE)),
            true,
        ),
        ("accepted between", Some(json!(11 * MINUTE)), true),
    ];
    for (case, reading, granted) in cases {
        let fixture = Fixture::new(false);
        fixture.uptime.set_ms(MINUTE);
        fixture
            .file("ahead", &[FIRST], Browse, &[SiteThirtyMinutes])
            .await;
        let mut record = answer("ahead", SiteThirtyMinutes, 100 + 10 * MINUTE);
        if let Some(reading) = reading {
            record["answered_uptime_ms"] = reading;
        }
        fixture.advance_ms(12 * MINUTE);
        fixture.feed(vec![record]).await;
        assert_eq!(reads_first(&fixture), granted, "{case}");
        if granted {
            assert_eq!(fixture.rows().len(), 1, "{case}");
            continue;
        }
        assert!(fixture.rows().is_empty(), "{case}");
        assert_eq!(
            fixture.effect("ahead"),
            Some(WebsiteEffect::NotApplied),
            "{case}"
        );
        // A new request asks again, and its answer with a reading grants.
        fixture
            .file("again", &[FIRST], Browse, &[SiteThirtyMinutes])
            .await;
        fixture.advance_ms(1);
        fixture
            .feed(vec![fixture.answer(
                "again",
                SiteThirtyMinutes,
                100 + 12 * MINUTE + 1,
            )])
            .await;
        let [row] = fixture.rows().try_into().unwrap();
        assert_eq!(row.card_ref.as_deref(), Some("again"), "{case}");
    }
}

/// The elapsed reading is reported in whole milliseconds rounded down, and
/// the elapsed time left is rounded down onto the row's wall label, so
/// neither can lengthen the window. With the request read 0.4 ms past a
/// millisecond, the label shows 1 ms before 30 minutes after the answer; the
/// permission itself ends exactly 30 elapsed minutes after the reported
/// acceptance, and the wall label passing does not end it sooner.
#[tokio::test]
async fn a_fractional_millisecond_reading_ends_the_profile_window_at_its_floor() {
    let fixture = Fixture::new(false);
    fixture.uptime.set_ms(MINUTE);
    fixture.uptime.advance_ns(400_000);
    fixture
        .file("ahead", &[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    // Accepted 10 minutes after the request, at 11 minutes and 0.4 ms after
    // boot, which the record reports as 11 minutes.
    let mut record = answer("ahead", SiteThirtyMinutes, 100 + 10 * MINUTE);
    record["answered_uptime_ms"] = json!(11 * MINUTE);
    fixture.advance_ms(12 * MINUTE);
    fixture.feed(vec![record]).await;
    let [row] = fixture.rows().try_into().unwrap();
    assert_eq!(row.expires_at_ms, Some(100 + 40 * MINUTE - 1));
    // The wall clock now reads the label; 0.6 ms are left on the elapsed clock.
    fixture.advance_ms(28 * MINUTE - 1);
    assert!(reads_first(&fixture));
    fixture.uptime.advance_ns(599_999);
    assert!(reads_first(&fixture));
    fixture.uptime.advance_ns(1);
    assert!(!reads_first(&fixture));
    assert!(fixture.rows().is_empty());
}
