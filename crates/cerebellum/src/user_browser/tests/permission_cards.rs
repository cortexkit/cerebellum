use super::*;
use crate::agent_grants::{AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
use crate::browser_standing_grants::ManualWallClock;
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateRoute};

fn rows(fixture: &Fixture) -> Vec<crate::agent_grants::AgentGrant> {
    let store = fixture.planes.management.agent_grants();
    store.live_rows(None, store.now_ms()).unwrap()
}

fn ask(tier: u8, hazards: Value, origin: &str) -> Value {
    json!({"browser":"user","action":"open_grant","origins":[origin],"hazards":hazards,"severity_tier":tier})
}

#[tokio::test]
async fn safety_level_user_chrome_all_sites_records_public_grant_and_keeps_exclusions() {
    let fixture = Fixture::new();
    {
        let mut settings = fixture.planes.approvals.write().unwrap();
        settings.user_browser_all_sites = true;
        settings.device_check = true;
    }
    {
        let mut features = fixture.site.features.lock().unwrap();
        features.option_group = true;
        features.card_picks = true;
    }
    let tab = fixture.claim(1).await;
    fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
    let (approved, cards) = fixture.snapshot(1, &tab, "allow_all_sites_30m").await;
    assert_eq!(approved["outcome"], "ok", "{approved}");
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["require_presence"], true);
    assert_eq!(cards[0]["options"][0]["id"], "allow_all_sites_30m");
    assert_eq!(cards[0]["options"][0]["group"], "danger");
    assert_eq!(cards[0]["options"][2]["id"], "allow_30m");
    let row = rows(&fixture).pop().unwrap();
    assert_eq!(row.subject, GrantSubject::AllSites);
    assert_eq!(row.browser_target, Some(BrowserTarget::UserBrowser));

    {
        let mut state = fixture.state.lock().unwrap();
        let document = state.tabs.get_mut(&tab).unwrap();
        document.url = "https://example.org".into();
        document.loader += 1;
    }
    let (second, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(second["outcome"], "ok", "{second}");
    assert!(
        cards.is_empty(),
        "the second public site uses the same grant"
    );

    for (tier, hazards, origin) in [
        (3, json!(["credential_form_submit"]), "https://example.org"),
        (3, json!(["financial_form_submit"]), "https://example.org"),
        (
            authorization::MUTATE_DURABLE,
            json!([]),
            "https://example.org",
        ),
        (1, json!([]), "http://10.0.0.5"),
    ] {
        let (reply, cards) = fixture.call(1, ask(tier, hazards, origin), "deny").await;
        assert_eq!(reply["reason"], "consent_declined", "{origin}: {reply}");
        assert_eq!(cards.len(), 1);
        assert!(cards[0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .all(|option| option["group"] != "danger"));
    }
}

/// The approvals here carry no `presence`, which an everyday card allows.
#[tokio::test]
async fn your_chrome_cards_leave_the_device_check_to_approvals_when_it_decides() {
    let mut plain = None;
    for (approvals_decides, setting, member) in [
        (false, false, None),
        (false, true, Some("require_presence")),
        (true, false, Some("everyday")),
        (true, true, Some("everyday")),
    ] {
        let fixture = Fixture::new();
        fixture.planes.approvals.write().unwrap().device_check = setting;
        {
            let mut features = fixture.site.features.lock().unwrap();
            features.card_picks = true;
            features.card_check_setting = approvals_decides;
        }
        let request = ask(3, json!([]), "https://example.com");
        let (reply, cards) = fixture.call(1, request, "allow_origin_always").await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(rows(&fixture).len(), 1);
        let [card] = cards.try_into().unwrap();
        let mut expected = plain.get_or_insert_with(|| card.clone()).clone();
        if let Some(member) = member {
            expected[member] = json!(true);
        } else {
            assert!(card.get("everyday").is_none(), "{card}");
            assert!(card.get("require_presence").is_none(), "{card}");
        }
        assert_eq!(card, expected);
        let raised = fixture.planes.consent.raised("el_site_1").unwrap();
        assert_eq!(
            raised.subject.ends_with(":require_presence=true"),
            member == Some("require_presence")
        );
    }
}

/// The person is signed in there, so the choice reaches even further than in the Fonso's own
/// browser.
#[tokio::test]
async fn always_for_all_public_sites_asks_for_the_check_in_your_chrome_as_well() {
    let mut without = None;
    for can_check_one_choice in [false, true] {
        let fixture = Fixture::new();
        {
            let mut settings = fixture.planes.approvals.write().unwrap();
            settings.user_browser_all_sites = true;
            let mut features = fixture.site.features.lock().unwrap();
            features.option_group = true;
            features.option_presence = can_check_one_choice;
        }
        let tab = fixture.claim(1).await;
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        let (reply, cards) = fixture.snapshot(1, &tab, "allow_all_sites_always").await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(rows(&fixture)[0].subject, GrantSubject::AllSites);
        assert!(cards[0].get("require_presence").is_none());
        for option in cards[0]["options"].as_array().unwrap() {
            let asks = can_check_one_choice && option["id"] == "allow_all_sites_always";
            let asked = option.get("require_presence");
            assert_eq!(asked, asks.then_some(&json!(true)), "{option}");
        }
        // The two are never taken for one card.
        let subject = fixture.planes.consent.raised("el_site_1").unwrap().subject;
        let without = without.get_or_insert_with(|| subject.clone());
        let suffix = if can_check_one_choice {
            ":public_always_presence=true"
        } else {
            ""
        };
        assert_eq!(subject, format!("{without}{suffix}"));
    }
}

#[tokio::test]
async fn a_peer_without_option_groups_keeps_only_the_legacy_site_choices() {
    for (choice, granted) in [("allow_30m", true), ("allow_all_sites_30m", false)] {
        let fixture = Fixture::new();
        fixture
            .planes
            .approvals
            .write()
            .unwrap()
            .user_browser_all_sites = true;
        fixture.site.features.lock().unwrap().option_group = false;
        let tab = fixture.claim(1).await;
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        let (reply, cards) = fixture.snapshot(1, &tab, choice).await;
        assert_eq!(cards.len(), 1);
        let ids = cards[0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["allow_30m", "allow_origin_always", "deny"]);
        let rows = rows(&fixture);
        if granted {
            assert_eq!(reply["outcome"], "ok", "{reply}");
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0].subject,
                GrantSubject::Origin("https://example.com".into())
            );
            assert_eq!(rows[0].browser_target, Some(BrowserTarget::UserBrowser));
        } else {
            assert_eq!(reply["reason"], "unrecognized_answer", "{reply}");
            assert!(rows.is_empty());
        }
    }
}

#[test]
fn site_card_uses_plain_capability_and_hazard_words() {
    const REVERSIBLE: &str = "It can open and read pages there and click ordinary buttons and links. It can also make changes there that can be undone afterwards";
    let hazards = BTreeSet::from(HazardClass::ALL);
    for (tier, expected) in [
        (authorization::COMPOSE, REVERSIBLE),
        (authorization::MUTATE_REVERSIBLE, REVERSIBLE),
        (authorization::MUTATE_DURABLE, "It can open and read pages there and click ordinary buttons and links. It can also submit forms that make lasting changes, such as posting, saving or sending something"),
    ] {
        let card = site_question("https://example.com", tier, &hazards, true);
        let facts = card["params"]["facts"].as_array().unwrap();
        assert_eq!(facts[0], json!({"label":"Browser", "value":"Your own Chrome, signed in as you"}));
        assert_eq!(facts[1], json!({"label":"Site", "value":"https://example.com"}));
        assert_eq!(facts[2], json!({"label":"Can", "value":expected}));
        assert_eq!(facts[3], json!({"label":"Includes", "value":"submitting sign-in forms; submitting payment forms; submitting forms it can't fully check"}));
        assert_eq!(facts.len(), 4);
        assert!(facts.iter().all(|fact| {
            let value = fact["value"].as_str().unwrap();
            !value.contains("other sites") && !value.contains("those sites")
        }));
    }
    let card = site_question(
        "https://example.com",
        authorization::COMPOSE,
        &BTreeSet::new(),
        true,
    );
    assert_eq!(card["params"]["facts"].as_array().unwrap().len(), 3);
}

#[test]
fn unknown_site_hazard_never_displays_the_token() {
    assert_eq!(
        site_hazard_words("unknown_hazard"),
        "other sensitive actions"
    );
}

#[test]
fn site_grant_option_details_name_every_disclosed_form_risk() {
    use HazardClass::*;

    for (hazards, detail) in [
        (&[][..], "Up to filling in forms and other changes that can be undone."),
        (&[CredentialFormSubmit][..], "Up to filling in and submitting forms, including sign-in forms."),
        (&[FinancialFormSubmit][..], "Up to filling in and submitting forms, including payment forms."),
        (&[CredentialFormSubmit, FinancialFormSubmit][..], "Up to filling in and submitting forms, including sign-in and payment forms."),
        (&[UnverifiedFormContents][..], "Up to filling in forms, including forms it can't fully check."),
        (&[CredentialFormSubmit, UnverifiedFormContents][..], "Up to filling in and submitting forms, including sign-in forms and forms it can't fully check."),
        (&[FinancialFormSubmit, UnverifiedFormContents][..], "Up to filling in and submitting forms, including payment forms and forms it can't fully check."),
        (&HazardClass::ALL[..], "Up to filling in and submitting forms, including sign-in and payment forms and forms it can't fully check."),
    ] {
        let card = site_question("https://example.com", 3, &hazards.iter().copied().collect(), true);
        let options = card["params"]["options"].as_array().unwrap();
        let grants: Vec<_> = options.iter().filter(|choice| choice["effect"] == "grant").collect();
        assert_eq!(grants.len(), 2);
        for grant in grants {
            assert_eq!(grant["detail"], detail, "{hazards:?}");
        }
    }
}

