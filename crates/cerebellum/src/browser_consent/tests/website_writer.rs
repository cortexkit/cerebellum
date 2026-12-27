use super::*;
use crate::authorization::HazardClass;
use crate::website_access::WebsiteAccessMode::{self, ByLevel, FullSite};

const FIRST: &str = "https://app.example.org";
const SECOND: &str = "https://shop.example.net";
const SITE: &str = "allow_30m";
const ALWAYS: &str = "allow_origin_always";
const PUBLIC: &str = "allow_all_sites_30m";
const PUBLIC_ALWAYS: &str = "allow_all_sites_always";
const FULL_HAZARDS: [&str; 3] = [
    "credential_form_submit",
    "financial_form_submit",
    "unverified_form_contents",
];

struct Held;
impl crate::cingulate_client::live_call::CallHold for Held {
    fn held(&self) -> bool {
        true
    }
}

impl Fixture {
    fn writer_settings(&self, mode: WebsiteAccessMode, all_sites_first: bool) {
        let mut approvals = self.planes.approvals.write().unwrap();
        approvals.website_access = mode;
        approvals.browser_all_sites = all_sites_first;
    }

    async fn request_sites(&self, origins: &[&str], tier: u8, hazards: &[&str]) -> Value {
        self.call(
            crate::management::OPEN_GRANT,
            json!({
                "origins":origins, "severity_tier":tier, "hazards":hazards,
            }),
        )
        .await
    }

    async fn settle_choice(&self, id: &str, choice: &str) {
        self.advance_ms(2);
        let store = self.planes.management.agent_grants();
        let answered_at_ms = store.now_ms() - 1;
        self.service.then("consent.answers", Reply::Result(json!({
            "records":[{"elicitation_id":id,"state":"answered","answered_choice_id":choice,
                "answered_at_ms":answered_at_ms,"answered_uptime_ms":self.accepted_at_ms(answered_at_ms)}],
            "cursor":1
        })));
        self.service
            .then("consent.ack", Reply::Result(json!({"cursor":1})));
        self.call("test.drain", json!({})).await;
    }

    fn request_params(&self, index: usize) -> Value {
        self.service
            .calls()
            .into_iter()
            .filter(|(method, _)| method == "consent.request")
            .nth(index)
            .unwrap()
            .1
    }

    fn writer_rows(&self) -> Vec<AgentGrant> {
        let store = self.planes.management.agent_grants();
        store.live_rows(None, store.now_ms()).unwrap()
    }
}

fn assert_offer(
    fixture: &Fixture,
    id: &str,
    card: &Value,
    ids: &[&str],
    tier: u8,
    hazards: &[&str],
    expected_sites: &[(&str, Option<&str>)],
) {
    use crate::permission_cards::website_subject::choice_scope_for;
    use crate::website_grants::BrowserGrantChoice::*;
    let raised = fixture.planes.consent.raised(id).unwrap();
    let (_, frozen) = raised.subject.split_once(":website_access_v1=").unwrap();
    let frozen: Value = serde_json::from_str(frozen).unwrap();
    let scopes: Vec<_> = ids
        .iter()
        .map(|&id| {
            let choice = match id {
                SITE => SiteThirtyMinutes,
                ALWAYS => OriginAlways,
                PUBLIC => AllSitesThirtyMinutes,
                PUBLIC_ALWAYS => AllSitesAlways,
                _ => panic!("unexpected choice: {id}"),
            };
            choice_scope_for(choice, expected_sites)
        })
        .collect();
    assert_eq!(
        frozen,
        json!({"grant_ids":ids,"scopes":scopes,"site":{
            "severity":{"tier":tier,"credential":tier == 4,"financial":tier == 4},"hazards":hazards
        }})
    );
    assert_eq!(raised.grant_ids, ids);
    let displayed: Vec<_> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|option| option["effect"] == "grant")
        .map(|option| option["id"].as_str().unwrap())
        .collect();
    assert_eq!(displayed, ids);
    crate::consent_card::core_verdict(card).unwrap();
}

