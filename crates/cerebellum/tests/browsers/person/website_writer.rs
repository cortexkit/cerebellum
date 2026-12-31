use super::website_reader::{answer, answer_accepted, store_at, timed_store_at, T};
use super::*;
use crate::agent_grants::{AgentGrant, AgentGrants, BrowserTarget, GrantSubject};
use crate::cingulate_client::features::CingulateFeatures;
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateRoute};
use crate::settings::ApprovalSettings;
use crate::website_access::WebsiteAccessMode::FullSite;
use std::sync::RwLock;

const ORIGIN: &str = "https://app.example.com";
const SIBLING: &str = "https://shop.example.com";
const MINUTE: u64 = 60_000;
const SITE: &str = "allow_30m";
const ALWAYS: &str = "allow_origin_always";
const PUBLIC: &str = "allow_all_sites_30m";
const PUBLIC_ALWAYS: &str = "allow_all_sites_always";
const FULL_DETAIL: &str =
    "Full site access: Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check.";
const TIMED_NOTE: &str = " Ends early if Browser and Computer Use restarts.";
const DOMAIN_NOTE: &str = " Only over HTTPS on the standard port (443).";
const WARNING: &str = "A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds.";

fn rows(store: &AgentGrants) -> Vec<AgentGrant> {
    store.live_rows(None, store.now_ms()).unwrap()
}

