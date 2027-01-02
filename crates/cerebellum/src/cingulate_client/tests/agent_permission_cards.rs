//! Exact request parameters exported for the phone UI and consent validator.

use super::*;
use crate::agent_grants::GrantHolder;
use crate::authorization::Severity;
use crate::consent_card::Urgency;
use crate::website_grants::BrowserGrantChoice;

fn holder(head: bool) -> GrantHolder {
    if head {
        GrantHolder::Head {
            agent_id: "agent-golden".into(),
        }
    } else {
        GrantHolder::Worker {
            agent_id: "agent-golden".into(),
            scope_ref: "worker-golden".into(),
        }
    }
}

fn exported() -> Vec<(String, FixtureCard)> {
    exported_for_capture(cfg!(all(windows, windows_agent_browser_reviewed)))
}

fn exported_for_capture(windows_backup: bool) -> Vec<(String, FixtureCard)> {
    let mut result = Vec::new();
    for head in [true, false] {
        let prefix = if head { "head" } else { "worker" };
        for (kind, name, body, deadline) in cards_with_standing_for_capture(head, windows_backup) {
            result.push((
                format!("{prefix}-{name}"),
                request_for(kind, &body, deadline),
            ));
        }
        let origins = vec!["https://example.com".into()];
        let choices = crate::permission_cards::browser_choices(
            &origins,
            &Default::default(),
            Severity::new(3, false, false),
            Some(&holder(head)),
            true,
        );
        for (kind, name, urgency) in [
            (
                CardKind::WebsiteAccessInCall,
                "website-public-in-call",
                Urgency::High,
            ),
            (
                CardKind::WebsiteAccessInAdvance,
                "website-public-in-advance",
                Urgency::Normal,
            ),
        ] {
            let body = crate::website_grants::website_offer::requested_question(
                &origins,
                &Default::default(),
                Severity::new(3, false, false),
                urgency,
                &choices,
            );
            result.push((
                format!("{prefix}-{name}.json"),
                request_for(kind, &body, crate::management::PHONE_CONSENT_DEADLINE),
            ));
        }
        for (tier, name) in [(1, "user-browser-ordinary"), (3, "user-browser-public")] {
            let body = cerebellum_chrome::for_tests::policy::requested_site_question(
                &origins[0],
                tier,
                &Default::default(),
                &crate::permission_cards::user_browser_choices(
                    &origins,
                    &Default::default(),
                    Severity::new(tier, false, false),
                    Some(&holder(head)),
                    true,
                    false,
                ),
            );
            result.push((
                format!("{prefix}-{name}.json"),
                request_for(CardKind::UserBrowserSite, &body, USER_BROWSER_SITE_DEADLINE),
            ));
        }
    }
    for head in [true, false] {
        let prefix = if head { "head" } else { "worker" };
        for (kind, name, body, deadline) in cards_with_standing_for_capture(head, windows_backup) {
            if matches!(kind, CardKind::LoginCapture | CardKind::LoginImport) {
                let card = request_for(kind, &body, deadline).for_features(
                    crate::cingulate_client::features::CingulateFeatures {
                        option_group: true,
                        single_use: true,
                        no_expiry: false,
                        secret_use_approval: false,
                        card_picks: false,
                        card_pick_layers: false,
                        card_presence: false,
                        transient_preview_once: false,
                        option_presence: false,
                        deny_revoke_check: false,
                        answer_uptime: false,
                        card_check_setting: false,
                        permissions_sign: false,
                        option_grant: false,
                        own_cards: false,
                        history_removals: None,
                        history_given: None,
                        card_words: false,
                        withdraw_person_stopped: false,
                    },
                );
                result.push((
                    format!(
                        "{prefix}-{}-single-use.json",
                        name.trim_end_matches(".json")
                    ),
                    card,
                ));
            }
        }
    }
    result
}