#[tokio::test]
async fn full_site_card_only_freezes_and_accepts_the_choices_the_peer_can_show() {
    for (groups, choice, expected) in [
        (true, PUBLIC, Some((GrantSubject::AllSites, 3))),
        (false, PUBLIC, None),
        (false, SITE, Some((GrantSubject::Origin(FIRST.into()), 4))),
    ] {
        let fixture = Fixture::new(false);
        fixture.writer_settings(FullSite, true);
        if !groups {
            fixture.service.report_features(Some(
                crate::cingulate_client::features::CingulateFeatures::default(),
            ));
        }
        fixture.raised("mixed");
        let reply = fixture.request_sites(&[FIRST], 2, &[]).await;
        // The full-site and public terms are on the card below, not in the
        // reply the agent reads while the person decides.
        assert_eq!(
            reply,
            crate::website_grants::website_offer::website_pending_reply("mixed")
        );
        let card = fixture.request_params(0);
        let ids = if groups {
            &[PUBLIC, PUBLIC_ALWAYS, SITE, ALWAYS][..]
        } else {
            &[SITE, ALWAYS][..]
        };
        assert_offer(
            &fixture,
            "mixed",
            &card,
            ids,
            4,
            &FULL_HAZARDS,
            &[(FIRST, Some("example.org"))],
        );
        assert_eq!(
            card["prompt"],
            if groups {
                "Fonso's own browser: allow Full site access on the sites named on this card, including sign-in and payment forms, or Edit on all public websites?"
            } else {
                "Fonso's own browser: allow Full site access, including sign-in and payment forms?"
            }
        );
        let full = "Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check.";
        assert_eq!(
            card["facts"][0],
            json!({"label":"Full site access on the sites named on this card","value":full})
        );
        // The public Edit alternative brings the warning about how sites
        // respond; a card offering only Full site access has none.
        let mut facts =
            vec![json!({"label":"Full site access on the sites named on this card","value":full})];
        if groups {
            facts.push(json!({"label":"Edit on all public websites","value":"Browse, type and change form fields. The Fonso needs separate approval for actions the browser recognizes as saving, sending, posting or submitting forms."}));
            facts.push(json!({"label":"Warning","value":"A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds."}));
        }
        assert_eq!(card["facts"], json!(facts));
        let public = "Edit: Browse, type and change form fields. The Fonso needs separate approval for actions the browser recognizes as saving, sending, posting or submitting forms.";
        for option in card["options"].as_array().unwrap() {
            let (label, detail) = match option["id"].as_str().unwrap() {
                SITE => (
                    "Allow on app.example.org for up to 30 minutes, without subdomains".to_string(),
                    format!(
                        "Full site access: {full} Ends early if Browser and Computer Use restarts."
                    ),
                ),
                ALWAYS => (
                    "Always allow on example.org and its subdomains".to_string(),
                    format!("Full site access: {full} Only over HTTPS on the standard port (443)."),
                ),
                PUBLIC => (
                    "Allow on all public websites for up to 30 minutes".to_string(),
                    format!("{public} Ends early if Browser and Computer Use restarts."),
                ),
                PUBLIC_ALWAYS => (
                    "Always allow on all public websites".to_string(),
                    public.to_string(),
                ),
                _ => continue,
            };
            assert_eq!(option["label"], label);
            assert_eq!(option["detail"], detail);
        }
        // Only the option-group capability varies here. The route that
        // receives the answer still vouches for its acceptance time, so a
        // 30-minute answer is trusted.
        fixture.service.advertise_answer_uptime();
        fixture.settle_choice("mixed", choice).await;
        let rows = fixture.writer_rows();
        if let Some((subject, tier)) = expected {
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].subject, subject);
            assert_eq!(rows[0].max_level, tier);
            assert_eq!(rows[0].expires_at_ms, Some(1_800_101));
            assert_eq!(
                rows[0].hazards.as_slice(),
                if tier == 4 {
                    &HazardClass::ALL[..]
                } else {
                    &[][..]
                }
            );
        } else {
            assert!(rows.is_empty(), "{rows:?}");
            assert_eq!(fixture.writes(), 0);
        }
    }
}

impl Fixture {
    async fn held_offer(
        &self,
        origins: &[&str],
        tier: u8,
        peer_changes: bool,
    ) -> Result<String, Ending> {
        let facts = self.planes.routes.get(4, 1).unwrap();
        let (_, question) = self
            .planes
            .management
            .websites
            .open_in_call_browser_grant(
                &facts.identity.conversation_key,
                origins.iter().map(|origin| (*origin).into()).collect(),
                vec![],
                Some(tier),
                Some("browser-tests"),
            )
            .await
            .unwrap();
        let mut question = question.unwrap();
        question
            .bind_holder_for_website_approval(Some(GrantHolder::Head {
                agent_id: "browser-tests".into(),
            }))
            .unwrap();
        let live = LiveCall::new(crate::permission_scope::card_stamp(&facts), Arc::new(Held))
            .unwrap()
            .with_authorizing_agent(Some("browser-tests".into()));
        let mut session = self.planes.consent.session(&live).await.unwrap();
        let timing = WebsiteTiming::InCall;
        self.planes.management.websites.freeze_browser_offer(
            &mut question,
            &session,
            timing,
            self.planes.approval_settings(),
        )?;
        if peer_changes {
            self.service.report_features(Some(
                crate::cingulate_client::features::CingulateFeatures::default(),
            ));
        }
        raise(
            &self.planes.management,
            &self.planes.consent,
            &live,
            &mut session,
            timing,
            &question,
            false,
            self.planes.approval_settings().device_check,
        )
        .await
        .map(|(id, _)| id)
    }
}