fn ids(request: &Value) -> Vec<&str> {
    request["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|option| option["effect"] == "grant")
        .map(|option| option["id"].as_str().unwrap())
        .collect()
}

fn app_fixture(fixture: &Fixture) {
    let mut state = fixture.state.lock().unwrap();
    state.top_level_only = true;
    state.main_peer = Some("8.8.8.8");
    state.tabs.get_mut("handed").unwrap().url = format!("{ORIGIN}/");
}

fn assert_full_subject(card: &RaisedCard, choices: &[&str], presence: bool) {
    assert_eq!(card.kind, CardKind::UserBrowserSite);
    assert_eq!(card.grant_ids, choices);
    let (base, frozen) = card.subject.split_once(":website_access_v1=").unwrap();
    assert_eq!(base, subject::user_browser_site(ORIGIN));
    let payload = if presence {
        frozen.strip_suffix(":require_presence=true").unwrap()
    } else {
        frozen
    };
    // Whether or not the card also offers all public sites, Always covers
    // the example.com domain and 30 minutes covers only https://app.example.com.
    let scopes: Vec<_> = choices
        .iter()
        .map(|&id| match id {
            SITE => "a441f4ae7fbf82548b1ee8e2178ff9b3857b92a394be4942b0caefe6090d6d7b",
            ALWAYS => "369495d087c9e9c7fe69cadfd13e4bdff693014b5b1cd39793cd421484e53c7f",
            PUBLIC => "fbe3a50c6dc30d8c832eff39ea23c5bc156d53a46e1cc240f898a1ac9bbcd82c",
            PUBLIC_ALWAYS => "c7629aec903f53be77077271d4b591e592b9956adc6c1dee76cff64db702b47e",
            _ => panic!("unexpected choice: {id}"),
        })
        .collect();
    assert_eq!(
        serde_json::from_str::<Value>(payload).unwrap(),
        json!({"grant_ids":choices,"scopes":scopes,"site":{
            "severity":{"tier":4,"credential":true,"financial":true},
            "hazards":HazardClass::ALL
        }})
    );
}

#[tokio::test]
async fn full_site_uses_the_peer_choices_in_the_text_subject_and_answer() {
    for (groups, choice, allowed) in [
        (true, PUBLIC, true),
        (false, PUBLIC, false),
        (false, SITE, true),
    ] {
        let (store, clock) = store_at(T);
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock);
        *fixture.planes.test_approvals().write().unwrap() = ApprovalSettings {
            user_browser_all_sites: true,
            website_access: FullSite,
            ..ApprovalSettings::default()
        };
        fixture.site.features.lock().unwrap().option_group = groups;
        app_fixture(&fixture);
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.snapshot(1, &tab, choice).await;
        let [request] = cards.as_slice() else {
            panic!("expected one card: {cards:?}")
        };
        let expected = if groups {
            &[PUBLIC, PUBLIC_ALWAYS, SITE, ALWAYS][..]
        } else {
            &[SITE, ALWAYS]
        };
        assert_eq!(ids(request), expected);
        let card = fixture.planes.test_consent().raised("el_site_1").unwrap();
        assert_full_subject(&card, expected, false);

        let public_fact = json!({"label":"Edit on all public websites",
            "value":"Browse, type and change form fields. The Fonso needs separate approval for actions the browser recognizes as saving, sending, posting or submitting forms."});
        assert_eq!(
            request["facts"].as_array().unwrap().contains(&public_fact),
            groups
        );
        // Only the public Edit alternative brings the warning about how
        // sites respond; Full site access alone does not.
        assert_eq!(
            request["facts"]
                .as_array()
                .unwrap()
                .contains(&json!({"label":"Warning","value":WARNING})),
            groups
        );
        assert!(request["facts"].as_array().unwrap().contains(&json!({
            "label":"Full site access on the sites named on this card",
            "value":FULL_DETAIL.strip_prefix("Full site access: ").unwrap()
        })));
        let prompt = if groups {
            "Your Chrome: allow Full site access on the sites named on this card, including sign-in and payment forms, or Edit on all public websites?"
        } else {
            "Your Chrome: allow Full site access, including sign-in and payment forms?"
        };
        assert_eq!(request["prompt"], prompt);
        let site = if groups { 2 } else { 0 };
        assert_eq!(
            request["options"][site]["label"],
            "Allow on app.example.com for up to 30 minutes, without subdomains"
        );
        assert_eq!(
            request["options"][site + 1]["label"],
            "Always allow on example.com and its subdomains"
        );
        assert_eq!(
            request["options"][site]["detail"],
            format!("{FULL_DETAIL}{TIMED_NOTE}")
        );
        assert_eq!(
            request["options"][site + 1]["detail"],
            format!("{FULL_DETAIL}{DOMAIN_NOTE}")
        );
        if groups {
            let public = "Edit: Browse, type and change form fields. The Fonso needs separate approval for actions the browser recognizes as saving, sending, posting or submitting forms.";
            assert_eq!(request["options"][0]["group"], "danger");
            assert_eq!(
                request["options"][0]["label"],
                "Allow on all public websites for up to 30 minutes"
            );
            assert_eq!(
                request["options"][0]["detail"],
                format!("{public}{TIMED_NOTE}")
            );
            assert_eq!(request["options"][1]["group"], "danger");
            assert_eq!(
                request["options"][1]["label"],
                "Always allow on all public websites"
            );
            assert_eq!(request["options"][1]["detail"], public);
        }

        if allowed {
            assert_eq!(reply["outcome"], "ok", "{reply}");
            let [row]: [AgentGrant; 1] = rows(&store).try_into().unwrap();
            assert_eq!(row.browser_target, Some(BrowserTarget::UserBrowser));
            assert_eq!(row.granted_at_ms, T + 1);
            assert_eq!(row.expires_at_ms, Some(T + 1 + 30 * MINUTE));
            if groups {
                assert_eq!(row.subject, GrantSubject::AllSites);
                assert_eq!(row.max_level, 3);
                assert!(row.hazards.is_empty());
            } else {
                assert_eq!(row.subject, GrantSubject::Origin(ORIGIN.into()));
                assert_eq!(row.max_level, 4);
                assert_eq!(row.hazards, HazardClass::ALL);
            }
        } else {
            assert_eq!(reply["reason"], "unrecognized_answer", "{reply}");
            assert!(rows(&store).is_empty());
            assert!(fixture.state.lock().unwrap().captures.is_empty());
        }
    }
}