#[test]
fn a_lasting_changes_card_keeps_saying_lasting_changes_when_it_names_a_form_risk() {
    let hazards = [HazardClass::FinancialFormSubmit].into_iter().collect();
    let card = site_question("https://example.com", 4, &hazards, true);
    let options = card["params"]["options"].as_array().unwrap();
    for grant in options.iter().filter(|choice| choice["effect"] == "grant") {
        assert_eq!(
            grant["detail"],
            "Up to making lasting changes, including payment forms."
        );
    }
}

#[tokio::test]
async fn default_isolated_planes_record_user_browser_answers_in_unified_store() {
    let fixture = Fixture::with_stores(None, None, false);
    bind_probe_head(&fixture).await;
    let (reply, cards) = fixture
        .call(
            PROBE_CHANNEL,
            ask(1, json!([]), "http://127.0.0.1:53967"),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(cards.len(), 1);
    let rows = rows(&fixture);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row.holder,
        GrantHolder::Head {
            agent_id: PROBE_AGENT.into()
        }
    );
    assert_eq!(
        row.subject,
        GrantSubject::Origin("http://127.0.0.1:53967".into())
    );
    assert_eq!(row.browser_target, Some(BrowserTarget::UserBrowser));
    assert_eq!(row.machine_uuid, "isolated-plane");
    // These planes read the real wall and boot clocks, whose readings are not
    // whole milliseconds apart. The exact 30-minute expiry of an ordinary
    // answer is pinned on synthetic clocks by
    // `an_in_call_site_answer_on_coherent_clocks_expires_exactly_thirty_minutes_later`.
    assert!(row.expires_at_ms.is_some());
    assert_eq!(row.card_ref.as_deref(), Some("el_site_1"));
    assert_eq!(row.max_level, 2);
    assert_eq!(
        cards[0]["options"][0]["label"],
        "Allow on http://127.0.0.1:53967 for up to 30 minutes"
    );
    assert_eq!(
        cards[0]["options"][1]["label"],
        "Always allow on http://127.0.0.1:53967"
    );
    // An HTTP site keeps its scheme and is never described as HTTPS on 443.
    assert_eq!(
        cards[0]["options"][1]["detail"],
        "Browse: Read pages and click ordinary links and buttons."
    );
    assert!(row.hazards.is_empty());
}

const PROBE_CHANNEL: u16 = 9;
const PROBE_AGENT: &str = "pj-user-browser-probe";

/// The same in-call answer and settlement as
/// `default_isolated_planes_record_user_browser_answers_in_unified_store`,
/// on synthetic clocks that advance together: the millisecond the answer
/// takes passes on both, so its row ends exactly 30 minutes after it.
#[tokio::test]
async fn an_in_call_site_answer_on_coherent_clocks_expires_exactly_thirty_minutes_later() {
    let clock = Arc::new(ManualWallClock::at(999));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into()))
            .with_clock(clock.clone())
            .with_lease_clock(uptime.clone()),
    );
    let fixture = Fixture::with_stores(None, Some(store), false);
    *fixture.site.clock.lock().unwrap() = Some(clock);
    *fixture.site.elapsed.lock().unwrap() = Some(uptime.clone());
    bind_probe_head(&fixture).await;
    let (reply, cards) = fixture
        .call(
            PROBE_CHANNEL,
            ask(1, json!([]), "http://127.0.0.1:53967"),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(cards.len(), 1);
    let answer = fixture.site.answers.lock().unwrap()[0].clone();
    assert_eq!(answer["answered_at_ms"], 1000);
    assert_eq!(answer["answered_uptime_ms"], uptime.now_ms());
    let [row] = rows(&fixture).try_into().unwrap();
    assert_eq!(row.granted_at_ms, 1000);
    assert_eq!(row.expires_at_ms, Some(1000 + 1_800_000));
}

// Use channel-zero admission with the probe's primary head facts and authorized
// supervisor stamp, rather than installing already-accepted facts in the route.
async fn bind_probe_head(fixture: &Fixture) {
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    use subc_protocol::session::ModuleControlRequest;
    use subc_protocol::{BindIdentity, RouteTarget};

    let stamp = ScopeStamp::new(
        crate::session_caller_principal_for_test().unwrap(),
        "browser-tests",
        1,
        ScopeKind::Head,
    )
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some(PROBE_AGENT.into()))
            .with_delegates(true),
    )
    .with_owner_authorized(true);
    let request = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: PROBE_CHANNEL,
        epoch: 1,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("probe", "user-browser-probe"),
        principal: crate::session_caller_principal_for_test(),
        consumer_capabilities: None,
        admission_facts: Some(json!({"agentProjectId":PROBE_AGENT,"sessionKind":"primary",
            "effectiveCapabilityScope":["*"],"browserControlOperations":["browser.launch","browser.status","browser.close"]})),
        scope: Some(stamp),
    };
    let frame = Frame::build(
        subc_protocol::FrameType::Request,
        subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, false),
        0,
        0,
        1,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = mpsc::channel(2);
    crate::handle_control_request_for_test_with_bindings(
        frame,
        &writer,
        &fixture.planes.health,
        &fixture.planes.routes,
    )
    .await
    .unwrap();
    assert_eq!(
        replies.recv().await.unwrap().header.ty,
        subc_protocol::FrameType::Response
    );
    let facts = fixture.planes.routes.get(PROBE_CHANNEL, 1).unwrap();
    assert_eq!(
        crate::permission_scope::minting_holder(&facts),
        Some(crate::agent_grants::GrantHolder::Head {
            agent_id: PROBE_AGENT.into()
        })
    );
}