#[tokio::test]
async fn reordered_origins_join_ahead_only_with_the_same_delivered_choices_and_ceiling() {
    let sites = [(FIRST, Some("example.org")), (SECOND, Some("example.net"))];
    let fixture = Fixture::new(false);
    fixture.raised("ahead");
    assert_eq!(
        fixture.request_sites(&[FIRST, SECOND], 2, &[]).await["ask_id"],
        "ahead"
    );
    assert_offer(
        &fixture,
        "ahead",
        &fixture.request_params(0),
        &[SITE, ALWAYS, PUBLIC, PUBLIC_ALWAYS],
        2,
        &[],
        &sites,
    );
    assert_eq!(
        fixture
            .held_offer(&[SECOND, FIRST], 2, false)
            .await
            .unwrap(),
        "ahead"
    );
    assert_eq!(
        fixture.service.methods(),
        ["consent.request", "consent.detach"]
    );

    fixture.service.report_features(Some(
        crate::cingulate_client::features::CingulateFeatures::default(),
    ));
    fixture.service.then(
        "consent.request",
        Reply::Result(json!({"elicitation_id":"old-peer"})),
    );
    assert_eq!(
        fixture
            .held_offer(&[SECOND, FIRST], 2, false)
            .await
            .unwrap(),
        "old-peer"
    );
    assert_offer(
        &fixture,
        "old-peer",
        &fixture.request_params(1),
        &[SITE, ALWAYS],
        2,
        &[],
        &sites,
    );

    fixture.writer_settings(FullSite, false);
    fixture.service.then(
        "consent.request",
        Reply::Result(json!({"elicitation_id":"full"})),
    );
    assert_eq!(
        fixture
            .held_offer(&[SECOND, FIRST], 2, false)
            .await
            .unwrap(),
        "full"
    );
    assert_offer(
        &fixture,
        "full",
        &fixture.request_params(2),
        &[SITE, ALWAYS],
        4,
        &FULL_HAZARDS,
        &sites,
    );
    assert_eq!(
        fixture
            .planes
            .management
            .websites
            .browser_grant_pending_count()
            .await,
        3
    );

    // The older peer above lacks option groups only. The route that receives
    // the answer still vouches for its acceptance time, so the 30-minute
    // answer is trusted.
    fixture.service.advertise_answer_uptime();
    fixture.settle_choice("ahead", SITE).await;
    let rows = fixture.writer_rows();
    assert_eq!(rows.len(), 2);
    for origin in [FIRST, SECOND] {
        let row = rows
            .iter()
            .find(|row| row.subject == GrantSubject::Origin(origin.into()))
            .unwrap();
        assert_eq!(row.max_level, 2);
        assert!(row.hazards.is_empty());
        assert_eq!(row.card_ref.as_deref(), Some("ahead"));
    }
    assert_eq!(fixture.writes(), 1);
}

#[tokio::test]
async fn multi_site_options_show_exact_sites_and_each_distinct_always_scope() {
    let fixture = Fixture::new(false);
    let sibling = "https://checkout.example.org";
    let insecure = "http://private.example.org:8080";
    // The exact site stands between the ones that include their subdomains.
    let origins = [FIRST, insecure, sibling, SECOND];
    fixture.raised("sites");
    assert_eq!(
        fixture.request_sites(&origins, 2, &[]).await["ask_id"],
        "sites"
    );
    let card = fixture.request_params(0);
    assert_offer(
        &fixture,
        "sites",
        &card,
        &[SITE, ALWAYS],
        2,
        &[],
        &[
            (FIRST, Some("example.org")),
            (insecure, None),
            (sibling, Some("example.org")),
            (SECOND, Some("example.net")),
        ],
    );
    assert_eq!(card["options"][0]["label"], "Allow on app.example.org, http://private.example.org:8080, checkout.example.org and shop.example.net for up to 30 minutes, without subdomains");
    assert_eq!(card["options"][1]["label"], "Always allow on example.org and example.net and their subdomains, and on http://private.example.org:8080 without subdomains");
    assert_eq!(card["prompt"], "Fonso's own browser: allow Browse access?");
    assert_eq!(
        card["options"][0]["detail"],
        "Browse: Read pages and click ordinary links and buttons. Ends early if Browser and Computer Use restarts."
    );
    // The HTTP site on port 8080 keeps its own scheme and port, so the 443
    // rule names only the entries that include subdomains.
    assert_eq!(
        card["options"][1]["detail"],
        "Browse: Read pages and click ordinary links and buttons. Entries that include subdomains: only over HTTPS on the standard port (443)."
    );
    assert!(card["facts"].as_array().unwrap().contains(&json!({"label":"Warning",
        "value":"A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds."})));
    // Only the texts name the subdomains first. What is filed and what is saved keep the
    // order of the request.
    assert_eq!(card["scope"]["origins"], json!(origins));
    let subjects = [
        GrantSubject::Domain("example.org".into()),
        GrantSubject::Origin(insecure.into()),
        GrantSubject::Domain("example.net".into()),
    ];
    let raised = fixture.planes.consent.raised("sites").unwrap();
    // A device signs the sites in the order of their addresses, whatever the texts say.
    let signed = crate::website_grants::lasting_choice_on(&raised, ALWAYS);
    let [org, private, net] = subjects.clone();
    assert_eq!(signed.unwrap().sites, [private, org, net]);
    fixture.settle_choice("sites", ALWAYS).await;
    let rows = fixture.writer_rows();
    let saved: Vec<_> = rows.iter().map(|row| row.subject.clone()).collect();
    assert_eq!(saved, subjects);
    for row in rows {
        assert_eq!(row.max_level, 2);
        assert!(row.hazards.is_empty());
        assert!(row.expires_at_ms.is_none());
    }
}