#[tokio::test]
async fn website_escalation_headline_uses_live_browse_grants() {
    #[derive(Debug)]
    enum Case {
        Normal,
        WallAhead,
        WallBehind,
        ElapsedExpiry,
        Revoked,
        OtherSite,
        OtherBrowser,
        EligiblePeer,
        SiteOnlyPeer,
    }
    use Case::*;

    const LEASE_MS: u64 = 30 * MINUTE;
    for (case, escalation) in [
        (Normal, true),
        (WallAhead, true),
        (WallBehind, true),
        (ElapsedExpiry, false),
        (Revoked, false),
        (OtherSite, false),
        (OtherBrowser, false),
        (EligiblePeer, true),
        (SiteOnlyPeer, false),
    ] {
        let (store, clock, uptime) = timed_store_at(T);
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock.clone());
        fixture
            .planes
            .test_approvals()
            .write()
            .unwrap()
            .website_access = crate::website_access::WebsiteAccessMode::ByLevel;
        fixture
            .planes
            .user_browser
            .target()
            .require_document_peers_for_test(matches!(case, SiteOnlyPeer));
        let subject = match case {
            EligiblePeer | SiteOnlyPeer => GrantSubject::AllSites,
            OtherSite => GrantSubject::Origin(SIBLING.into()),
            _ => GrantSubject::Origin(ORIGIN.into()),
        };
        let target = if matches!(case, OtherBrowser) {
            BrowserTarget::AgentProfile
        } else {
            BrowserTarget::UserBrowser
        };
        let id = super::agent_enforcement::approve_level(&store, target, subject, 2).await;
        match case {
            WallAhead | WallBehind => {
                uptime.advance_ms(LEASE_MS - 1);
                clock.set_ms_for_test(if matches!(case, WallAhead) {
                    T + 2 * LEASE_MS
                } else {
                    T - LEASE_MS
                });
            }
            ElapsedExpiry => uptime.advance_ms(LEASE_MS),
            Revoked => assert!(store.revoke(&id, T).unwrap()),
            _ => {}
        }

        let (reply, cards) = fixture
            .call(
                1,
                json!({"browser":"user","action":"open_grant",
                    "origins":[ORIGIN],"severity_tier":3,"hazards":[]}),
                "deny",
            )
            .await;
        assert_eq!(reply["reason"], "consent_declined", "{case:?}: {reply}");
        let [card] = cards.as_slice() else {
            panic!("{case:?}: expected one card: {cards:?}");
        };
        let prompt = if escalation {
            "Your Chrome: increase access to Edit?"
        } else {
            "Your Chrome: allow Edit access?"
        };
        assert_eq!(card["prompt"], prompt, "{case:?}");
    }
}

#[tokio::test]
async fn long_chrome_host_discloses_the_exact_site_and_the_distinct_always_scope() {
    let label = "a".repeat(60);
    let host = format!("{label}.{label}.{label}.example.com");
    for port in ["", ":8443"] {
        let exact = format!("{host}{port}");
        let origin = format!("https://{exact}");
        let (store, clock) = store_at(T);
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock);
        fixture
            .planes
            .test_approvals()
            .write()
            .unwrap()
            .website_access = FullSite;
        app_fixture(&fixture);
        fixture
            .state
            .lock()
            .unwrap()
            .tabs
            .get_mut("handed")
            .unwrap()
            .url = format!("{origin}/");
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.snapshot(1, &tab, ALWAYS).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(ids(card), [SITE, ALWAYS]);
        crate::consent_card::core_verdict(card).unwrap();
        assert_eq!(card["target"]["label"], origin);
        let options = &card["options"];
        assert_eq!(
            options[0]["label"],
            "Allow for up to 30 minutes on the sites named below"
        );
        assert_eq!(
            options[0]["detail"],
            format!("{FULL_DETAIL}{TIMED_NOTE}\nSites without their subdomains: {exact}")
        );
        let expected = if port.is_empty() {
            assert_eq!(
                options[1]["label"],
                "Always allow on example.com and its subdomains"
            );
            assert_eq!(options[1]["detail"], format!("{FULL_DETAIL}{DOMAIN_NOTE}"));
            GrantSubject::Domain("example.com".into())
        } else {
            assert_eq!(options[1]["label"], "Always allow on the sites named below");
            // The exact site keeps its unusual port and gets no 443 note.
            assert_eq!(
                options[1]["detail"],
                format!("{FULL_DETAIL}\nSites without their subdomains: {exact}")
            );
            GrantSubject::Origin(origin)
        };
        let grants = rows(&store);
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].subject, expected);
        assert_eq!(grants[0].expires_at_ms, None);
        assert_eq!(grants[0].browser_target, Some(BrowserTarget::UserBrowser));
    }
}

struct ChangeApprovalsOnOpen {
    script: Arc<ScriptedCingulate>,
    approvals: Mutex<Option<Arc<RwLock<ApprovalSettings>>>>,
}