#[test]
fn exported_permission_cards_match_goldens_and_fail_closed() {
    use sha2::{Digest, Sha256};
    let default = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/agent-permission-cards");
    let output = std::env::var_os("CEREBELLUM_WRITE_AGENT_PERMISSION_CARDS");
    let write = output.is_some();
    let dir = match output.as_deref() {
        Some(path) if path != "1" => std::path::Path::new(path),
        _ => default.as_path(),
    };
    let windows_backup = !write && cfg!(all(windows, windows_agent_browser_reviewed));
    if write {
        let (_, card) = exported_for_capture(true)
            .into_iter()
            .find(|(name, _)| name == "head-login-capture.json")
            .unwrap();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("head-login-capture-windows-release.json"),
            format!("{}\n", serde_json::to_string_pretty(&card.params).unwrap()),
        )
        .unwrap();
    }
    let mut sums = String::new();
    let cards = exported_for_capture(windows_backup);
    assert_eq!(cards.len(), 32);
    for (name, card) in cards {
        assert_eq!(
            card.params.get("single_use") == Some(&serde_json::Value::Bool(true)),
            name.ends_with("-single-use.json"),
            "{name}"
        );
        if card.kind == CardKind::SecretUse {
            let expected: Value = serde_json::from_slice(include_bytes!(
                "../../../tests/vectors/secret-use-v1/consent.request.secret_use.json"
            ))
            .unwrap();
            assert_eq!(card.params, expected, "{name}");
        } else {
            assert_eq!(card.params["default"], card.decline_id, "{name}");
            assert_eq!(card.params["on_expiry"], "deny", "{name}");
            crate::consent_card::core_verdict(&card.params)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            let options = card.params["options"].as_array().unwrap();
            let safe = options
                .iter()
                .filter(|o| o["effect"] == "grant" && o["group"] != "danger")
                .count();
            assert!(safe > 0, "{name}");
            for option in options {
                let id = option["id"].as_str().unwrap();
                if id.starts_with("computer_") || id.starts_with("allow_all_sites_") {
                    assert_eq!(option["group"], "danger", "{name}: {id}");
                }
                if option["group"] == "danger" {
                    // Website answers disclose the chat exception and any lower access level.
                    let expected = match id {
                        "computer_always" => Some("Every app, with your mouse and keyboard. It still asks you for terminals, Slack, Discord and Telegram."),
                        "computer_30m" => Some("Every app, with your mouse and keyboard. In a terminal it can run any command as you."),
                        _ if card.params["title"].as_str().unwrap().contains(" do everything on ") => Some("There it can type, but not send. In Slack, Discord and Telegram, it still asks you before it types."),
                        _ => Some("In Slack, Discord and Telegram, it still asks you before it types."),
                    };
                    assert_eq!(option["detail"].as_str(), expected, "{name}: {id}");
                }
                if name.starts_with("worker-") {
                    assert!(!id.contains("always"), "{name}: {id}");
                }
            }
        }
        let bytes = format!("{}\n", serde_json::to_string_pretty(&card.params).unwrap());
        let shared_path = dir.join(&name);
        let windows_capture = windows_backup && uses_windows_capture_golden(card.kind);
        let windows_head = dir.join("head-login-capture-windows-release.json");
        let is_head_capture = name == "head-login-capture.json";
        if write && !windows_capture {
            std::fs::write(&shared_path, &bytes).unwrap();
        }
        let shared = std::fs::read_to_string(shared_path).unwrap();
        let expected = if windows_capture {
            let windows = std::fs::read_to_string(&windows_head).unwrap();
            if is_head_capture {
                windows
            } else {
                // The worker and single-use exports share the Windows prompt,
                // but every other field is still pinned by their original files.
                let mut params: Value = serde_json::from_str(&shared).unwrap();
                let windows: Value = serde_json::from_str(&windows).unwrap();
                params["prompt"] = windows["prompt"].clone();
                format!("{}\n", serde_json::to_string_pretty(&params).unwrap())
            }
        } else {
            shared.clone()
        };
        assert_eq!(expected, bytes, "{name}");
        sums.push_str(&format!(
            "{:x}  {name}\n",
            Sha256::digest(shared.as_bytes())
        ));
    }
    if write {
        std::fs::write(dir.join("SHA256SUMS"), &sums).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("SHA256SUMS")).unwrap(),
        sums
    );
}