#[tokio::test]
async fn prefrontal_head_offers_thirty_minutes_on_loopback_and_public_origins() {
    use crate::agent_grants::{AgentGrantStorage, FilesystemAgentGrantStorage, LegacyGrantStores};
    let mut fixture = Fixture::new();
    // Keep the installation's filesystem-backed unified grant path, but place
    // every file under the fixture instead of the operator's data home.
    let path = fixture.registry.join("agent-grants.json");
    let open = || {
        AgentGrants::open(
            Arc::new(FilesystemAgentGrantStorage::new(&path)),
            &LegacyGrantStores::beside(&path),
            Some("test-machine".into()),
        )
        .with_test_website_clock()
    };
    let store = Arc::new(open());
    assert!(store.can_record());
    Arc::get_mut(&mut fixture.planes).unwrap().management = Arc::new(
        crate::management::ManagementPlane::new(Arc::new(
            crate::management::PlatformResolver::new(),
        ))
        .with_agent_grants(store),
    );
    bind_probe_head(&fixture).await;
    for origin in ["http://127.0.0.1:53967", "https://example.com"] {
        let (reply, cards) = fixture
            .call(PROBE_CHANNEL, ask(1, json!([]), origin), "allow_30m")
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(cards.len(), 1);
        let ids: Vec<_> = cards[0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["allow_30m", "allow_origin_always", "deny"],
            "{origin}"
        );
    }
    assert_eq!(rows(&fixture).len(), 2);
    // The answers were saved, but temporary website rows stay only in memory.
    assert_eq!(
        FilesystemAgentGrantStorage::new(&path)
            .load()
            .unwrap()
            .unwrap()
            .grants,
        Vec::new()
    );
    let restarted = open();
    assert!(restarted
        .live_rows(None, restarted.now_ms())
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn probe_missing_store_refuses_before_raising_a_deny_only_card() {
    let mut fixture = Fixture::with_stores(None, None, false);
    Arc::get_mut(&mut fixture.planes).unwrap().management =
        Arc::new(crate::management::ManagementPlane::new(Arc::new(
            crate::management::PlatformResolver::new(),
        )));
    bind_probe_head(&fixture).await;
    assert!(fixture.planes.management.unified_agent_grants().is_none());
    assert!(!fixture.planes.user_browser.target().grants.can_record());
    let (reply, cards) = fixture
        .call(
            PROBE_CHANNEL,
            ask(1, json!([]), "http://127.0.0.1:53967"),
            "deny",
        )
        .await;
    assert_eq!(reply["reason"], "grant_store_unavailable", "{reply}");
    assert!(cards.is_empty());
}

#[tokio::test]
async fn user_site_card_requires_a_holder_and_a_recordable_unified_store() {
    for no_holder in [true, false] {
        let fixture = Fixture::with_agent_grants(
            None,
            Some(Arc::new(AgentGrants::in_memory(if no_holder {
                Some("test-machine".into())
            } else {
                None
            }))),
        );
        bind_probe_head(&fixture).await;
        if no_holder {
            let mut facts = fixture.planes.routes.get(PROBE_CHANNEL, 1).unwrap();
            facts.session_kind_attested = false;
            fixture.planes.routes.insert(PROBE_CHANNEL, 1, facts);
        }
        let (reply, cards) = fixture
            .call(
                PROBE_CHANNEL,
                ask(1, json!([]), "https://example.com"),
                "deny",
            )
            .await;
        assert_eq!(
            reply["reason"],
            if no_holder {
                "no_grant_holder"
            } else {
                "grant_store_unavailable"
            },
            "{reply}"
        );
        assert!(cards.is_empty());
        assert!(rows(&fixture).is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn user_site_answer_write_failure_reports_pending_recovery_only_while_fenced() {
    use crate::agent_grants::{
        clear_grant_write_faults, fail_grant_write_at, FaultPoint, FilesystemAgentGrantStorage,
        LegacyGrantStores, AGENT_GRANT_STORE_FILE, PENDING_GRANT_RECOVERY_REMEDY,
    };
    use website_reader::{ORIGIN, T};

    for fenced in [false, true] {
        clear_grant_write_faults();
        let scratch = cortexkit_test_support::ScratchDir::new("user-site-answer-recovery");
        let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
        let store = Arc::new(
            AgentGrants::open(
                Arc::new(
                    FilesystemAgentGrantStorage::new(&path)
                        .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
                ),
                &LegacyGrantStores::beside(&path),
                Some("test-machine".into()),
            )
            .with_clock(Arc::new(ManualWallClock::at(T)))
            .with_test_website_clock(),
        );
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        if fenced {
            fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
        } else {
            fail_grant_write_at(&[FaultPoint::Grant]);
        }
        let (reply, cards) = fixture
            .call(1, ask(2, json!([]), ORIGIN), "allow_30m")
            .await;
        clear_grant_write_faults();
        assert_eq!(cards.len(), 1, "the store was writable at offer time");
        assert_eq!(reply["reason"], "grant_storage_unavailable", "{reply}");
        assert_eq!(reply["input_dispatched"], false);
        assert_eq!(store.pending_recovery_remedy().is_some(), fenced);
        if fenced {
            assert_eq!(reply["remedy"], PENDING_GRANT_RECOVERY_REMEDY, "{reply}");
        } else {
            assert!(
                reply.get("remedy").is_none(),
                "an unfenced failure keeps its old reply: {reply}"
            );
            assert!(rows(&fixture).is_empty());
        }
    }
}

#[tokio::test]
async fn site_grant_answer_lost_uses_recovery_only_while_fenced() {
    check_site_grant_answer_remedy(AnswerRefusal::Lost).await;
    check_site_grant_answer_remedy(AnswerRefusal::LegacyLost).await;
}

#[tokio::test]
async fn site_grant_answer_unrecognized_uses_recovery_only_while_fenced() {
    check_site_grant_answer_remedy(AnswerRefusal::Unrecognized).await;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnswerRefusal {
    Lost,
    LegacyLost,
    Unrecognized,
}

async fn check_site_grant_answer_remedy(ending: AnswerRefusal) {
    use crate::agent_grants::{
        LegacyGrantStores, AGENT_GRANT_STORE_FILE, PENDING_GRANT_RECOVERY_REMEDY,
    };
    use website_reader::ORIGIN;

    for fenced in [false, true] {
        let scratch = cortexkit_test_support::ScratchDir::new("user-site-answer-refusal");
        let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
        let storage = Arc::new(
            crate::agent_grants::FilesystemAgentGrantStorage::new(&path)
                .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
        );
        let store = Arc::new(
            AgentGrants::open(
                storage.clone(),
                &LegacyGrantStores::beside(&path),
                Some("test-machine".into()),
            )
            .with_test_website_clock(),
        );
        let mut saved = Vec::new();
        if ending != AnswerRefusal::Unrecognized {
            let ids = ["allow_30m", "allow_origin_always"];
            let mut tombstone = website_reader::saved_card(
                "el_lost",
                ORIGIN,
                crate::website_access::WebsiteAccessOffer::Browse,
                &ids,
            );
            if ending == AnswerRefusal::LegacyLost {
                // A card saved in the older subject format does not match a new offer.
                tombstone.subject = crate::permission_cards::website_subject::chrome_demand(
                    ORIGIN,
                    Severity::new(1, false, false),
                    &BTreeSet::new(),
                    &ids.map(str::to_owned),
                    false,
                )
                .unwrap();
            }
            tombstone.applied = true;
            tombstone.lifecycle.answer_lost = true;
            saved.push(tombstone);
        }
        let requests = Arc::new(AtomicU64::new(0));
        let service = SiteAnswerRefusalService {
            storage,
            ending,
            fenced,
            requests: requests.clone(),
        };
        let fixture =
            Fixture::with_saved_cards(Some(Arc::new(service)), Some(store.clone()), true, &saved);
        fixture.planes.approvals.write().unwrap().device_check = ending == AnswerRefusal::Lost;
        assert!(store.can_record());
        let started = fixture.start(1, ask(1, json!([]), ORIGIN), "");
        let reply = fixture.finish_frame(started).await.body;
        assert_eq!(store.pending_recovery_remedy().is_some(), fenced);
        let (reason, remedy) = match (ending, fenced) {
            (AnswerRefusal::Lost, _) => ("answer_lost", "The person's answer was lost, so nothing was done. Call again to ask once more."),
            (AnswerRefusal::LegacyLost, true) => ("consent_unavailable", ""),
            (AnswerRefusal::LegacyLost, false) => ("consent_declined", ""),
            (AnswerRefusal::Unrecognized, _) => (
                "unrecognized_answer",
                "The person's answer couldn't be read, so it doesn't count as a yes. Call again to ask once more. If it happens again, tell the person.",
            ),
        };
        let mut expected = json!({
            "browser":"user", "outcome":"refused", "reason":reason,
            "input_dispatched":false,
        });
        if fenced {
            expected["remedy"] = json!(PENDING_GRANT_RECOVERY_REMEDY);
            if ending == AnswerRefusal::LegacyLost {
                expected["detail"] = json!({"reason":"grant_store_unavailable"});
            }
        } else if ending == AnswerRefusal::LegacyLost {
            expected["detail"] = json!({"decision":"deny"});
        } else {
            expected["remedy"] = json!(remedy);
        }
        assert_eq!(
            String::from_utf8(reply).unwrap(),
            expected.to_string(),
            "{ending:?}, fenced={fenced}"
        );
        let expects_request = ending == AnswerRefusal::Unrecognized
            || (ending == AnswerRefusal::LegacyLost && !fenced);
        assert_eq!(
            requests.load(Ordering::Relaxed),
            u64::from(expects_request),
            "{ending:?}, fenced={fenced}"
        );
    }
}

#[derive(Clone)]
struct SiteAnswerRefusalService {
    storage: Arc<crate::agent_grants::FilesystemAgentGrantStorage>,
    ending: AnswerRefusal,
    fenced: bool,
    requests: Arc<AtomicU64>,
}

impl SiteAnswerRefusalService {
    fn fence(&self) {
        use crate::agent_grants::AgentGrantStorage;

        // The card must have grant choices before the store becomes fenced.
        if self.fenced {
            std::fs::write(
                self.storage.path().with_extension("json.pending"),
                b"corrupt marker",
            )
            .unwrap();
            assert!(self.storage.load().is_err());
        }
    }
}

impl CingulateOpener for SiteAnswerRefusalService {
    fn open<'a>(
        &'a self,
        _live: &'a crate::cingulate_client::live_call::LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            if self.ending != AnswerRefusal::Unrecognized {
                self.fence();
            }
            Ok(Box::new(self.clone()) as Box<dyn CingulateRoute>)
        })
    }
}

impl CingulateRoute for SiteAnswerRefusalService {
    fn features(&self) -> Option<crate::cingulate_client::features::CingulateFeatures> {
        Some(crate::cingulate_client::features::CingulateFeatures {
            card_picks: self.ending == AnswerRefusal::Lost,
            ..Default::default()
        })
    }

    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            assert!(
                self.ending == AnswerRefusal::Unrecognized
                    || (self.ending == AnswerRefusal::LegacyLost && !self.fenced),
                "unexpected {method} for {:?}, fenced={}",
                self.ending,
                self.fenced,
            );
            match method {
                wire::CONSENT_REQUEST => {
                    self.requests.fetch_add(1, Ordering::Relaxed);
                    Ok(json!({"elicitation_id":"el_site"}))
                }
                wire::CONSENT_AWAIT => {
                    let choice = if self.ending == AnswerRefusal::Unrecognized {
                        self.fence();
                        "not-an-offered-choice"
                    } else {
                        SITE_DENY
                    };
                    Ok(
                        json!({"elicitation_id":params["elicitation_id"],"state":"answered",
                        "answered_choice_id":choice}),
                    )
                }
                _ => panic!("the site card made an unexpected call: {method}"),
            }
        })
    }
}

#[tokio::test]
async fn user_browser_fence_on_open_prevents_consent_request() {
    use crate::cingulate_client::Reply;

    let service = ScriptedCingulate::new().advertise_answer_uptime();
    service.then(wire::CONSENT_REQUEST, Reply::Transport);
    let (_scratch, store) = crate::agent_grants::fenced_fixture::store_fenced_on_open(&service);
    let fixture = Fixture::with_agent_grants(Some(Arc::new(service.clone())), Some(store));

    let (reply, _) = fixture
        .call(1, ask(1, json!([]), "https://example.com"), "")
        .await;
    assert_eq!(service.opens(), 1);
    assert!(
        service.methods().is_empty(),
        "sent consent calls: {:?}",
        service.methods()
    );
    assert_eq!(reply["reason"], "consent_unavailable", "{reply}");
    assert_eq!(
        reply["remedy"],
        crate::agent_grants::PENDING_GRANT_RECOVERY_REMEDY,
        "{reply}"
    );
}

#[tokio::test]
async fn user_site_consent_refusal_reports_pending_recovery() {
    use crate::agent_grants::{
        FilesystemAgentGrantStorage, LegacyGrantStores, AGENT_GRANT_STORE_FILE,
        PENDING_GRANT_RECOVERY_REMEDY,
    };

    let scratch = cortexkit_test_support::ScratchDir::new("user-site-recovery");
    let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
    std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
    let store = AgentGrants::open(
        Arc::new(
            FilesystemAgentGrantStorage::new(&path)
                .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
        ),
        &LegacyGrantStores::beside(&path),
        Some("test-machine".into()),
    );
    let fixture = Fixture::with_agent_grants(None, Some(Arc::new(store)));
    bind_probe_head(&fixture).await;
    let (reply, cards) = fixture
        .call(
            PROBE_CHANNEL,
            ask(1, json!([]), "https://example.com"),
            "deny",
        )
        .await;
    assert_eq!(reply["reason"], "grant_store_unavailable", "{reply}");
    assert_eq!(reply["remedy"], PENDING_GRANT_RECOVERY_REMEDY, "{reply}");
    assert!(cards.is_empty());
}