#[tokio::test]
async fn long_site_lists_stay_complete_on_the_choice_that_grants_them() {
    let fixture = Fixture::new(false);
    let mut origins: Vec<String> = (0..crate::authorization::MAX_ORIGINS - 1)
        .map(|n| format!("http://host-{n}.example.org:8080"))
        .collect();
    origins.push(FIRST.into());
    let sites: Vec<_> = origins.iter().map(String::as_str).collect();
    fixture.raised("long");
    let reply = fixture.request_sites(&sites, 4, &[]).await;
    assert_eq!(reply["ask_id"], "long", "{reply}");
    let card = fixture.request_params(0);
    let expected: Vec<_> = sites
        .iter()
        .map(|&site| (site, (site == FIRST).then_some("example.org")))
        .collect();
    assert_offer(
        &fixture,
        "long",
        &card,
        &[SITE, ALWAYS],
        4,
        &FULL_HAZARDS,
        &expected,
    );
    let common = sites[..sites.len() - 1].join(", ");
    let terms = "Full site access: Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check.";
    for (index, label, note, sites) in [
        (
            0,
            "Allow for up to 30 minutes on the sites named below",
            " Ends early if Browser and Computer Use restarts.",
            format!("Sites without their subdomains: {common} and app.example.org"),
        ),
        (
            1,
            "Always allow on the sites named below",
            " Entries that include subdomains: only over HTTPS on the standard port (443).",
            format!(
                "Sites with their subdomains: example.org\nSites without their subdomains: {} and {}",
                sites[..sites.len() - 2].join(", "),
                sites[sites.len() - 2]
            ),
        ),
    ] {
        let option = &card["options"][index];
        assert!(
            option["label"].as_str().unwrap().chars().count() <= 200,
            "overlong choice {index}"
        );
        assert_eq!(option["label"], label);
        assert_eq!(option["detail"], format!("{terms}{note}\n{sites}"));
    }
    fixture.settle_choice("long", ALWAYS).await;
    let rows = fixture.writer_rows();
    assert_eq!(rows.len(), sites.len());
    assert_eq!(
        rows.last().unwrap().subject,
        GrantSubject::Domain("example.org".into())
    );
    for (row, site) in rows.iter().zip(&sites[..sites.len() - 1]) {
        assert_eq!(row.subject, GrantSubject::Origin((*site).into()));
        assert!(row.expires_at_ms.is_none());
    }
}

#[test]
fn website_choice_uses_the_whole_label_budget_before_moving_scope_to_detail() {
    use crate::website_access::WebsiteAccessOffer;
    use crate::website_grants::website_offer::{website_option, Counts, Scopes, Subdomains};
    use crate::website_grants::BrowserGrantChoice;
    for (choice, prefix, suffix, note) in [
        (
            BrowserGrantChoice::SiteThirtyMinutes,
            "Allow on ",
            " for up to 30 minutes, without subdomains",
            " Ends early if Browser and Computer Use restarts.",
        ),
        (
            BrowserGrantChoice::OriginAlways,
            "Always allow on ",
            ", without subdomains",
            "",
        ),
    ] {
        let render = |scopes: &str| {
            json!(website_option(
                choice,
                Scopes::exact(&[scopes.to_owned()]),
                Subdomains::None,
                WebsiteAccessOffer::Browse,
                Counts::Unsaid,
            ))
        };
        let scope = "é".repeat(200 - prefix.len() - suffix.len());
        assert_eq!(render(&scope)["label"], format!("{prefix}{scope}{suffix}"));
        let over = format!("{scope}x");
        let option = render(&over);
        assert!(option["label"].as_str().unwrap().chars().count() <= 200);
        assert_eq!(
            option["detail"],
            format!(
                "Browse: Read pages and click ordinary links and buttons.{note}\nSites without their subdomains: {over}"
            )
        );
    }
}