#[test]
fn cingulate_single_use_vectors_pin_the_login_export_shape() {
    use sha2::{Digest, Sha256};

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors/consent-outcomes-refs-v1");
    let expected_pins = [
        (
            "single-use-non-boolean-refusal.json",
            "dbe1bb1c9f68e29419981ebcdeb75fe2f2cb3d3f4837c3cf9fb42afa9700a00f",
        ),
        (
            "single-use-non-consent-refusal.json",
            "dabe84da799654860a7bbdf11767f636fe1b51a870bb9ccfdc1e630bc5cc5ba0",
        ),
        (
            "single-use-outcomes-reply.json",
            "ddae72b743dd126ea4c795929185a5109d9313c91082ca1c3c1476035996945b",
        ),
        (
            "single-use-reply.json",
            "94c32b237b1a464812b81872e515537703e4140418158866cec6db06a78a0c74",
        ),
        (
            "single-use-request.json",
            "c439d04e5b2cbf1bd103b6b386c0d8a4040d3c76a742ad34a3fd4dbdbaba4c6c",
        ),
    ];
    let mut sums = String::new();
    for (name, expected) in expected_pins {
        let bytes = std::fs::read(dir.join(name)).unwrap();
        let actual = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(actual, expected, "{name}");
        sums.push_str(&format!("{actual}  {name}\n"));
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("SHA256SUMS")).unwrap(),
        sums
    );

    let request: Value =
        serde_json::from_slice(&std::fs::read(dir.join("single-use-request.json")).unwrap())
            .unwrap();
    let params = &request["params"];
    assert_eq!(params["kind"], "consent");
    assert_eq!(params["single_use"], true);
    assert_eq!(params["requester_ref"], "call-single-use");
    assert_single_use_position(params, "Cingulate request vector");

    let reply: Value =
        serde_json::from_slice(&std::fs::read(dir.join("single-use-reply.json")).unwrap()).unwrap();
    assert_eq!(reply["result"]["elicitation_id"], "el_1");
    let outcomes: Value =
        serde_json::from_slice(&std::fs::read(dir.join("single-use-outcomes-reply.json")).unwrap())
            .unwrap();
    let outcome = &outcomes["result"]["records"][0];
    assert_eq!(outcome["kind"], "consent");
    assert_eq!(outcome["single_use"], true);
    assert_eq!(outcome["requester_ref"], params["requester_ref"]);
    assert!(outcome.get("late").is_none());

    let login_exports: Vec<_> = exported()
        .into_iter()
        .filter(|(name, _)| name.ends_with("-single-use.json"))
        .collect();
    assert_eq!(login_exports.len(), 4);
    for (name, card) in login_exports {
        assert_eq!(card.params["kind"], params["kind"], "{name}");
        assert!(card.params["requester_ref"].is_string(), "{name}");
        assert_eq!(card.params["single_use"], params["single_use"], "{name}");
        assert_single_use_position(&card.params, &name);
    }
}

fn assert_single_use_position(params: &Value, context: &str) {
    let keys: Vec<_> = params
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let position = keys
        .iter()
        .position(|key| *key == "single_use")
        .unwrap_or_else(|| panic!("{context}: single_use is not a top-level request field"));
    assert_eq!(
        keys.get(position.wrapping_sub(1)),
        Some(&"scope"),
        "{context}"
    );
    assert_eq!(keys.get(position + 1), Some(&"target"), "{context}");
}

#[test]
fn cingulate_single_use_refusal_vectors_match_the_closed_request_checker() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors/consent-outcomes-refs-v1");
    let request: Value =
        serde_json::from_slice(&std::fs::read(dir.join("single-use-request.json")).unwrap())
            .unwrap();
    let non_consent: Value = serde_json::from_slice(
        &std::fs::read(dir.join("single-use-non-consent-refusal.json")).unwrap(),
    )
    .unwrap();
    let mut params = request["params"].clone();
    params["kind"] = json!("package");
    let refusal = crate::consent_card::core_verdict(&params).unwrap_err();
    assert_eq!(refusal.code, non_consent["code"]);
    assert_eq!(refusal.message, non_consent["message"]);

    let non_boolean: Value = serde_json::from_slice(
        &std::fs::read(dir.join("single-use-non-boolean-refusal.json")).unwrap(),
    )
    .unwrap();
    params = request["params"].clone();
    params["single_use"] = json!("yes");
    let refusal = crate::consent_card::core_verdict(&params).unwrap_err();
    assert_eq!(refusal.code, non_boolean["code"]);
    assert_eq!(refusal.message, non_boolean["message"]);
}