#[tokio::test]
async fn fenced_user_browser_flow_and_resume_report_recovery_only_while_fenced() {
    use crate::agent_grants::{
        FilesystemAgentGrantStorage, LegacyGrantStores, AGENT_GRANT_STORE_FILE,
        PENDING_GRANT_RECOVERY_REMEDY,
    };

    for mode in ["flow", "resume"] {
        for fenced in [false, true] {
            let scratch = cortexkit_test_support::ScratchDir::new("user-site-early-recovery");
            let store =
                if fenced {
                    let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
                    std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
                    AgentGrants::open(
                        Arc::new(FilesystemAgentGrantStorage::new(&path).with_format_floor(
                            cerebellum_core::format_floor::FormatFloor::isolated(),
                        )),
                        &LegacyGrantStores::beside(&path),
                        Some("test-machine".into()),
                    )
                } else {
                    AgentGrants::in_memory(Some("test-machine".into()))
                };
            let store = Arc::new(store);
            assert_eq!(store.pending_recovery_remedy().is_some(), fenced);
            let fixture = Fixture::with_agent_grants(None, Some(Arc::clone(&store)));
            let args = ask(1, json!([]), "https://example.com");
            let before_cards = fixture.site.cards.lock().unwrap().len();

            let reply = if mode == "flow" {
                let mut facts = fixture.planes.routes.get(1, 1).unwrap();
                facts.flow_id = Some("flow".into());
                facts.acts_as_agent = true;
                fixture.planes.routes.insert(1, 1, facts);
                fixture.call(1, args, "deny").await.0
            } else {
                let mut args = args;
                let fields = args.as_object_mut().unwrap();
                fields.remove("browser");
                fields.remove("action");
                let facts = fixture.planes.routes.get(1, 1).unwrap();
                let registration = fixture.planes.cancellations.register((1, 1, 90));
                let (writer, _replies) = tokio::sync::mpsc::channel(1);
                let reply = crate::browser_held::with_context(
                    Some(crate::browser_held::resume_context_for_test()),
                    crate::user_browser::serve(
                        fixture.planes.as_ref(),
                        &facts,
                        &writer,
                        (1, 1, 90),
                        Route {
                            channel: 1,
                            epoch: 1,
                        },
                        "open_grant",
                        &args,
                    ),
                )
                .await;
                drop(registration);
                reply
            };
            assert_eq!(reply["reason"], "consent_unavailable", "{mode}: {reply}");
            assert_eq!(reply["input_dispatched"], false, "{mode}: {reply}");
            assert_eq!(
                fixture.site.cards.lock().unwrap().len(),
                before_cards,
                "{mode}: an early return raised a card"
            );
            if fenced {
                assert_eq!(
                    reply["remedy"], PENDING_GRANT_RECOVERY_REMEDY,
                    "{mode}: {reply}"
                );
            } else {
                assert!(
                    reply.get("remedy").is_none(),
                    "{mode}: unfenced reply changed: {reply}"
                );
                let mut reply = reply;
                let before = serde_json::to_vec(&reply).unwrap();
                assert!(!crate::browser::apply_pending_grant_recovery_remedy(
                    &mut reply, &store
                ));
                assert_eq!(serde_json::to_vec(&reply).unwrap(), before, "{mode}");
            }
        }
    }
}

#[tokio::test]
async fn user_site_upgrade_keeps_id_and_temporary_replacement_expires_on_the_elapsed_clock() {
    // A non-default port keeps Always origin-scoped too: this tests a lifetime
    // replacement of the same subject, which must keep its revocable row id.
    let clock = Arc::new(ManualWallClock::at(999));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into()))
            .with_clock(clock.clone())
            .with_lease_clock(uptime.clone()),
    );
    let fixture = Fixture::with_agent_grants(None, Some(store));
    *fixture.site.clock.lock().unwrap() = Some(clock.clone());
    let (reply, cards) = fixture
        .call(
            1,
            ask(1, json!([]), "https://example.com:8443"),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(cards.len(), 1);
    let first = rows(&fixture).remove(0);
    assert_eq!(first.expires_at_ms, Some(1_801_000));
    assert_eq!(first.max_level, 2);
    assert_eq!(
        cards[0]["options"][0]["label"],
        "Allow on example.com:8443 for up to 30 minutes"
    );
    let (reply, cards) = fixture
        .call(
            1,
            ask(4, json!([]), "https://example.com:8443"),
            "allow_origin_always",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0]["options"][1]["label"],
        "Always allow on example.com:8443"
    );
    // An exact site on an unusual port gets no note about port 443.
    assert_eq!(
        cards[0]["options"][1]["detail"],
        "Full site access: Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check."
    );
    let upgraded = rows(&fixture);
    assert_eq!(upgraded.len(), 1);
    assert_eq!(upgraded[0].id, first.id);
    assert_eq!(upgraded[0].browser_target, Some(BrowserTarget::UserBrowser));
    assert_eq!(upgraded[0].expires_at_ms, None);
    assert_eq!(upgraded[0].max_level, 4);
    // Shorten the upgraded site's lifetime in place; permanent authority must
    // not remain usable after the replacement's expiry. The wall clock
    // reaching the row's label does not end it; the elapsed clock does.
    let mut replacement = upgraded[0].clone();
    replacement.expires_at_ms = Some(1_801_000);
    fixture
        .planes
        .management
        .agent_grants()
        .seed_grant(replacement, 1000)
        .unwrap();
    let seeded_at = {
        use crate::browser_standing_grants::WallClock as _;
        clock.now_ms()
    };
    clock.advance_ms(1_801_000 - seeded_at);
    let (reply, cards) = fixture
        .call(1, ask(1, json!([]), "https://example.com:8443"), "deny")
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(cards.is_empty());
    uptime.advance_ms(1_801_000 - seeded_at);
    let (reply, cards) = fixture
        .call(1, ask(1, json!([]), "https://example.com:8443"), "deny")
        .await;
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert_eq!(cards.len(), 1);
    assert!(rows(&fixture).is_empty());
}

/// A turn-stop ends a held site card's ability to grant, even when Cingulate
/// cannot confirm the withdrawal or reports that the person had already
/// answered: the answer that reaches a later drain is acknowledged, and no
/// grant row is created from it.
#[tokio::test]
async fn a_cancelled_site_card_never_grants_whatever_the_withdrawal_says() {
    for withdrawal_reports_answer in [false, true] {
        let script = ScriptedCingulate::new().accept_execution_reports();
        let fixture = Fixture::scripted(&script);
        let tab = fixture.claim(1).await;
        script
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":"el_site_stop"})),
            )
            .then(wire::CONSENT_AWAIT, Reply::Hang);
        let started = fixture.start(1, snapshot_args(&tab), "");
        until(|| script.methods().len() == 2).await;
        let store = fixture.planes.management.agent_grants();
        let answered = super::website_reader::answer_accepted(
            store,
            "el_site_stop",
            "allow_30m",
            Some(store.now_ms()),
        );
        script.then(
            wire::CONSENT_WITHDRAW,
            if withdrawal_reports_answer {
                Reply::Result(answered.clone())
            } else {
                Reply::Transport
            },
        );
        fixture
            .planes
            .cancellations
            .get((1, 1, started.corr))
            .unwrap()
            .cancel();
        let reply = fixture.finish(started).await;
        assert_eq!(
            reply,
            json!({"browser":"user", "outcome":"cancelled", "input_dispatched":false})
        );
        let card = fixture.planes.consent.raised("el_site_stop").unwrap();
        assert!(!card.lifecycle.deferred_use);
        assert_eq!(card.lifecycle.user_browser_grant, None);
        assert_eq!(
            fixture
                .planes
                .consent
                .open_card_for(&this_session(), &card.subject),
            None,
            "a later call must not join the cancelled card"
        );

        script
            .then(wire::CONSENT_GET, Reply::Result(answered.clone()))
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[answered],"cursor":1})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
        let status = fixture
            .finish(fixture.start_arbitrated(json!({"browser":"user","action":"status"})))
            .await;
        assert_eq!(status["outcome"], "ok", "{status}");
        assert!(
            script.methods().iter().any(|m| m == wire::CONSENT_ACK),
            "the issued answer is acknowledged"
        );
        assert!(rows(&fixture).is_empty(), "a cancelled card granted access");
    }
}

/// A late 30-minute answer keeps the 30 minutes the person was offered: they
/// run from the answer, not from the later call that drains it, and an answer
/// whose 30 minutes have already passed settles without granting.
#[tokio::test]
async fn a_late_thirty_minute_answer_keeps_its_original_deadline() {
    const MINUTE: u64 = 60 * 1000;
    let now = 10_000_000 * MINUTE;
    for (answered_ago, expires) in [(20, Some(now + 10 * MINUTE)), (31, None)] {
        let clock = Arc::new(ManualWallClock::at(now));
        let uptime = crate::agent_grants::TestWebsiteClock::new();
        let store = Arc::new(
            AgentGrants::in_memory(Some("test-machine".into()))
                .with_clock(clock)
                .with_lease_clock(uptime.clone()),
        );
        let script = ScriptedCingulate::new()
            .accept_execution_reports()
            .advertise_answer_uptime();
        let fixture = Fixture::with_agent_grants(Some(Arc::new(Arc::clone(&script))), Some(store));
        let tab = fixture.claim(1).await;
        script
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":"el_late_site"})),
            )
            .then(
                wire::CONSENT_AWAIT,
                Reply::Result(json!({"elicitation_id":"el_late_site","state":"pending"})),
            )
            .then(
                wire::CONSENT_DETACH,
                Reply::Result(
                    json!({"elicitation_id":"el_late_site","state":"pending","detached":true}),
                ),
            );
        let reply = fixture
            .finish(fixture.start_arbitrated(snapshot_args(&tab)))
            .await;
        assert_eq!(reply["outcome"], "consent_pending", "{reply}");
        // Accepted on this computer just after the card was raised; the
        // answer is delivered `answered_ago` elapsed minutes later. Only the
        // elapsed clock measures the 30 minutes.
        let accepted = fixture
            .planes
            .management
            .agent_grants()
            .accepted_uptime_ms();
        uptime.advance_ms(answered_ago * MINUTE);
        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[{"elicitation_id":"el_late_site",
                    "state":"answered","answered_choice_id":"allow_30m",
                    "answered_at_ms": now - answered_ago * MINUTE,
                    "answered_uptime_ms": accepted}],"cursor":1})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
        let status = fixture
            .finish(fixture.start_arbitrated(json!({"browser":"user","action":"status"})))
            .await;
        assert_eq!(status["outcome"], "ok", "{status}");
        assert!(
            script.methods().iter().any(|m| m == wire::CONSENT_ACK),
            "answered {answered_ago} minutes ago: the answer is acknowledged"
        );
        let granted = rows(&fixture);
        assert_eq!(
            granted
                .iter()
                .map(|row| row.expires_at_ms)
                .collect::<Vec<_>>(),
            expires.map(Some).into_iter().collect::<Vec<_>>(),
            "answered {answered_ago} minutes ago"
        );
    }
}