impl CingulateOpener for ChangeApprovalsOnOpen {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            let route = self.script.open(live).await?;
            // Catch both a stale snapshot and a lock held across session open.
            *self
                .approvals
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .try_write()
                .expect("settings unlocked during session open") = ApprovalSettings {
                website_access: FullSite,
                user_browser_all_sites: true,
                device_check: true,
                ..ApprovalSettings::default()
            };
            Ok(route)
        })
    }
}

#[tokio::test]
async fn your_chrome_uses_one_approval_snapshot_after_session_open() {
    let script = ScriptedCingulate::new();
    script.report_features(Some(CingulateFeatures {
        option_group: true,
        card_picks: true,
        ..Default::default()
    }));
    let opener = Arc::new(ChangeApprovalsOnOpen {
        script: script.clone(),
        approvals: Mutex::new(None),
    });
    let fixture = Fixture::with_cingulate(Some(opener.clone()));
    assert_eq!(
        crate::observed_approval_settings(&fixture.planes),
        ApprovalSettings::default()
    );
    *opener.approvals.lock().unwrap() = Some(fixture.planes.test_approvals().clone());
    app_fixture(&fixture);
    let tab = fixture.claim(1).await;
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"mixed"})),
        )
        .then(
            wire::CONSENT_AWAIT,
            Reply::Result(answer("mixed", SITE_DENY, None)),
        );
    let (reply, _) = fixture.snapshot(1, &tab, "").await;
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert_eq!(script.opens(), 1);
    let request = &script.calls()[0].1;
    assert_eq!(request["require_presence"], true, "{request}");
    let choices = [PUBLIC, PUBLIC_ALWAYS, SITE, ALWAYS];
    assert_eq!(ids(request), choices);
    assert_full_subject(
        &fixture.planes.test_consent().raised("mixed").unwrap(),
        &choices,
        true,
    );
    assert!(fixture.state.lock().unwrap().captures.is_empty());
}