#[test]
fn danger_vectors_exercise_the_production_mapper_and_local_verdict() {
    use crate::cingulate_client::card::fixtures::validate_wire_vector;

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors/danger-option-group-v1");
    for name in [
        "file-card",
        "refuse-danger-default",
        "refuse-only-danger-grants",
        "refuse-unknown-group",
    ] {
        let vector: Value =
            serde_json::from_slice(&std::fs::read(dir.join(format!("{name}.json"))).unwrap())
                .unwrap();
        let params = &vector["request"];
        // The vendored vectors carry `app_30m` and `app_always`, which no
        // cerebellum producer emits and the app-control builder refuses. Map
        // them without the family checks so this test still exercises the
        // shared mapper's option-group, default and expiry rules.
        let mapped = validate_wire_vector(
            CardKind::AppControl,
            &json!({"params":params}),
            Duration::from_secs(60),
            None,
            None,
        );
        let verdict = crate::consent_card::core_verdict(params);
        if name == "file-card" {
            assert!(mapped.is_ok(), "{name}: {mapped:?}");
            assert!(verdict.is_ok(), "{name}: {verdict:?}");
        } else {
            assert!(mapped.is_err(), "{name}: mapper admitted forbidden card");
            assert_eq!(verdict.unwrap_err().code, vector["error"]["code"], "{name}");
        }
    }
}

#[test]
fn mapper_refuses_a_grant_default_or_expiry_allow() {
    let (_, _, body, deadline) = todays_cards().remove(0);
    let mut grant_default = body.clone();
    grant_default["params"]["default"] = json!("allow_30m");
    assert!(
        GrantCardRequest::website_access_in_call(&grant_default, deadline, None, None).is_err()
    );
    let mut expiry_allow = body;
    expiry_allow["params"]["on_expiry"] = json!("allow");
    assert!(GrantCardRequest::website_access_in_call(&expiry_allow, deadline, None, None).is_err());
}

#[test]
fn site_choices_limit_worker_lifetimes_and_withhold_all_sites_for_hazards_private_or_tier_four() {
    let worker = holder(false);
    let head = holder(true);
    let ordinary = Severity::new(3, false, false);
    let choices = |origin: &str, severity, hazards, holder| {
        crate::permission_cards::browser_choices(&[origin.into()], &hazards, severity, holder, true)
    };
    assert_eq!(
        choices(
            "https://example.com",
            ordinary,
            Default::default(),
            Some(&worker)
        ),
        vec![
            BrowserGrantChoice::SiteThirtyMinutes,
            BrowserGrantChoice::AllSitesThirtyMinutes
        ]
    );
    for (origin, severity, hazards) in [
        (
            "https://example.com",
            Severity::new(4, false, false),
            Default::default(),
        ),
        (
            "https://example.com",
            Severity::new(3, true, false),
            Default::default(),
        ),
        (
            "https://example.com",
            Severity::new(3, false, true),
            Default::default(),
        ),
        (
            "https://example.com",
            ordinary,
            std::collections::BTreeSet::from([
                crate::authorization::HazardClass::UnverifiedFormContents,
            ]),
        ),
        ("http://localhost", ordinary, Default::default()),
        ("http://10.0.0.5", ordinary, Default::default()),
        ("http://[::1]", ordinary, Default::default()),
    ] {
        assert_eq!(
            choices(origin, severity, hazards, Some(&head)),
            vec![
                BrowserGrantChoice::SiteThirtyMinutes,
                BrowserGrantChoice::OriginAlways
            ],
            "{origin}: {severity:?}"
        );
    }
    assert!(choices("https://example.com", ordinary, Default::default(), None).is_empty());
    assert!(crate::permission_cards::browser_choices(
        &["https://example.com".into()],
        &Default::default(),
        ordinary,
        Some(&head),
        false
    )
    .is_empty());
}