async fn late_site_answer(choice: &str, tier: u8) -> Fixture {
    late_site_answer_with_hazards(choice, tier, json!([]))
        .await
        .0
}

async fn late_site_answer_with_hazards(
    choice: &str,
    tier: u8,
    hazards: Value,
) -> (Fixture, Arc<ScriptedCingulate>) {
    let script = ScriptedCingulate::new().accept_execution_reports();
    let fixture = Fixture::scripted(&script);
    apply_detached_site_answer(&fixture, &script, choice, tier, hazards).await;
    (fixture, script)
}

async fn apply_detached_site_answer(
    fixture: &Fixture,
    script: &Arc<ScriptedCingulate>,
    choice: &str,
    tier: u8,
    hazards: Value,
) -> Value {
    fixture.state.lock().unwrap().top_level_only = true;
    let args = if tier == 1 {
        let tab = fixture.claim(1).await;
        snapshot_args(&tab)
    } else {
        ask(tier, hazards, "https://example.com")
    };
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"el_late_site"})),
        )
        .then(
            wire::CONSENT_AWAIT,
            Reply::Result(json!({"elicitation_id":"el_late_site","state":"pending"})),
        )
        .then(
            wire::CONSENT_DETACH,
            Reply::Result(
                json!({"elicitation_id":"el_late_site","state":"pending","detached":true}),
            ),
        );
    let reply = fixture.finish(fixture.start_arbitrated(args.clone())).await;
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    assert!(rows(fixture).is_empty());
    // The observer may be replaced while consent is detached. The retry's new
    // read, not a pre-card observation, must authorize the following input.
    fixture.state.lock().unwrap().observer_continuity += 1;
    let store = fixture.planes.management.agent_grants();
    let answered_at = store.now_ms();
    let answer =
        super::website_reader::answer_accepted(store, "el_late_site", choice, Some(answered_at));
    script.advertise_answer_uptime();
    script
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[answer],"cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
    // Status does not retry the original demand. Its admitted-call drain must
    // nevertheless make the durable answer available to subsequent actions.
    let status = fixture
        .finish(fixture.start_arbitrated(json!({"browser":"user","action":"status"})))
        .await;
    assert_eq!(status["outcome"], "ok", "{status}");
    assert_eq!(
        script
            .methods()
            .iter()
            .filter(|m| m.as_str() == wire::CONSENT_REQUEST)
            .count(),
        1
    );
    args
}

#[tokio::test(start_paused = true)]
async fn detached_all_sites_answer_cannot_renew_or_restore_a_revoked_row() {
    for (choice, revoke_first) in [
        ("allow_all_sites_30m", false),
        ("allow_all_sites_30m", true),
        ("allow_all_sites_always", false),
        ("allow_all_sites_always", true),
    ] {
        let script = ScriptedCingulate::new().accept_execution_reports();
        let clock = Arc::new(ManualWallClock::at(crate::wall_clock_ms()));
        let store = Arc::new(
            AgentGrants::in_memory(Some("test-machine".into()))
                .with_clock(clock.clone())
                .with_test_website_clock(),
        );
        let fixture =
            Fixture::with_agent_grants(Some(Arc::new(script.clone())), Some(store.clone()));
        fixture
            .planes
            .approvals
            .write()
            .unwrap()
            .user_browser_all_sites = true;
        // A public peer is only known for a committed document. Ask from a
        // snapshot, not open_grant, which explicitly asks for one site.
        fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
        let args = apply_detached_site_answer(&fixture, &script, choice, 1, json!([])).await;
        let before = rows(&fixture);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].subject, GrantSubject::AllSites);
        let requested = store.now_ms() + 1;
        if revoke_first {
            assert_eq!(
                crate::permissions::revoke(
                    &fixture.planes,
                    &before[0].id,
                    Some(requested),
                    crate::email_rules::DenialCheck::Absent,
                )
                .await
                .unwrap()
                .0,
                crate::permissions::RevokeOutcome::Revoked
            );
        }
        clock.advance_ms(11);
        let bus = crate::grant_revokes::tests::offline(&fixture.planes);
        script
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":"el_new_site"})),
            )
            .then(
                wire::CONSENT_AWAIT,
                Reply::Result(json!({"elicitation_id":"el_new_site","state":"pending"})),
            )
            .then(
                wire::CONSENT_DETACH,
                Reply::Result(
                    json!({"elicitation_id":"el_new_site","state":"pending","detached":true}),
                ),
            );
        let reply = fixture.finish(fixture.start_arbitrated(args)).await;
        // Inspect the store before the reply: using the cached answer as fresh
        // either renews the timestamp or recreates the withdrawn grant.
        assert_eq!(
            rows(&fixture),
            if revoke_first { vec![] } else { before },
            "{choice}: {reply}"
        );
        assert_eq!(reply["outcome"], "consent_pending", "{choice}: {reply}");
        assert_eq!(reply["ask_id"], "el_new_site", "{choice}: {reply}");
        bus.abort();
    }
}

async fn consent_scope_question(replies: &mut mpsc::Receiver<Frame>) -> Frame {
    let question = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .expect("scope describe is bounded")
        .expect("scope describe request");
    assert_eq!(question.header.ty, subc_protocol::FrameType::Request);
    assert_eq!(question.header.channel, 0);
    let body: Value = serde_json::from_slice(&question.body).unwrap();
    assert_eq!(body["op"], "scope.describe");
    assert_eq!(body["ref"], "card-tests");
    assert_eq!(body["owner"]["module_id"], "prefrontal");
    question
}

async fn answer_consent_scope(
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    question: &Frame,
    ty: subc_protocol::FrameType,
    answer: Value,
) {
    let frame = Frame::build(
        ty,
        crate::control_flags(),
        0,
        0,
        question.header.corr,
        serde_json::to_vec(&answer).unwrap(),
    )
    .unwrap();
    crate::handle_frame_for_test(frame, writer, planes)
        .await
        .unwrap();
}

async fn wait_for_consent_session_end(planes: &Planes) {
    tokio::time::timeout(HANG_GUARD, async {
        while !planes
            .consent
            .raised("el_late_site")
            .unwrap()
            .lifecycle
            .ended
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("confirmed session end is recorded");
}

#[tokio::test]
async fn route_goodbye_waits_for_confirmed_session_end_without_revoking_the_saved_site_grant() {
    use crate::cingulate_client::wire::{Execution, ExecutionReason};
    let (fixture, script) = late_site_answer_with_hazards(
        "allow_origin_always",
        3,
        json!(["unverified_form_contents"]),
    )
    .await;
    let granted = rows(&fixture);
    let mut planes = (*fixture.planes).clone();
    planes.scopes = Arc::new(crate::scope_watch::ScopeRevocation::with_intervals(
        Duration::from_millis(10),
        HANG_GUARD,
    ));
    let (writer, mut replies) = mpsc::channel(8);
    for channel in [1, 2] {
        let goodbye = Frame::build(
            subc_protocol::FrameType::Goodbye,
            crate::control_flags(),
            channel,
            1,
            0,
            vec![],
        )
        .unwrap();
        crate::handle_frame_for_test(goodbye, &writer, &planes)
            .await
            .unwrap();
        assert!(planes.routes.get(channel, 1).is_none());
    }
    let question = consent_scope_question(&mut replies).await;
    assert_eq!(
        planes
            .consent
            .raised("el_late_site")
            .unwrap()
            .lifecycle
            .final_report,
        None
    );
    answer_consent_scope(
        &planes,
        &writer,
        &question,
        subc_protocol::FrameType::Error,
        json!({"code":"unavailable","message":"try again"}),
    )
    .await;
    let question = consent_scope_question(&mut replies).await;
    assert_eq!(
        planes
            .consent
            .raised("el_late_site")
            .unwrap()
            .lifecycle
            .final_report,
        None
    );
    assert_eq!(rows(&fixture), granted);
    answer_consent_scope(
        &planes,
        &writer,
        &question,
        subc_protocol::FrameType::Response,
        json!({"op":"scope.describe","status":"ended","scope_epoch":1,
            "daemon_incarnation":"test","owner_synced":true,"owner_configured":true}),
    )
    .await;
    wait_for_consent_session_end(&planes).await;
    let card = planes.consent.raised("el_late_site").unwrap();
    let report = card.lifecycle.final_report.unwrap();
    assert_eq!(report.execution, Execution::ApprovedNotExecuted);
    assert_eq!(report.reason, Some(ExecutionReason::SessionEnded));
    assert!(!card.lifecycle.dispatch_started);
    assert_eq!(rows(&fixture), granted);

    let frame = tool_frame(3, 1, json!({"browser":"user","action":"status"}));
    crate::install_test_bind(&planes.routes, &frame);
    let mut stamp = crate::computer_grants::tests::stamp("next-agent");
    stamp.scope_ref = "next-session".into();
    let facts = planes.routes.get(3, 1).unwrap().with_scope(Some(stamp));
    planes.routes.insert(3, 1, facts);
    script.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
        option_group: true,
        single_use: false,
        no_expiry: true,
        secret_use_approval: true,
        card_picks: false,
        card_presence: false,
        transient_preview_once: false,
        option_presence: false,
        deny_revoke_check: false,
        answer_uptime: false,
        card_check_setting: false,
        permissions_sign: false,
        option_grant: false,
    }));
    fixture
        .call(3, json!({"browser":"user","action":"status"}), "")
        .await;
    let reports: Vec<_> = script
        .calls()
        .into_iter()
        .filter(|(method, _)| method == wire::CONSENT_REPORT_EXECUTION)
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].1["execution"], "approved_not_executed");
    assert_eq!(reports[0].1["reason"], "session_ended");
    assert_eq!(rows(&fixture), granted);
}