#[tokio::test(start_paused = true)]
async fn full_site_held_read_covers_later_form_dispatch_without_renewing_the_row() {
    for (password, payment) in [(true, false), (false, true), (false, false)] {
        let (store, clock, uptime) = timed_store_at(T);
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock.clone());
        fixture
            .planes
            .test_approvals()
            .write()
            .unwrap()
            .website_access = FullSite;
        app_fixture(&fixture);
        {
            let mut state = fixture.state.lock().unwrap();
            let mut capture = dom(false, password, payment, false);
            capture["nodes"][3]["parentId"] = json!(7);
            state.dom_override = Some(capture);
            state.submit_button = true;
            state.consent_delay = Duration::from_secs(5);
        }
        let tab = fixture.claim(1).await;
        let held = fixture.start(1, snapshot_args(&tab), SITE);
        until(|| fixture.planes.test_consent().raised("el_site_1").is_some()).await;
        assert!(rows(&store).is_empty());
        assert!(fixture.state.lock().unwrap().captures.is_empty());
        let page = fixture.finish(held).await;
        assert_eq!(page["outcome"], "ok", "{page}");
        fixture.state.lock().unwrap().consent_delay = Duration::ZERO;
        let original = rows(&store);
        assert_eq!(original.len(), 1);
        assert_eq!(original[0].subject, GrantSubject::Origin(ORIGIN.into()));
        assert_eq!(original[0].granted_at_ms, T + 1);
        assert_eq!(original[0].expires_at_ms, Some(T + 1 + 30 * MINUTE));
        assert_eq!(original[0].max_level, 4);
        assert_eq!(original[0].hazards, HazardClass::ALL);

        clock.advance_ms(2 * MINUTE);
        uptime.advance_ms(2 * MINUTE);
        let submit = click(&tab, &page, &reference(&page, "Go"));
        let (clicked, cards) = fixture.call(1, submit, "deny").await;
        assert_eq!(clicked["outcome"], "ok", "{clicked}");
        assert_eq!(clicked["input_dispatched"], true);
        assert!(cards.is_empty());
        assert_eq!(fixture.site.cards.lock().unwrap().len(), 1);
        assert_eq!(rows(&store), original);

        clock.advance_ms(28 * MINUTE - 1);
        uptime.advance_ms(28 * MINUTE - 1);
        let (still_live, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(still_live["outcome"], "ok", "{still_live}");
        assert!(cards.is_empty());
        clock.advance_ms(1);
        uptime.advance_ms(1);
        let (expired, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(expired["reason"], "consent_declined", "{expired}");
        assert_eq!(cards.len(), 1);
        assert!(rows(&store).is_empty());
    }
}

#[tokio::test]
async fn domain_browse_and_exact_full_coexist_in_either_answer_order_and_across_replay() {
    for (full_first, expire_full) in [(false, true), (true, true), (false, false), (true, false)] {
        let (store, clock, uptime) = timed_store_at(T);
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock.clone());
        let ask = |origin: &str, tier| {
            json!({"browser":"user","action":"open_grant",
            "origins":[origin],"severity_tier":tier,"hazards":[]})
        };
        let domain = (ask(if full_first { SIBLING } else { ORIGIN }, 1), ALWAYS);
        let full = (ask(ORIGIN, 4), SITE);
        let choices = if full_first {
            [full, domain]
        } else {
            [domain, full]
        };
        let mut replay = Vec::new();
        for (index, (request, choice)) in choices.into_iter().enumerate() {
            let (reply, cards) = fixture.call(1, request, choice).await;
            assert_eq!(reply["outcome"], "ok", "{reply}");
            assert_eq!(cards.len(), 1);
            assert_eq!(
                cards[0]["options"][if choice == SITE { 0 } else { 1 }]["label"],
                if choice == SITE {
                    "Allow on app.example.com for up to 30 minutes, without subdomains"
                } else {
                    "Always allow on example.com and its subdomains"
                }
            );
            let card = fixture
                .planes
                .test_consent()
                .raised(&format!("el_site_{}", index + 1))
                .unwrap();
            replay.push(answer_accepted(
                &store,
                &card.elicitation_id,
                choice,
                card.lifecycle.settled_at_ms,
            ));
        }
        let original = rows(&store);
        assert_eq!(original.len(), 2);
        let domain = original
            .iter()
            .find(|row| row.expires_at_ms.is_none())
            .unwrap();
        assert_eq!(domain.subject, GrantSubject::Domain("example.com".into()));
        assert_eq!(domain.max_level, 2);
        assert!(domain.hazards.is_empty());
        let exact = original
            .iter()
            .find(|row| row.expires_at_ms.is_some())
            .unwrap();
        assert_eq!(exact.subject, GrantSubject::Origin(ORIGIN.into()));
        assert_eq!(exact.max_level, 4);
        assert_eq!(exact.hazards, HazardClass::ALL);
        let expiry = exact.granted_at_ms + 30 * MINUTE;
        assert_eq!(exact.expires_at_ms, Some(expiry));

        fixture
            .site
            .answers
            .lock()
            .unwrap()
            .extend(replay.iter().rev().cloned());
        crate::computer_grants_wire_tests::drain_call(&fixture.planes, 1, 1).await;
        assert_eq!(rows(&store), original);
        let (sibling, cards) = fixture.call(1, ask(SIBLING, 4), "deny").await;
        assert_eq!(sibling["reason"], "consent_declined", "{sibling}");
        assert_eq!(cards.len(), 1);
        let (live, cards) = fixture.call(1, ask(ORIGIN, 4), "deny").await;
        assert_eq!(live["outcome"], "ok", "{live}");
        assert!(cards.is_empty());

        if !expire_full {
            assert!(store.revoke(&domain.id, store.now_ms()).unwrap());
            fixture.site.answers.lock().unwrap().extend(replay);
            crate::computer_grants_wire_tests::drain_call(&fixture.planes, 1, 1).await;
            let (still_full, cards) = fixture.call(1, ask(ORIGIN, 4), "deny").await;
            assert_eq!(still_full["outcome"], "ok", "{still_full}");
            assert!(cards.is_empty());
            let (sibling, cards) = fixture.call(1, ask(SIBLING, 1), "deny").await;
            assert_eq!(sibling["reason"], "consent_declined", "{sibling}");
            assert_eq!(cards.len(), 1);
            assert_eq!(rows(&store).as_slice(), std::slice::from_ref(exact));
            continue;
        }
        clock.advance_ms(expiry - store.now_ms());
        uptime.advance_ms(30 * MINUTE);
        let (expired, cards) = fixture.call(1, ask(ORIGIN, 4), "deny").await;
        assert_eq!(expired["reason"], "consent_declined", "{expired}");
        assert_eq!(cards.len(), 1);
        for origin in [ORIGIN, SIBLING] {
            let (read, cards) = fixture.call(1, ask(origin, 1), "deny").await;
            assert_eq!(read["outcome"], "ok", "{read}");
            assert!(cards.is_empty());
        }
        assert_eq!(rows(&store).as_slice(), std::slice::from_ref(domain));
    }
}