#[test]
fn user_browser_each_site_cards_never_offer_all_sites_or_danger() {
    for head in [true, false] {
        let origins = vec!["https://example.com".into()];
        let identity = holder(head);
        let choices = crate::permission_cards::user_browser_choices(
            &origins,
            &Default::default(),
            Severity::new(3, false, false),
            Some(&identity),
            true,
            false,
        );
        assert_eq!(
            choices,
            if head {
                vec![
                    BrowserGrantChoice::SiteThirtyMinutes,
                    BrowserGrantChoice::OriginAlways,
                ]
            } else {
                vec![BrowserGrantChoice::SiteThirtyMinutes]
            }
        );
    }
    for (name, card) in exported()
        .into_iter()
        .filter(|(_, card)| card.kind == CardKind::UserBrowserSite)
    {
        assert!(
            card.params["options"]
                .as_array()
                .unwrap()
                .iter()
                .all(|option| option["group"].is_null()
                    && !option["id"].as_str().unwrap().contains("all_sites")),
            "{name}"
        );
    }
}

#[tokio::test]
async fn profile_site_answers_keep_the_row_id_and_bind_worker_choices_before_filing() {
    // Both site lifetimes stay origin-scoped on a non-default port, so the
    // second answer replaces the same subject rather than adding a domain.
    let clock = Arc::new(crate::browser_standing_grants::ManualWallClock::at(100));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        crate::agent_grants::AgentGrants::in_memory(Some("machine-test".into()))
            .with_clock(clock.clone())
            .with_fixture_clock(uptime.clone()),
    );
    let plane = crate::management::ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ))
    .with_agent_grants(store.clone());
    for (head, temporary, permanent) in [
        (true, "allow_30m", Some("allow_origin_always")),
        (true, "allow_all_sites_30m", Some("allow_all_sites_always")),
        (false, "allow_30m", None),
        (false, "allow_all_sites_30m", None),
    ] {
        let identity = holder(head);
        let mut facts =
            crate::test_support::head_website_facts("conversation", identity.agent_id());
        let resolved = if head {
            None
        } else {
            use subc_protocol::scope::ScopeParent;
            let owner = Principal::Reserved {
                module_id: "prefrontal".into(),
            };
            facts.principal = Some(owner.clone());
            facts.scope = Some(
                ScopeStamp::new(owner.clone(), "worker-golden", 3, ScopeKind::Worker)
                    .with_owner_authorized(true)
                    .with_parent(Some(ScopeParent::new(owner, "head", 7))),
            );
            crate::permission_scope::resolve_worker(&facts, |_, _| async {
                let mut answer = crate::permission_scope_dispatch::test_support::live_head();
                answer["scope"]["ref"] = "head".into();
                answer["scope"]["attributes"]["agent_id"] = identity.agent_id().into();
                Some(answer)
            })
            .await
            .unwrap()
        };
        let origin = if temporary.contains("all_sites") {
            "https://example.com"
        } else {
            "https://example.com:8443"
        };
        let choices: Vec<&str> = std::iter::once(temporary).chain(permanent).collect();
        let mut grant_id = None;
        let before = store.live_rows(None, store.now_ms()).unwrap().len();
        // Prepare both offers before the first answer covers this request.
        // Filing and settling still happen in order against the same grant store.
        let mut questions = Vec::new();
        for _ in &choices {
            let (_, question) = plane
                .websites
                .open_browser_grant_on(&facts, vec![origin.into()], vec![], Some(3), true)
                .await
                .unwrap();
            questions.push(crate::management::Question::from(question.unwrap()));
        }
        for (round, (choice, mut question)) in choices.iter().zip(questions).enumerate() {
            crate::permission_scope::WORKER_HOLDER.sync_scope(resolved.clone(), || {
                question.bind_for_website_approval(&facts).unwrap();
            });
            let offered = question.body["params"]["options"].as_array().unwrap();
            assert!(offered.iter().any(|option| option["id"] == *choice));
            if !head {
                assert!(!offered
                    .iter()
                    .any(|option| option["id"].as_str().unwrap().contains("always")));
            }
            let (live, _) = live_call_for_stamp(&stamp("worker-golden", Some(identity.agent_id())));
            let service = ScriptedCingulate::new();
            service.then(
                "consent.request",
                Reply::Result(json!({"elicitation_id":question.ask_id})),
            );
            let desk = ConsentDesk::new(Arc::new(service));
            let mut session = desk.session(&live).await.unwrap();
            let subject = question.subject();
            let card = request_for(
                CardKind::WebsiteAccessInAdvance,
                &question.body,
                question.deadline,
            )
            .grant();
            let observed = plane
                .websites
                .begin_agent_website(
                    &desk,
                    live.session(),
                    question.browser().unwrap(),
                    &subject,
                    &session.delivered_grant_ids(&card),
                )
                .unwrap()
                .unwrap();
            let id = session
                .raise_grant(card, &subject, &store, false)
                .await
                .unwrap();
            plane
                .websites
                .register_agent_website(
                    question.browser().unwrap(),
                    desk.raised(&id).unwrap(),
                    observed,
                )
                .unwrap();
            clock.advance_ms(1);
            uptime.advance_ms(1);
            let record = Record::parse(json!({"elicitation_id":id,"state":"answered",
                "answered_choice_id":choice,"answered_at_ms":store.now_ms(),
                "answered_uptime_ms":uptime.now_ms()}))
            .unwrap()
            .received_at(store.arrival_uptime_ns());
            let result = plane
                .websites
                .settle_browser_grant_sync(
                    &id,
                    Some(&Ending::Granted {
                        choice_id: (*choice).into(),
                    }),
                    Some(crate::website_grants::WebsiteAnswer {
                        desk: &desk,
                        record: &record,
                        store: plane.agent_grants(),
                    }),
                )
                .unwrap();
            assert!(
                matches!(
                    result,
                    crate::website_grants::BrowserGrantSettlement::Granted(_)
                ),
                "{result:?}"
            );
            let rows = store.live_rows(None, store.now_ms()).unwrap();
            assert_eq!(rows.len(), before + 1);
            let row = rows
                .iter()
                .find(|row| {
                    row.holder == identity
                        && (row.subject == crate::agent_grants::GrantSubject::AllSites)
                            == temporary.contains("all_sites")
                })
                .unwrap();
            if let Some(id) = &grant_id {
                assert_eq!(&row.id, id);
            } else {
                grant_id = Some(row.id.clone());
            }
            assert_eq!(row.expires_at_ms.is_none(), round == 1);
            if round == 0 {
                assert_eq!(row.expires_at_ms, Some(row.granted_at_ms + 1_800_000));
            }
        }
    }
}