#[tokio::test]
async fn restarted_consent_desk_waits_for_scope_evidence_before_settling_an_unused_grant() {
    use crate::cingulate_client::desk::ConsentDesk;
    use crate::cingulate_client::wire::{Execution, ExecutionReason};
    let (fixture, script) = late_site_answer_with_hazards(
        "allow_origin_always",
        3,
        json!(["unverified_form_contents"]),
    )
    .await;
    let granted = rows(&fixture);
    let mut recovered = (*fixture.planes).clone();
    recovered.consent = Arc::new(ConsentDesk::with_store(
        Arc::new(script.clone()),
        Arc::new(FileRegistryStore::new(
            fixture.registry.join("registry.json"),
        )),
    ));
    recovered.routes = Arc::new(crate::RouteBindings::default());
    recovered.scopes = Arc::new(crate::scope_watch::ScopeRevocation::with_intervals(
        Duration::from_millis(10),
        HANG_GUARD,
    ));
    let (writer, mut replies) = mpsc::channel(8);
    recovered.scopes.control.connect(&writer);
    crate::watch_retained_consent_scopes(&recovered, &writer);
    // Starting recovery twice must share the same watcher, not two describes.
    crate::watch_retained_consent_scopes(&recovered, &writer);
    for (ty, answer) in [
        (
            subc_protocol::FrameType::Response,
            json!({"op":"scope.describe","status":"not_live",
            "daemon_incarnation":"restarted","owner_synced":false,"owner_configured":true}),
        ),
        (
            subc_protocol::FrameType::Error,
            json!({"code":"unavailable","message":"try again"}),
        ),
        (
            subc_protocol::FrameType::Response,
            json!({"op":"scope.describe","status":"live","scope_epoch":1,
            "daemon_incarnation":"restarted","owner_synced":true,"owner_configured":true}),
        ),
    ] {
        let question = consent_scope_question(&mut replies).await;
        assert_eq!(recovered.scopes.control.outstanding(), 1);
        assert_eq!(
            recovered
                .consent
                .raised("el_late_site")
                .unwrap()
                .lifecycle
                .final_report,
            None
        );
        assert_eq!(rows(&fixture), granted);
        answer_consent_scope(&recovered, &writer, &question, ty, answer).await;
    }
    let question = consent_scope_question(&mut replies).await;
    assert_eq!(
        recovered
            .consent
            .raised("el_late_site")
            .unwrap()
            .lifecycle
            .final_report,
        None
    );
    answer_consent_scope(
        &recovered,
        &writer,
        &question,
        subc_protocol::FrameType::Response,
        json!({"op":"scope.describe","status":"ended","scope_epoch":1,
            "daemon_incarnation":"restarted","owner_synced":true,"owner_configured":true}),
    )
    .await;
    wait_for_consent_session_end(&recovered).await;
    let report = recovered
        .consent
        .raised("el_late_site")
        .unwrap()
        .lifecycle
        .final_report
        .unwrap();
    assert_eq!(report.execution, Execution::ApprovedNotExecuted);
    assert_eq!(report.reason, Some(ExecutionReason::SessionEnded));
    assert_eq!(rows(&fixture), granted);
}

#[tokio::test]
async fn retrying_open_grant_does_not_report_the_saved_permission_as_executed() {
    for choice in ["allow_30m", "allow_origin_always"] {
        let hazards = json!(["unverified_form_contents"]);
        let (fixture, script) = late_site_answer_with_hazards(choice, 3, hazards.clone()).await;
        let granted = rows(&fixture);
        assert_eq!(granted.len(), 1);
        assert_eq!(granted[0].max_level, 4);
        assert_eq!(granted[0].hazards, HazardClass::ALL);
        assert_eq!(granted[0].expires_at_ms.is_some(), choice == "allow_30m");
        let reply = fixture
            .finish(fixture.start_arbitrated(ask(3, hazards, "https://example.com")))
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(reply["input_dispatched"], false);
        let card = fixture.planes.consent.raised("el_late_site").unwrap();
        assert_eq!(card.lifecycle.final_report, None);
        assert!(!card.lifecycle.dispatch_started);
        assert_eq!(rows(&fixture), granted);
        assert!(!script
            .methods()
            .iter()
            .any(|m| m == wire::CONSENT_REPORT_EXECUTION));
    }
}

#[tokio::test]
async fn late_site_approval_waits_for_retry_before_reporting_execution() {
    assert_late_site_approval_waits_for_retry(false).await;
}

#[tokio::test]
async fn late_durable_site_approval_waits_for_retry_before_reporting_execution() {
    assert_late_site_approval_waits_for_retry(true).await;
}

async fn assert_late_site_approval_waits_for_retry(legacy: bool) {
    use crate::cingulate_client::wire::Execution;

    for choice in ["allow_30m", "allow_origin_always"] {
        let legacy_hazards = BTreeSet::from([HazardClass::UnverifiedFormContents]);
        let (fixture, script) = if legacy {
            let (store, _) = website_reader::store_at(crate::wall_clock_ms());
            let script = ScriptedCingulate::new().accept_execution_reports();
            let card = website_reader::legacy_card(
                "el_late_site",
                "https://example.com",
                Severity::new(3, false, false),
                legacy_hazards.clone(),
                &["allow_30m", "allow_origin_always"],
            );
            let fixture = website_reader::detach_offers(&store, &[card], Some(&script)).await;
            let answer = website_reader::answer_accepted(
                &store,
                "el_late_site",
                choice,
                Some(store.now_ms()),
            );
            script.advertise_answer_uptime();
            script
                .then(
                    wire::CONSENT_ANSWERS,
                    Reply::Result(json!({"records":[answer],"cursor":1})),
                )
                .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
            let status = fixture
                .finish(fixture.start_arbitrated(json!({"browser":"user","action":"status"})))
                .await;
            assert_eq!(status["outcome"], "ok", "{status}");
            (fixture, script)
        } else {
            late_site_answer_with_hazards(choice, 3, json!([])).await
        };
        let granted = rows(&fixture);
        assert_eq!(granted.len(), 1);
        assert_eq!(granted[0].max_level, 3);
        assert_eq!(granted[0].card_ref.as_deref(), Some("el_late_site"));
        if legacy {
            assert_eq!(granted[0].hazards, Vec::from_iter(legacy_hazards));
        } else {
            assert!(granted[0].hazards.is_empty());
        }
        let card = fixture.planes.consent.raised("el_late_site").unwrap();
        assert!(card.applied && card.lifecycle.acked && card.lifecycle.deferred_use);
        assert!(!card.lifecycle.approval_taken && !card.lifecycle.dispatch_started);
        assert_eq!(card.lifecycle.final_report, None, "{choice}");
        assert!(!script
            .methods()
            .iter()
            .any(|m| m == wire::CONSENT_REPORT_EXECUTION));

        fixture.state.lock().unwrap().submit_button = true;
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "").await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        script
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":"el_stronger"})),
            )
            .then(
                wire::CONSENT_AWAIT,
                Reply::Result(json!({"elicitation_id":"el_stronger","state":"pending"})),
            )
            .then(
                wire::CONSENT_DETACH,
                Reply::Result(
                    json!({"elicitation_id":"el_stronger","state":"pending","detached":true}),
                ),
            );
        let reply = fixture
            .finish(fixture.start_arbitrated(click(&tab, &snapshot, &reference(&snapshot, "Go"))))
            .await;
        assert_eq!(reply["outcome"], "consent_pending", "{reply}");
        assert_eq!(reply["input_dispatched"], false);
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
        let stronger = script
            .calls()
            .into_iter()
            .rfind(|(method, _)| method == wire::CONSENT_REQUEST)
            .unwrap()
            .1;
        assert_eq!(stronger["scope"]["severity_tier"], 4);
        let card = fixture.planes.consent.raised("el_late_site").unwrap();
        assert!(!card.lifecycle.dispatch_started);
        assert_eq!(
            card.lifecycle.final_report, None,
            "pending another permission is not a refusal of {choice}"
        );

        // A later ordinary click can use the saved grant without the stronger
        // permission. The earlier attempt classified its target but sent no input.
        fixture.state.lock().unwrap().submit_button = false;
        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[],"cursor":2})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":2})));
        let (snapshot, _) = fixture.snapshot(1, &tab, "").await;
        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[],"cursor":2})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":2})));
        let reply = fixture
            .finish(fixture.start_arbitrated(click(&tab, &snapshot, &reference(&snapshot, "Go"))))
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert!(!fixture.state.lock().unwrap().inputs.is_empty());
        let card = fixture.planes.consent.raised("el_late_site").unwrap();
        assert!(card.lifecycle.dispatch_started);
        assert_eq!(
            card.lifecycle.final_report.unwrap().execution,
            Execution::Executed
        );

        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[],"cursor":2})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":2})));
        fixture
            .call(1, json!({"browser":"user","action":"status"}), "")
            .await;
        let reports: Vec<_> = script
            .calls()
            .into_iter()
            .filter(|(method, _)| method == wire::CONSENT_REPORT_EXECUTION)
            .collect();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].1["execution"], "executed");
        assert!(reports[0].1.get("reason").is_none());
    }
}