#[tokio::test]
async fn changing_deliverable_choices_after_freezing_neither_joins_nor_files() {
    let fixture = Fixture::new(false);
    fixture.raised("ahead");
    assert_eq!(
        fixture.request_sites(&[FIRST], 2, &[]).await["ask_id"],
        "ahead"
    );
    assert!(matches!(
        fixture.held_offer(&[FIRST], 2, true).await,
        Err(Ending::DeliveryFailed)
    ));
    assert_eq!(
        fixture.service.methods(),
        ["consent.request", "consent.detach"]
    );
    assert_eq!(
        fixture
            .planes
            .management
            .websites
            .browser_grant_pending_count()
            .await,
        1
    );
    assert!(fixture.writer_rows().is_empty());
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
    }
    use Case::*;

    const LEASE_MS: u64 = 30 * 60_000;
    let start = 2 * LEASE_MS;
    for (case, escalation) in [
        (Normal, true),
        (WallAhead, true),
        (WallBehind, true),
        (ElapsedExpiry, false),
        (Revoked, false),
        (OtherSite, false),
        (OtherBrowser, false),
    ] {
        let fixture = Fixture::new(false);
        fixture.writer_settings(ByLevel, false);
        fixture.service.report_features(Some(
            crate::cingulate_client::features::CingulateFeatures::default(),
        ));
        fixture.clock.set_ms_for_test(start);
        let store = fixture.planes.management.agent_grants();
        let id = store
            .seed_grant(
                AgentGrant {
                    id: String::new(),
                    holder: GrantHolder::Head {
                        agent_id: "browser-tests".into(),
                    },
                    subject: GrantSubject::Origin(
                        if matches!(case, OtherSite) {
                            SECOND
                        } else {
                            FIRST
                        }
                        .into(),
                    ),
                    browser_target: Some(if matches!(case, OtherBrowser) {
                        BrowserTarget::UserBrowser
                    } else {
                        BrowserTarget::AgentProfile
                    }),
                    machine_uuid: "machine-test".into(),
                    granted_at_ms: start,
                    expires_at_ms: Some(start + LEASE_MS),
                    card_ref: Some("el_existing".into()),
                    max_level: 2,
                    hazards: Vec::new(),
                    team_id: None,
                    designated_requirement: None,
                },
                start,
            )
            .unwrap();
        match case {
            WallAhead | WallBehind => {
                fixture.uptime.advance_ms(LEASE_MS - 1);
                fixture.clock.set_ms_for_test(if matches!(case, WallAhead) {
                    start + 2 * LEASE_MS
                } else {
                    start - LEASE_MS
                });
            }
            ElapsedExpiry => fixture.uptime.advance_ms(LEASE_MS),
            Revoked => assert!(store.revoke(&id, start).unwrap()),
            _ => {}
        }

        fixture.raised("headline");
        let reply = fixture.request_sites(&[FIRST], 3, &[]).await;
        assert_eq!(reply["ask_id"], "headline", "{case:?}: {reply}");
        let prompt = if escalation {
            "Fonso's own browser: increase access to Edit?"
        } else {
            "Fonso's own browser: allow Edit access?"
        };
        assert_eq!(fixture.request_params(0)["prompt"], prompt, "{case:?}");
    }
}

#[tokio::test]
async fn escalation_headlines_name_edit_and_full_without_offering_public_for_full_demands() {
    for (tier, hazards, offered, label) in [
        (3, &[][..], 3, "Edit"),
        (4, &[][..], 4, "Full site access"),
        (2, &FULL_HAZARDS[..1], 4, "Full site access"),
        (2, &FULL_HAZARDS[1..2], 4, "Full site access"),
        (2, &FULL_HAZARDS[2..], 4, "Full site access"),
        (2, &FULL_HAZARDS[..], 4, "Full site access"),
    ] {
        let fixture = Fixture::new(false);
        fixture.writer_settings(ByLevel, true);
        let existing = fixture.grant(GrantSubject::Origin(FIRST.into()), None);
        fixture.raised("escalate");
        assert_eq!(
            fixture.request_sites(&[FIRST], tier, hazards).await["ask_id"],
            "escalate"
        );
        let card = fixture.request_params(0);
        if offered == 4 {
            assert_offer(
                &fixture,
                "escalate",
                &card,
                &[SITE, ALWAYS],
                4,
                &FULL_HAZARDS,
                &[(FIRST, Some("example.org"))],
            );
            assert_eq!(
                card["prompt"],
                "Fonso's own browser: switch to Full site access, including sign-in and payment forms?"
            );
        } else {
            assert_offer(
                &fixture,
                "escalate",
                &card,
                &[PUBLIC, PUBLIC_ALWAYS, SITE, ALWAYS],
                3,
                &[],
                &[(FIRST, Some("example.org"))],
            );
            assert_eq!(
                card["prompt"],
                format!(
                    "Fonso's own browser: increase access to {label} on the sites named on this card, or {label} on all public websites?"
                )
            );
        }
        fixture.settle_choice("escalate", SITE).await;
        let rows = fixture.writer_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, existing.id);
        assert_eq!(rows[0].subject, existing.subject);
        assert_eq!(rows[0].max_level, offered);
        assert_eq!(rows[0].expires_at_ms, Some(1_800_101));
    }
}

// The effect a settled answer had, as the card records it. These tests read
// it three independent ways: from the live desk, from the registry bytes on
// disk, and from a desk re-opened on those bytes.
mod effect {
    use super::*;
    use crate::cingulate_client::desk::{
        AppliedWebsite, RegistryStore, WebsiteEffect, WebsiteScope,
    };
    use std::collections::BTreeSet;