#[tokio::test]
async fn stripped_profile_danger_answers_never_mint_a_row() {
    let store = Arc::new(crate::agent_grants::AgentGrants::in_memory(Some(
        "machine-test".into(),
    )));
    let plane = crate::management::ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ))
    .with_agent_grants(store.clone());
    let facts = crate::test_support::head_website_facts("conversation", holder(true).agent_id());
    let (_, question) = plane
        .websites
        .open_browser_grant_on(
            &facts,
            vec!["https://example.com".into()],
            vec![],
            Some(3),
            true,
        )
        .await
        .unwrap();
    let mut question = crate::management::Question::from(question.unwrap());
    question.bind_for_website_approval(&facts).unwrap();
    plane.record_prepared_consent(&question, &question.ask_id);
    assert_eq!(
        plane
            .websites
            .settle_browser_grant_outcome(
                &question.ask_id,
                Some(&Ending::Declined {
                    choice_id: "allow_all_sites_30m".into()
                })
            )
            .await,
        crate::website_grants::BrowserGrantSettlement::UnrecognizedAnswer
    );
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
}

/// A reply read during a call carries the elapsed reading taken when it
/// arrived, and keeps it however long the record waits to be applied. A desk
/// without the grant store's clock records none, and never makes one up.
#[tokio::test]
async fn an_in_call_reply_keeps_the_elapsed_reading_of_its_arrival() {
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    for clocked in [true, false] {
        let service = ScriptedCingulate::new();
        service.then(
            "consent.get",
            Reply::Result(json!({"elicitation_id":"el_read","state":"pending"})),
        );
        let mut desk = ConsentDesk::new(Arc::new(service));
        if clocked {
            let grants = crate::agent_grants::AgentGrants::in_memory(None)
                .with_fixture_clock(uptime.clone());
            desk = desk.with_store_clock(&grants);
        }
        let (live, _) = live_call_for_stamp(&stamp("worker-golden", Some("agent-golden")));
        let mut session = desk.session(&live).await.unwrap();
        uptime.set_ms(7);
        let record = session.get("el_read").await.unwrap();
        uptime.advance_ms(5);
        let kept = record.clone();
        let expected = clocked.then_some(7_000_000);
        assert_eq!(record.received_uptime_ns, expected, "clocked={clocked}");
        assert_eq!(kept.received_uptime_ns, expected, "clocked={clocked}");
    }
}