#[tokio::test]
async fn late_read_site_answer_covers_click_without_another_card() {
    let fixture = late_site_answer("allow_30m", 1).await;
    let granted = rows(&fixture);
    assert_eq!(granted.len(), 1);
    assert_eq!(granted[0].max_level, 2);
    assert_eq!(granted[0].card_ref.as_deref(), Some("el_late_site"));
    assert_eq!(granted[0].browser_target, Some(BrowserTarget::UserBrowser));
    assert_eq!(
        granted[0].expires_at_ms,
        Some(granted[0].granted_at_ms + 1_800_000)
    );
    let tab = fixture.claim(1).await;
    let (snapshot, cards) = fixture.snapshot(1, &tab, "").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(cards.is_empty());
    let (clicked, cards) = fixture.call(1, json!({"browser":"user","action":"click","tab":tab,"ref":reference(&snapshot, "Go"),"snapshot_id":snapshot["snapshot_id"],"intent":"click fixture","severity":{"tier":2,"credential":false,"financial":false}}), "").await;
    assert_eq!(clicked["outcome"], "ok", "{clicked}");
    assert!(cards.is_empty());
    assert!(fixture
        .planes
        .consent
        .take_single_use_approval(
            &this_session(),
            &fixture
                .planes
                .consent
                .raised("el_late_site")
                .unwrap()
                .subject
        )
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn user_browser_snapshot_waits_for_drain_or_raises_a_new_site_card() {
    for recover in [false, true] {
        let fixture = Fixture::new();
        fixture.state.lock().unwrap().top_level_only = true;
        let tab = fixture.claim(1).await;
        let (first, cards) = fixture.snapshot(1, &tab, "allow_30m").await;
        assert_eq!(first["outcome"], "ok", "{first}");
        assert_eq!(cards.len(), 1);
        let reader = if recover {
            crate::grant_revokes::tests::recovering(&fixture.planes)
        } else {
            crate::grant_revokes::tests::offline(&fixture.planes)
        };
        let start = tokio::time::Instant::now();
        let (second, cards) = fixture.snapshot(1, &tab, "allow_30m").await;
        assert_eq!(second["outcome"], "ok", "{second}");
        assert_eq!(cards.len(), usize::from(!recover));
        if recover {
            assert!(start.elapsed() < std::time::Duration::from_secs(2));
        } else {
            assert!(start.elapsed() >= std::time::Duration::from_secs(2));
        }
        reader.abort();
    }
}

#[tokio::test]
async fn late_always_read_answer_grants_ordinary_site_use() {
    let fixture = late_site_answer("allow_origin_always", 1).await;
    let granted = rows(&fixture);
    assert_eq!(granted.len(), 1);
    assert_eq!(granted[0].expires_at_ms, None);
    assert_eq!(granted[0].max_level, 2);
    let holder = &granted[0].holder;
    assert!(fixture
        .planes
        .management
        .agent_grants()
        .authorize(
            holder,
            crate::agent_grants::GrantDemand::Browser {
                target: BrowserTarget::UserBrowser,
                origin: "https://example.com".into(),
                severity: Severity::new(2, false, false),
                hazards: BTreeSet::new(),
            }
        )
        .is_some());
    let tab = fixture.claim(1).await;
    let (snapshot, cards) = fixture.snapshot(1, &tab, "").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(cards.is_empty());
}

#[tokio::test]
async fn by_level_browse_covers_ordinary_clicks_and_edit_covers_typing() {
    for decision in ["allow_30m", "allow_origin_always"] {
        let fixture = Fixture::new();
        fixture.state.lock().unwrap().top_level_only = true;
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, decision).await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        assert_eq!(cards.len(), 1);
        assert_eq!(rows(&fixture)[0].max_level, 2);
        assert_eq!(cards[0]["scope"]["severity_tier"], 2);
        assert_eq!(
            cards[0]["options"][0]["label"],
            "Allow on example.com for up to 30 minutes"
        );
        assert_eq!(
            cards[0]["options"][0]["detail"],
            "Browse: Read pages and click ordinary links and buttons. Ends early if Browser and Computer Use restarts."
        );
        let ordinary_click = click(&tab, &snapshot, &reference(&snapshot, "Go"));
        let (clicked, cards) = fixture.call(1, ordinary_click.clone(), "deny").await;
        assert_eq!(clicked["outcome"], "ok", "{clicked}");
        assert!(cards.is_empty());

        let mut reversible_click = ordinary_click;
        reversible_click["severity"]["tier"] = json!(3);
        let (clicked, cards) = fixture.call(1, reversible_click, decision).await;
        assert_eq!(clicked["outcome"], "ok", "{clicked}");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["prompt"], "Your Chrome: increase access to Edit?");
        assert_eq!(cards[0]["scope"]["severity_tier"], 3);
        assert_eq!(rows(&fixture).len(), 1);
        assert_eq!(rows(&fixture)[0].max_level, 3);
        let (page, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(page["outcome"], "ok", "{page}");
        assert!(cards.is_empty());
        let (typed, cards) = fixture.call(1, json!({"browser":"user","action":"type","tab":tab,"ref":reference(&page, "Message"),"text":"ordinary site use","clear_first":true}), "deny").await;
        assert_eq!(typed["outcome"], "ok", "{typed}");
        assert!(cards.is_empty());
    }
}

#[tokio::test]
async fn ordinary_form_fill_needs_edit_not_an_always_browse_answer() {
    let fixture = Fixture::new();
    put_message_in_form(&fixture);
    let tab = fixture.claim(1).await;
    let (snapshot, cards) = fixture.snapshot(1, &tab, "allow_origin_always").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["scope"]["severity_tier"], 2);
    assert_eq!(cards[0]["scope"]["hazards"], json!([]));

    let fill = json!({
        "browser":"user","action":"type","tab":tab,
        "ref":reference(&snapshot, "Message"),"text":"A message","clear_first":true
    });
    let (refused, cards) = fixture.call(1, fill.clone(), "deny").await;
    assert_eq!(refused["reason"], "consent_declined", "{refused}");
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["scope"]["severity_tier"], 3);
    assert!(fixture.state.lock().unwrap().inputs.is_empty());

    let (typed, cards) = fixture.call(1, fill, "allow_origin_always").await;
    assert_eq!(typed["outcome"], "ok", "{typed}");
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["scope"]["severity_tier"], 3);
    assert_eq!(fixture.state.lock().unwrap().inputs, CLEARED_TYPING);
}

fn put_message_in_form(fixture: &Fixture) {
    {
        let mut state = fixture.state.lock().unwrap();
        state.top_level_only = true;
        let mut capture = dom(false, false, false, false);
        capture["nodes"][3]["parentId"] = json!(7);
        capture["nodes"].as_array_mut().unwrap().push(json!({
            "nodeId":7,"parentId":2,"backendNodeId":7,"nodeType":1,
            "nodeName":"FORM","localName":"form","attributes":[]
        }));
        state.dom_override = Some(capture);
    }
}

#[tokio::test]
async fn ordinary_form_fill_needs_no_card_after_legacy_always_read_answer() {
    let (store, _) = website_reader::store_at(website_reader::T);
    let card = website_reader::legacy_card(
        "el_legacy_read",
        "https://example.com",
        Severity::new(1, false, false),
        BTreeSet::new(),
        &["allow_30m", "allow_origin_always"],
    );
    let fixture = website_reader::detach_offers(&store, &[card], None).await;
    website_reader::drain(
        &fixture,
        vec![website_reader::answer(
            "el_legacy_read",
            "allow_origin_always",
            Some(store.now_ms()),
        )],
    )
    .await;
    assert_eq!(rows(&fixture)[0].max_level, 3);
    assert!(rows(&fixture)[0].hazards.is_empty());
    put_message_in_form(&fixture);
    let tab = fixture.claim(1).await;
    let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(cards.is_empty());

    let (typed, cards) = fixture
        .call(
            1,
            json!({
                "browser":"user","action":"type","tab":tab,
                "ref":reference(&snapshot, "Message"),"text":"A message","clear_first":true
            }),
            "deny",
        )
        .await;
    assert_eq!(typed["outcome"], "ok", "{typed}");
    assert!(cards.is_empty());
    assert_eq!(fixture.state.lock().unwrap().inputs, CLEARED_TYPING);
}

#[tokio::test]
async fn financial_submit_declared_by_caller_needs_only_one_site_card() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().top_level_only = true;
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_origin_always").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");

    // A script-driven payment button need not look like a form submit in HTML.
    // The caller can still declare the financial risk of activating it.
    let mut submit = click(&tab, &snapshot, &reference(&snapshot, "Go"));
    submit["intent"] = json!("submit payment");
    submit["severity"] = json!({"tier":3,"credential":false,"financial":true});
    let (first, cards) = fixture.call(1, submit.clone(), "allow_origin_always").await;
    assert_eq!(cards.len(), 1);
    let (retry, repeated_cards) = fixture.call(1, submit, "deny").await;
    assert!(
        repeated_cards.is_empty(),
        "the first always answer did not cover the retry: first={first}, retry={retry}"
    );
    assert_eq!(first["outcome"], "ok", "{first}");
    assert_eq!(retry["outcome"], "ok", "{retry}");
    assert_eq!(retry["input_dispatched"], true);
    assert_eq!(cards[0]["scope"]["hazards"], json!(HazardClass::ALL));
    assert!(rows(&fixture)
        .iter()
        .any(|row| row.max_level == 4 && row.hazards == HazardClass::ALL));
}