// The effect a settled answer had, as the card records it, read from the live
// desk, from the registry bytes on disk and from a desk re-opened on them.
pub(super) mod effect {
    use super::super::website_reader::{detach_offers, saved_card};
    use super::*;
    use crate::agent_grants::{
        AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, LegacyGrantSource,
    };
    use crate::browser_standing_grants::ManualWallClock;
    use crate::cingulate_client::desk::{
        AppliedWebsite, ConsentDesk, RegistryStore, WebsiteEffect, WebsiteScope,
    };
    use crate::website_access::WebsiteAccessOffer;

    const PORT: &str = "https://app.example.com:8443";

    pub(in super::super) fn effect(fixture: &Fixture, id: &str) -> Option<WebsiteEffect> {
        let path = fixture.registry.join("registry.json");
        let live = fixture
            .planes
            .test_consent()
            .raised(id)
            .unwrap()
            .lifecycle
            .website_effect;
        let saved = FileRegistryStore::new(path.clone())
            .load()
            .unwrap()
            .into_iter()
            .find(|card| card.elicitation_id == id)
            .unwrap()
            .lifecycle
            .website_effect;
        let reopened = ConsentDesk::with_store(
            Arc::new(ScriptedCingulate::new()),
            Arc::new(FileRegistryStore::new(path)),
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

    fn applied(
        scope: WebsiteScope,
        ceiling: u8,
        hazards: &[HazardClass],
        started_at_ms: u64,
        expires: Option<u64>,
    ) -> Option<WebsiteEffect> {
        Some(WebsiteEffect::Applied(AppliedWebsite {
            target: BrowserTarget::UserBrowser,
            scopes: vec![scope],
            ceiling,
            hazards: hazards.iter().copied().collect(),
            started_at_ms,
            expires_no_later_than_ms: expires,
        }))
    }

    fn ask(origin: &str, tier: u8) -> Value {
        json!({"browser":"user","action":"open_grant",
            "origins":[origin],"severity_tier":tier,"hazards":[]})
    }

    #[tokio::test]
    async fn an_in_call_answer_records_exactly_the_row_the_store_accepted() {
        let timed = Some(T + 1 + 30 * MINUTE);
        let cases = [
            // A named Full answer keeps every hazard on its exact origin.
            (
                ORIGIN,
                4,
                false,
                SITE,
                applied(
                    WebsiteScope::Origin(ORIGIN.into()),
                    4,
                    &HazardClass::ALL,
                    T + 1,
                    timed,
                ),
            ),
            // A public Edit answer has none.
            (
                ORIGIN,
                0,
                true,
                PUBLIC,
                applied(WebsiteScope::AllPublicSites, 3, &[], T + 1, timed),
            ),
            // Always covers the domain today's rule chose for this origin ...
            (
                ORIGIN,
                1,
                false,
                ALWAYS,
                applied(
                    WebsiteScope::Domain("example.com".into()),
                    2,
                    &[],
                    T + 1,
                    None,
                ),
            ),
            // ... and only the exact address when it has a port.
            (
                PORT,
                1,
                false,
                ALWAYS,
                applied(WebsiteScope::Origin(PORT.into()), 2, &[], T + 1, None),
            ),
        ];
        for (origin, tier, public, choice, expected) in cases {
            let (store, clock) = store_at(T);
            let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
            *fixture.site.clock.lock().unwrap() = Some(clock);
            if public {
                *fixture.planes.test_approvals().write().unwrap() = ApprovalSettings {
                    user_browser_all_sites: true,
                    website_access: FullSite,
                    ..ApprovalSettings::default()
                };
                fixture.site.features.lock().unwrap().option_group = true;
            }
            let (reply, cards) = if public {
                // Your Chrome offers public sites on a page it reads, not on an
                // advance request.
                app_fixture(&fixture);
                let tab = fixture.claim(1).await;
                fixture.snapshot(1, &tab, choice).await
            } else {
                fixture.call(1, ask(origin, tier), choice).await
            };
            assert_eq!(reply["outcome"], "ok", "{choice}: {reply}");
            assert_eq!(cards.len(), 1);
            let [row]: [AgentGrant; 1] = rows(&store).try_into().unwrap();
            let Some(WebsiteEffect::Applied(want)) = &expected else {
                unreachable!()
            };
            // The installed row carries the same terms the effect records.
            assert_eq!(row.max_level, want.ceiling, "{choice}");
            assert_eq!(row.granted_at_ms, want.started_at_ms, "{choice}");
            assert_eq!(row.expires_at_ms, want.expires_no_later_than_ms, "{choice}");
            assert_eq!(effect(&fixture, "el_site_1"), expected, "{choice}");
        }
    }

    #[tokio::test]
    async fn an_in_call_decline_records_that_nothing_was_applied() {
        let (store, clock) = store_at(T);
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock);
        let (reply, cards) = fixture.call(1, ask(ORIGIN, 4), "deny").await;
        assert_eq!(reply["reason"], "consent_declined", "{reply}");
        assert_eq!(cards.len(), 1);
        assert!(rows(&store).is_empty());
        assert_eq!(
            effect(&fixture, "el_site_1"),
            Some(WebsiteEffect::NotApplied)
        );
    }

    /// A grant store whose every write fails.
    struct Refusing;

    impl AgentGrantStorage for Refusing {
        fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
            Ok(None)
        }

        fn save(&self, _: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
            Err(AgentGrantStoreError::WriteFailed {
                detail: "refused by the test".into(),
            })
        }
    }