    const PRIVATE: &str = "http://private.example.org:8080";
    const STARTED: u64 = 101;
    const SETTLED: u64 = 102;
    const EXPIRES: u64 = STARTED + 30 * 60_000;

    impl Fixture {
        async fn answer_at(&self, id: &str, choice: &str, answered_at_ms: u64) {
            self.advance_ms(2);
            self.service.then(
                "consent.answers",
                Reply::Result(json!({"records":[{"elicitation_id":id,"state":"answered",
                    "answered_choice_id":choice,"answered_at_ms":answered_at_ms,
                    "answered_uptime_ms":self.accepted_at_ms(answered_at_ms)}],"cursor":1})),
            );
            self.service
                .then("consent.ack", Reply::Result(json!({"cursor":1})));
            self.call("test.drain", json!({})).await;
        }

        /// Raise an in-call card and answer it while the call still holds it.
        /// `between` runs after the card is filed and before the answer is read.
        async fn in_call_frozen(
            &self,
            origins: &[&str],
            choice: &str,
            between: impl FnOnce(),
        ) -> (InCall, BrowserGrantSettlement) {
            let facts = self.planes.routes.get(4, 1).unwrap();
            let (_, question) = self
                .planes
                .management
                .websites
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
                .bind_holder_for_website_approval(Some(GrantHolder::Head {
                    agent_id: "browser-tests".into(),
                }))
                .unwrap();
            let live = LiveCall::new(crate::permission_scope::card_stamp(&facts), Arc::new(Held))
                .unwrap()
                .with_authorizing_agent(Some("browser-tests".into()));
            let mut session = self.planes.consent.session(&live).await.unwrap();
            let timing = WebsiteTiming::InCall;
            self.planes
                .management
                .websites
                .freeze_browser_offer(
                    &mut question,
                    &session,
                    timing,
                    self.planes.approval_settings(),
                )
                .unwrap();
            self.service.then(
                "consent.request",
                Reply::Result(json!({"elicitation_id":"held"})),
            );
            let (id, completion) = raise(
                &self.planes.management,
                &self.planes.consent,
                &live,
                &mut session,
                timing,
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
                crate::cingulate_client::wire::CONSENT_AWAIT,
                Reply::Result(json!({"elicitation_id":"held","state":"answered",
                    "answered_choice_id":choice,"answered_at_ms":STARTED,
                    "answered_uptime_ms":self.accepted_at_ms(STARTED)})),
            );
            park(
                &self.planes,
                &mut session,
                &id,
                completion,
                Duration::from_secs(5),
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
    ) -> Option<WebsiteEffect> {
        Some(WebsiteEffect::Applied(AppliedWebsite {
            target: BrowserTarget::AgentProfile,
            scopes,
            ceiling,
            hazards: hazards.iter().copied().collect::<BTreeSet<_>>(),
            started_at_ms: if expires.is_some() { SETTLED } else { STARTED },
            expires_no_later_than_ms: expires,
        }))
    }

    fn origin(site: &str) -> WebsiteScope {
        WebsiteScope::Origin(site.into())
    }

    #[tokio::test]
    async fn a_drained_answer_records_exactly_the_rows_the_store_accepted() {
        let both = vec![origin(FIRST), origin(SECOND)];
        let cases: [(&[&str], u8, _, _, Option<WebsiteEffect>); 5] = [
            // Several exact origins for 30 minutes.
            (
                &[FIRST, SECOND],
                2,
                ByLevel,
                SITE,
                applied(both, 2, &[], Some(EXPIRES)),
            ),
            // An exact address with a port, with no expiry.
            (
                &[PRIVATE],
                2,
                ByLevel,
                ALWAYS,
                applied(vec![origin(PRIVATE)], 2, &[], None),
            ),
            // A Full site card's named choice keeps every hazard ...
            (
                &[FIRST],
                2,
                FullSite,
                SITE,
                applied(vec![origin(FIRST)], 4, &HazardClass::ALL, Some(EXPIRES)),
            ),
            // ... and its public choice is Edit with none.
            (
                &[FIRST],
                2,
                FullSite,
                PUBLIC,
                applied(vec![WebsiteScope::AllPublicSites], 3, &[], Some(EXPIRES)),
            ),
            // A domain chosen under today's rule.
            (
                &[FIRST],
                2,
                ByLevel,
                ALWAYS,
                applied(
                    vec![WebsiteScope::Domain("example.org".into())],
                    2,
                    &[],
                    None,
                ),
            ),
        ];
        for (origins, tier, mode, choice, expected) in cases {
            let fixture = Fixture::new(false);
            fixture.writer_settings(mode, true);
            fixture.raised("ahead");
            let reply = fixture.request_sites(origins, tier, &[]).await;
            assert_eq!(reply["ask_id"], "ahead", "{reply}");
            assert_eq!(
                fixture.effect("ahead"),
                None,
                "a pending card has no effect"
            );
            fixture.answer_at("ahead", choice, STARTED).await;
            let rows = fixture.writer_rows();
            assert_eq!(rows.len(), origins.len(), "{choice}: {rows:?}");
            let Some(WebsiteEffect::Applied(want)) = &expected else {
                unreachable!()
            };
            // The rows themselves carry the same terms the effect records.
            for row in &rows {
                assert_eq!(row.max_level, want.ceiling);
                assert_eq!(row.granted_at_ms, want.started_at_ms);
                assert_eq!(row.expires_at_ms, want.expires_no_later_than_ms);
            }
            let Some(WebsiteEffect::Applied(got)) = fixture.effect("ahead") else {
                panic!("{choice}: no applied effect")
            };
            let mut got_scopes = got.scopes.clone();
            let mut want_scopes = want.scopes.clone();
            got_scopes.sort_by_key(|scope| format!("{scope:?}"));
            want_scopes.sort_by_key(|scope| format!("{scope:?}"));
            assert_eq!(got_scopes, want_scopes, "{choice}");
            assert_eq!(
                AppliedWebsite {
                    scopes: Vec::new(),
                    ..got
                },
                AppliedWebsite {
                    scopes: Vec::new(),
                    ..want.clone()
                },
                "{choice}"
            );
            assert_eq!(fixture.writes(), 1);
        }
    }

    #[tokio::test]
    async fn the_saved_effect_names_only_the_installed_scope_and_terms() {
        let fixture = Fixture::new(false);
        fixture.raised("ahead");
        fixture.request_sites(&[PRIVATE], 2, &[]).await;
        fixture.answer_at("ahead", SITE, STARTED).await;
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
                "scopes":[{"kind":"origin","value":PRIVATE}],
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
            fixture.raised("ahead");
            fixture.request_sites(&[FIRST], 2, &[]).await;
            let decline = fixture.planes.consent.raised("ahead").unwrap().decline_id;
            let choice = match case {
                "declined" => decline.as_str(),
                "expired" => {
                    // The person chose in time, but the answer is read after
                    // its 30 minutes ended.
                    fixture.advance_ms(31 * 60_000);
                    SITE
                }
                "store_refused" => {
                    fixture
                        .grant_storage
                        .refuse
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    SITE
                }
                _ => {
                    // One millisecond of the 30 minutes is left when the grant
                    // write begins, and the write uses it up.
                    let now = fixture.planes.management.agent_grants().now_ms();
                    fixture.advance_ms(EXPIRES - 1 - 2 - now);
                    *fixture.grant_storage.advance_on_save.lock().unwrap() =
                        Some(fixture.clock.clone());
                    *fixture.grant_storage.suspend_on_save.lock().unwrap() =
                        Some(fixture.uptime.clone());
                    SITE
                }
            };
            fixture.answer_at("ahead", choice, STARTED).await;
            if case == "expired_during_save" {
                assert_eq!(fixture.writes(), 1, "the rows were written");
                assert_eq!(fixture.planes.management.agent_grants().now_ms(), EXPIRES);
            }
            assert!(fixture.writer_rows().is_empty(), "{case}");
            assert_eq!(
                fixture.effect("ahead"),
                Some(WebsiteEffect::NotApplied),
                "{case}"
            );
            assert!(fixture.planes.consent.raised("ahead").unwrap().applied);
        }
    }