#[tokio::test]
async fn ordinary_read_site_grant_still_asks_for_hazards_and_lasting_submits() {
    for (form_submit, hazard) in [
        (false, Some(HazardClass::FinancialFormSubmit)),
        (false, Some(HazardClass::CredentialFormSubmit)),
        (true, None),
    ] {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            state.submit_button = form_submit;
        }
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "allow_30m").await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        assert_eq!(cards.len(), 1);
        let mut action = click(&tab, &snapshot, &reference(&snapshot, "Go"));
        action["severity"]["tier"] = json!(3);
        action["severity"]["financial"] = json!(hazard == Some(HazardClass::FinancialFormSubmit));
        action["severity"]["credential"] = json!(hazard == Some(HazardClass::CredentialFormSubmit));
        let (reply, cards) = fixture.call(1, action, "deny").await;
        assert_eq!(reply["reason"], "consent_declined", "{reply}");
        assert_eq!(cards.len(), 1);
        // A native submit or a sensitive declared risk needs the Full offer.
        assert_eq!(cards[0]["scope"]["severity_tier"], 4);
        assert_eq!(cards[0]["scope"]["hazards"], json!(HazardClass::ALL));
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
        let granted = rows(&fixture);
        assert_eq!(granted.len(), 1);
        assert_eq!(granted[0].max_level, 2);
        for hazard in [
            HazardClass::CredentialFormSubmit,
            HazardClass::FinancialFormSubmit,
        ] {
            assert!(fixture
                .planes
                .management
                .agent_grants()
                .authorize(
                    &granted[0].holder,
                    crate::agent_grants::GrantDemand::Browser {
                        target: BrowserTarget::UserBrowser,
                        origin: "https://example.com".into(),
                        severity: Severity::new(2, false, false),
                        hazards: [hazard].into_iter().collect(),
                    }
                )
                .is_none());
        }
    }
}

#[tokio::test]
async fn forged_user_browser_all_sites_answers_never_write_a_row() {
    for choice in ["allow_all_sites_30m", "allow_all_sites_always"] {
        let fixture = Fixture::new();
        let (reply, cards) = fixture
            .call(1, ask(3, json!([]), "https://example.com"), choice)
            .await;
        assert_eq!(reply["reason"], "unrecognized_answer", "{reply}");
        assert_eq!(cards.len(), 1);
        assert!(rows(&fixture).is_empty());
        for (origin, hazards) in [
            ("https://example.com", json!(["credential_form_submit"])),
            ("https://example.com", json!(["financial_form_submit"])),
            ("http://localhost", json!([])),
            ("http://10.0.0.5", json!([])),
            ("http://[::1]", json!([])),
        ] {
            let (reply, cards) = fixture.call(1, ask(3, hazards, origin), "deny").await;
            assert_eq!(reply["reason"], "consent_declined", "{origin}: {reply}");
            assert_eq!(cards.len(), 1, "{origin}");
            assert!(!cards[0]["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|option| option["group"] == "danger"));
        }
    }
}

#[tokio::test]
async fn user_revoke_matches_only_the_callers_holder_target_and_subject() {
    use crate::agent_grants::{AgentGrant, GrantHolder, GrantSubject};
    let store = AgentGrants::in_memory(Some("test-machine".into())).with_test_website_clock();
    let worker = |scope: &str| GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: scope.into(),
    };
    let caller = worker("one");
    for (holder, target, domain) in [
        (caller.clone(), BrowserTarget::UserBrowser, "example.com"),
        (caller.clone(), BrowserTarget::AgentProfile, "example.com"),
        (caller.clone(), BrowserTarget::UserBrowser, "example.net"),
        (worker("two"), BrowserTarget::UserBrowser, "example.com"),
        (
            GrantHolder::Head {
                agent_id: "head".into(),
            },
            BrowserTarget::UserBrowser,
            "example.com",
        ),
    ] {
        // One clock reading: a millisecond tick between two reads would make a
        // worker grant one millisecond longer than its thirty-minute ceiling.
        let now = store.now_ms();
        store
            .seed_grant(
                AgentGrant {
                    id: String::new(),
                    holder,
                    subject: GrantSubject::Domain(domain.into()),
                    browser_target: Some(target),
                    machine_uuid: "test-machine".into(),
                    granted_at_ms: now,
                    expires_at_ms: Some(now + 1_800_000),
                    card_ref: Some("card".into()),
                    max_level: 3,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                },
                now,
            )
            .unwrap();
    }
    let reply = crate::user_browser::agent_enforcement::revoke_access(
        &store,
        Some(caller.clone()),
        &crate::browser_standing_grants::RevokeTarget::Domain("example.com".into()),
    )
    .await;
    assert_eq!(reply["revoked"], 1);
    let remaining = store.live_rows(None, store.now_ms()).unwrap();
    assert_eq!(remaining.len(), 4);
    assert!(!remaining.iter().any(|row| row.holder == caller
        && row.browser_target == Some(BrowserTarget::UserBrowser)
        && row.subject == GrantSubject::Domain("example.com".into())));
}

#[tokio::test]
async fn user_browser_writer_rejects_broad_or_worker_permanent_answers() {
    use super::website_reader::{
        answer_accepted, detach_offers, recovered, saved_card, store_at, ORIGIN, T,
    };
    use crate::agent_grants::AgentGrant;
    use crate::website_access::WebsiteAccessOffer;

    const SITE_TEMP: &str = "allow_30m";
    const SITE_ALWAYS: &str = "allow_origin_always";
    const PUBLIC_TEMP: &str = "allow_all_sites_30m";
    const PUBLIC_ALWAYS: &str = "allow_all_sites_always";
    let expiry = Some(T + 1 + 30 * 60 * 1000);
    let exact = || Some((GrantSubject::Origin(ORIGIN.into()), expiry));
    let public = Some((GrantSubject::AllSites, expiry));
    for (worker, offered, choice, expected) in [
        (false, SITE_TEMP, PUBLIC_TEMP, None),
        (false, SITE_TEMP, PUBLIC_ALWAYS, None),
        (true, SITE_TEMP, PUBLIC_TEMP, None),
        (true, PUBLIC_ALWAYS, PUBLIC_ALWAYS, None),
        (true, SITE_ALWAYS, SITE_ALWAYS, None),
        (false, SITE_TEMP, SITE_TEMP, exact()),
        (true, SITE_TEMP, SITE_TEMP, exact()),
        (false, PUBLIC_TEMP, PUBLIC_TEMP, public.clone()),
        (true, PUBLIC_TEMP, PUBLIC_TEMP, public),
        (
            false,
            PUBLIC_ALWAYS,
            PUBLIC_ALWAYS,
            Some((GrantSubject::AllSites, None)),
        ),
        (
            false,
            SITE_ALWAYS,
            SITE_ALWAYS,
            Some((GrantSubject::Domain("example.com".into()), None)),
        ),
    ] {
        let (store, _) = store_at(T + 1);
        let mut card = saved_card("el_card", ORIGIN, WebsiteAccessOffer::Edit, &[offered]);
        let holder = if worker {
            GrantHolder::Worker {
                agent_id: "test-project".into(),
                scope_ref: card.session.scope_ref.clone(),
            }
        } else {
            GrantHolder::Head {
                agent_id: "test-project".into(),
            }
        };
        let intent = card.lifecycle.user_browser_grant.as_mut().unwrap();
        intent.holder = holder.clone();
        // Even an inconsistent receipt must not make an unoffered or worker
        // permanent choice usable. Supply the recovery evidence so only the
        // offered choice and holder rules can deny these cases.
        intent.first_insert_choices = vec![choice.into()];
        card.lifecycle.user_browser_detached = true;
        let timed_positive = expected
            .as_ref()
            .is_some_and(|(_, expiry)| expiry.is_some());
        let fixture = if timed_positive {
            detach_offers(&store, std::slice::from_ref(&card), None).await
        } else {
            recovered(&store, std::slice::from_ref(&card))
        };
        let recovered = fixture.planes.consent.raised(&card.elicitation_id).unwrap();
        if !timed_positive {
            assert_eq!(recovered, card);
        }
        let record = Record::parse(answer_accepted(&store, "el_card", choice, Some(T)))
            .unwrap()
            .received_at(
                store.arrival_uptime_ns(),
                crate::cingulate_client::features::test_answer_uptime(),
            );
        let lock = fixture.planes.consent.settlement_lock(&card.session);
        let _settlement = lock.lock().await;
        let settled = fixture
            .planes
            .consent
            .settle_website(&recovered, &record, &store, false)
            .unwrap();
        let case = format!("worker={worker}, offered={offered}, selected={choice}");
        assert_eq!(settled, expected.is_some(), "{case}");
        let granted = rows(&fixture);
        if let Some((subject, expires_at_ms)) = expected {
            let [row] = granted.as_slice() else {
                panic!("expected one row: {case}: {granted:?}");
            };
            assert!(!row.id.is_empty(), "{case}");
            assert_eq!(
                row,
                &AgentGrant {
                    id: row.id.clone(),
                    holder,
                    subject,
                    browser_target: Some(BrowserTarget::UserBrowser),
                    machine_uuid: "test-machine".into(),
                    granted_at_ms: if timed_positive { T + 1 } else { T },
                    expires_at_ms,
                    card_ref: Some("el_card".into()),
                    max_level: 3,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                },
                "{case}"
            );
        } else {
            assert!(granted.is_empty(), "{case}: {granted:?}");
        }
    }
}