    impl LegacyGrantSource for Refusing {
        fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
            Ok(AgentGrantStoreState::default())
        }
    }

    #[tokio::test]
    async fn a_failed_grant_write_records_that_nothing_was_applied() {
        let clock = Arc::new(ManualWallClock::at(T));
        let store = Arc::new(
            AgentGrants::open(Arc::new(Refusing), &Refusing, Some("test-machine".into()))
                .with_clock(clock.clone())
                .with_test_website_clock(),
        );
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock);
        let (reply, _) = fixture.call(1, ask(ORIGIN, 1), SITE).await;
        assert_eq!(reply["reason"], "grant_storage_unavailable", "{reply}");
        assert!(rows(&store).is_empty());
        assert!(
            fixture
                .planes
                .test_consent()
                .raised("el_site_1")
                .unwrap()
                .applied
        );
        assert_eq!(
            effect(&fixture, "el_site_1"),
            Some(WebsiteEffect::NotApplied)
        );
    }

    async fn drain(fixture: &Fixture, records: Vec<Value>) {
        fixture.site.answers.lock().unwrap().extend(records);
        crate::computer_grants_wire_tests::drain_call(&fixture.planes, 1, 1).await;
    }

    /// A grant store that advances both clocks by 1 ms during one write.
    struct SlowSave(
        crate::agent_grants::InMemoryAgentGrantStorage,
        std::sync::Mutex<Option<Arc<ManualWallClock>>>,
        std::sync::Mutex<Option<Arc<crate::agent_grants::TestWebsiteClock>>>,
    );

    impl AgentGrantStorage for SlowSave {
        fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
            self.0.load()
        }

        fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
            self.0.save(state)?;
            if let Some(clock) = self.1.lock().unwrap().take() {
                clock.advance_ms(1);
            }
            if let Some(clock) = self.2.lock().unwrap().take() {
                clock.advance_ms(1);
            }
            Ok(())
        }
    }

    impl LegacyGrantSource for SlowSave {
        fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
            Ok(AgentGrantStoreState::default())
        }
    }

    #[tokio::test]
    async fn an_answer_that_expires_while_its_row_is_written_records_not_applied() {
        let clock = Arc::new(ManualWallClock::at(T + 2));
        let uptime = crate::agent_grants::TestWebsiteClock::new();
        let storage = Arc::new(SlowSave(
            Default::default(),
            Default::default(),
            Default::default(),
        ));
        let store = Arc::new(
            AgentGrants::open(
                storage.clone(),
                storage.as_ref(),
                Some("test-machine".into()),
            )
            .with_clock(clock.clone())
            .with_fixture_clock(uptime.clone()),
        );
        let card = saved_card("el_late", ORIGIN, WebsiteAccessOffer::Edit, &[SITE, ALWAYS]);
        let fixture = detach_offers(&store, &[card], None).await;
        let answer = answer_accepted(&store, "el_late", SITE, Some(T));
        // One millisecond of the 30 minutes is left when the write begins, and
        // the write uses it up.
        clock.advance_ms(T + 30 * MINUTE - 1 - store.now_ms());
        uptime.advance_ms(30 * MINUTE - 1);
        *storage.1.lock().unwrap() = Some(clock.clone());
        *storage.2.lock().unwrap() = Some(uptime.clone());
        drain(&fixture, vec![answer.clone()]).await;
        assert_eq!(store.now_ms(), T + 30 * MINUTE, "the write ran");
        assert!(rows(&store).is_empty());
        // The written row remains only as ordering evidence for later answers.
        let holder = crate::agent_grants::GrantHolder::Head {
            agent_id: "test-project".into(),
        };
        let written = store
            .browser_answer_row(
                &holder,
                &GrantSubject::Origin(ORIGIN.into()),
                BrowserTarget::UserBrowser,
            )
            .unwrap()
            .unwrap();
        assert_eq!(written.card_ref.as_deref(), Some("el_late"));
        assert!(
            fixture
                .planes
                .test_consent()
                .raised("el_late")
                .unwrap()
                .applied
        );
        assert_eq!(effect(&fixture, "el_late"), Some(WebsiteEffect::NotApplied));

        let commands = fixture.state.lock().unwrap().commands.len();
        drain(&fixture, vec![answer]).await;
        assert_eq!(effect(&fixture, "el_late"), Some(WebsiteEffect::NotApplied));
        assert_eq!(
            store
                .browser_answer_row(
                    &holder,
                    &GrantSubject::Origin(ORIGIN.into()),
                    BrowserTarget::UserBrowser,
                )
                .unwrap(),
            Some(written)
        );
        assert_eq!(fixture.state.lock().unwrap().commands.len(), commands);
        let tab = fixture.claim(1).await;
        let (reply, _) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(reply["reason"], "consent_declined", "{reply}");
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
    }

    #[tokio::test]
    async fn a_drained_answer_records_its_effect_once_across_replay() {
        let offer = WebsiteAccessOffer::Edit;
        let hazards: Vec<_> = offer.hazards().to_vec();
        let settled_at = T + 2;
        for (choice, late) in [
            (SITE, false),
            (ALWAYS, false),
            (SITE, true),
            (SITE_DENY, false),
        ] {
            let (store, clock, uptime) = timed_store_at(settled_at);
            let card = saved_card("el_late", ORIGIN, offer, &[SITE, ALWAYS]);
            let fixture = detach_offers(&store, &[card], None).await;
            assert_eq!(
                effect(&fixture, "el_late"),
                None,
                "a pending card has no effect"
            );
            let answer = answer_accepted(&store, "el_late", choice, Some(T));
            if late {
                // Answered in time but read after its 30 minutes ended.
                clock.advance_ms(31 * MINUTE);
                uptime.advance_ms(31 * MINUTE);
            }
            drain(&fixture, vec![answer.clone()]).await;
            let expected = match (choice, late) {
                (SITE, false) => applied(
                    WebsiteScope::Origin(ORIGIN.into()),
                    offer.severity().tier,
                    &hazards,
                    settled_at,
                    Some(settled_at + 30 * MINUTE),
                ),
                (ALWAYS, _) => applied(
                    WebsiteScope::Domain("example.com".into()),
                    offer.severity().tier,
                    &hazards,
                    T,
                    None,
                ),
                _ => Some(WebsiteEffect::NotApplied),
            };
            let installed = rows(&store);
            assert_eq!(
                installed.len(),
                usize::from(matches!(expected, Some(WebsiteEffect::Applied(_)))),
                "{choice} late={late}"
            );
            assert_eq!(
                effect(&fixture, "el_late"),
                expected,
                "{choice} late={late}"
            );

            // The same answer delivered again changes nothing and dispatches
            // nothing.
            let commands = fixture.state.lock().unwrap().commands.len();
            drain(&fixture, vec![answer]).await;
            assert_eq!(rows(&store), installed);
            assert_eq!(effect(&fixture, "el_late"), expected);
            assert_eq!(fixture.state.lock().unwrap().commands.len(), commands);
        }
    }
}