    #[tokio::test]
    async fn an_in_call_answer_records_its_effect_once_across_replay() {
        let fixture = Fixture::new(false);
        let (ended, settled) = fixture.in_call_frozen(&[FIRST, SECOND], SITE, || {}).await;
        assert!(matches!(ended, InCall::Settled(Ending::Granted { .. })));
        assert!(matches!(settled, BrowserGrantSettlement::Granted(_)));
        let expected = applied(vec![origin(FIRST), origin(SECOND)], 2, &[], Some(EXPIRES));
        assert_eq!(fixture.effect("held"), expected);
        let rows = fixture.writer_rows();
        assert_eq!(rows.len(), 2);

        // The feed delivers the same answer again: nothing is re-applied and
        // the recorded effect is unchanged.
        fixture.answer_at("held", SITE, STARTED).await;
        assert_eq!(fixture.writer_rows(), rows);
        assert_eq!(fixture.writes(), 1);
        assert_eq!(fixture.effect("held"), expected);
    }

    /// The delivered record's elapsed time counts even if the Approvals route
    /// didn't advertise that it could send one.
    #[tokio::test]
    async fn profile_writer_uses_the_elapsed_time_the_record_carries() {
        use crate::cingulate_client::features::CingulateFeatures;
        use crate::website_grants::BrowserGrantChoice::{OriginAlways, SiteThirtyMinutes};
        for (option, choice, capability, granted) in [
            (SITE, SiteThirtyMinutes, false, true),
            (SITE, SiteThirtyMinutes, true, true),
            (ALWAYS, OriginAlways, false, true),
        ] {
            let fixture = Fixture::new(false);
            fixture.service.report_features(Some(CingulateFeatures {
                answer_uptime: capability,
                ..Default::default()
            }));
            let (_, settlement) = fixture.in_call_frozen(&[FIRST], option, || {}).await;
            let case = format!("{choice:?}, capability={capability}");
            assert_eq!(
                settlement,
                if granted {
                    BrowserGrantSettlement::Granted(choice)
                } else {
                    BrowserGrantSettlement::NotGranted
                },
                "{case}"
            );
            assert_eq!(fixture.writer_rows().len(), usize::from(granted), "{case}");
            if !granted {
                assert_eq!(fixture.effect("held"), Some(WebsiteEffect::NotApplied));
            }
        }
    }

    #[tokio::test]
    async fn a_failed_effect_save_keeps_the_grant_and_a_replay_never_reapplies_it() {
        let fixture = Fixture::new(false);
        let path = fixture.registry_path();
        let kept = fixture.root.join("kept.json");
        let (ended, settled) = fixture
            .in_call_frozen(&[FIRST], ALWAYS, || {
                // Every registry save fails from here on: the effect's own
                // save and the applied mark after it.
                std::fs::rename(&path, &kept).unwrap();
                std::fs::create_dir(&path).unwrap();
            })
            .await;
        assert!(matches!(ended, InCall::Settled(Ending::Granted { .. })));
        assert!(matches!(settled, BrowserGrantSettlement::Granted(_)));
        let rows = fixture.writer_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(fixture.writes(), 1);
        let expected = applied(
            vec![WebsiteScope::Domain("example.org".into())],
            2,
            &[],
            None,
        );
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
        fixture.answer_at("held", ALWAYS, STARTED).await;
        assert_eq!(fixture.writer_rows(), rows);
        assert_eq!(fixture.writes(), 1, "the replay wrote no grant");
        assert_eq!(fixture.effect("held"), expected);
        assert!(fixture.planes.consent.raised("held").unwrap().applied);
    }
}

fn everyday_features(
    approvals_decides: bool,
) -> crate::cingulate_client::features::CingulateFeatures {
    crate::cingulate_client::features::CingulateFeatures {
        option_group: true,
        card_picks: true,
        answer_uptime: true,
        card_check_setting: approvals_decides,
        ..Default::default()
    }
}

/// An open question can be joined exactly if the second call would file the
/// same card. An answer without `presence` counts on an everyday card.
#[tokio::test]
async fn our_device_check_setting_separates_open_cards_only_while_approvals_cannot_decide() {
    for approvals_decides in [false, true] {
        let fixture = Fixture::new(false);
        fixture
            .service
            .report_features(Some(everyday_features(approvals_decides)));
        fixture.raised("first");
        assert_eq!(
            fixture.request_sites(&[FIRST], 2, &[]).await["ask_id"],
            "first"
        );
        fixture.planes.approvals.write().unwrap().device_check = true;
        if !approvals_decides {
            fixture.service.then(
                "consent.request",
                Reply::Result(json!({"elicitation_id":"checked"})),
            );
        }
        assert_eq!(
            fixture.held_offer(&[FIRST], 2, false).await.unwrap(),
            if approvals_decides {
                "first"
            } else {
                "checked"
            }
        );
        if !approvals_decides {
            continue;
        }
        assert_eq!(fixture.request_params(0)["everyday"], true);
        fixture.settle_choice("first", SITE).await;
        let [row] = fixture.writer_rows().try_into().unwrap();
        assert_eq!(row.card_ref.as_deref(), Some("first"));
    }
}

/// After Approvals is updated, a card filed with our own demand stays
/// readable, but it always asks, so an everyday call must not join it.
#[tokio::test]
async fn a_checked_card_from_before_the_update_is_answered_but_not_joined() {
    let fixture = Fixture::new(false);
    fixture.planes.approvals.write().unwrap().device_check = true;
    fixture
        .service
        .report_features(Some(everyday_features(false)));
    fixture.raised("before");
    fixture.request_sites(&[FIRST], 2, &[]).await;
    assert_eq!(fixture.request_params(0)["require_presence"], true);
    assert!(fixture
        .planes
        .consent
        .raised("before")
        .unwrap()
        .subject
        .ends_with(":require_presence=true"));

    fixture
        .service
        .report_features(Some(everyday_features(true)));
    fixture.service.then(
        "consent.request",
        Reply::Result(json!({"elicitation_id":"after"})),
    );
    assert_eq!(
        fixture.held_offer(&[FIRST], 2, false).await.unwrap(),
        "after"
    );
    let after = fixture.request_params(1);
    assert_eq!(after["everyday"], true);
    assert!(after.get("require_presence").is_none(), "{after}");

    fixture.settle_choice("before", SITE).await;
    let [row] = fixture.writer_rows().try_into().unwrap();
    assert_eq!(row.card_ref.as_deref(), Some("before"));
}
