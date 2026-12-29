use super::*;
use crate::cingulate_client::features::{discover, test_answer_uptime, CingulateFeatures};
use subc_protocol::manifest::CapabilityDeclarations;

#[tokio::test]
async fn catalog_discovery_decodes_protocol_types_and_rechecks_absent_error_and_present_peers() {
    use subc_control::{CatalogEntry, ClientControlRequest, ClientControlResponse};
    use subc_transport::{read_frame, write_frame};
    for mode in [
        "answer-uptime-only",
        "no-catalog-reply",
        "absent",
        "error",
        "no-cingulate-entry",
        "undeclared",
        "present",
        "single-use-only",
        "no-expiry-only",
        "secret-use-only",
        "picks-only",
        "presence-only",
        "preview-only",
        "preview-once-only",
        "option-presence-only",
        "other-module",
        "unknown",
        "malformed",
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        let peer = tokio::spawn(async move {
            let frame = read_frame(&mut server).await.unwrap().unwrap();
            assert_eq!((frame.header.channel, frame.header.epoch), (0, 0));
            let request: ClientControlRequest = serde_json::from_slice(&frame.body).unwrap();
            assert_eq!(
                request,
                ClientControlRequest::CatalogList {
                    module_id: Some("cingulate".into())
                }
            );
            if mode == "no-catalog-reply" {
                return;
            }
            let mut entry = CatalogEntry::new(
                if mode == "other-module" {
                    "unrelated"
                } else {
                    "cingulate"
                },
                vec![],
                vec![],
            )
            .with_capabilities(Some(CapabilityDeclarations {
                provides: match mode {
                    // A capability list on an error frame is not an advertisement.
                    "present" | "error" => vec![
                        "consent-option-group/v1".into(),
                        "consent-single-use/v1".into(),
                        "consent-no-expiry/v1".into(),
                        "secret-use-approval/v1".into(),
                        "consent-card-picks/v1".into(),
                        "card-presence/v1".into(),
                        "answer-uptime/v1".into(),
                    ],
                    "answer-uptime-only" => vec!["answer-uptime/v1".into()],
                    "single-use-only" => vec!["consent-single-use/v1".into()],
                    "no-expiry-only" => vec!["consent-no-expiry/v1".into()],
                    "secret-use-only" => vec!["secret-use-approval/v1".into()],
                    "picks-only" => vec!["consent-card-picks/v1".into()],
                    "presence-only" => vec!["card-presence/v1".into()],
                    "preview-only" => vec!["transient-preview/v1".into()],
                    "preview-once-only" => vec!["transient-preview-once/v1".into()],
                    "option-presence-only" => vec!["option-presence/v1".into()],
                    "unknown" => vec![
                        "consent-single-use/v10".into(),
                        "consent-no-expiry/v10".into(),
                        "secret-use-approval/v10".into(),
                        "consent-card-picks/v10".into(),
                        "card-presence/v10".into(),
                        "transient-preview-once/v10".into(),
                        "option-presence/v10".into(),
                        "option-presence".into(),
                        "answer-uptime/v10".into(),
                        "answer-uptime/v1-extra".into(),
                        "Answer-uptime/v1".into(),
                    ],
                    "other-module" => vec![
                        "consent-option-group/v1".into(),
                        "consent-single-use/v1".into(),
                        "consent-no-expiry/v1".into(),
                        "secret-use-approval/v1".into(),
                        "consent-card-picks/v1".into(),
                        "card-presence/v1".into(),
                        "transient-preview-once/v1".into(),
                        "option-presence/v1".into(),
                        "answer-uptime/v1".into(),
                    ],
                    _ => vec![],
                },
                requires: vec![],
                must_never_reach: vec![],
            }));
            if mode == "undeclared" {
                entry = entry.with_capabilities(None);
            }
            let response = ClientControlResponse::CatalogList {
                generation: 1,
                modules: if mode == "no-cingulate-entry" {
                    vec![]
                } else {
                    vec![entry]
                },
                subc_ops: vec![],
            };
            let body = if mode == "malformed" {
                b"{}".to_vec()
            } else {
                serde_json::to_vec(&response).unwrap()
            };
            let reply = subc_protocol::Frame::build(
                if mode == "error" {
                    subc_protocol::FrameType::Error
                } else {
                    subc_protocol::FrameType::Response
                },
                crate::control_flags(),
                0,
                0,
                frame.header.corr,
                body,
            )
            .unwrap();
            write_frame(&mut server, &reply).await.unwrap();
        });
        let features = discover(&mut client).await;
        assert_eq!(
            features,
            match mode {
                "present" => Some(CingulateFeatures {
                    option_group: true,
                    single_use: true,
                    no_expiry: true,
                    secret_use_approval: true,
                    card_picks: true,
                    card_pick_layers: false,
                    card_presence: true,
                    transient_preview_once: false,
                    option_presence: false,
                    deny_revoke_check: false,
                    answer_uptime: true,
                    card_check_setting: false,
                    permissions_sign: false,
                    option_grant: false,
                    own_cards: false,
                    history_removals: Some(false),
                    history_given: Some(false),
                    card_words: false,
                }),
                "answer-uptime-only" => test_answer_uptime(),
                "single-use-only" => Some(CingulateFeatures {
                    single_use: true,
                    ..Default::default()
                }),
                "no-expiry-only" => Some(CingulateFeatures {
                    no_expiry: true,
                    ..Default::default()
                }),
                "secret-use-only" => Some(CingulateFeatures {
                    secret_use_approval: true,
                    ..Default::default()
                }),
                "picks-only" => Some(CingulateFeatures {
                    card_picks: true,
                    ..Default::default()
                }),
                "presence-only" => Some(CingulateFeatures {
                    card_presence: true,
                    ..Default::default()
                }),
                "preview-once-only" => Some(CingulateFeatures {
                    transient_preview_once: true,
                    ..Default::default()
                }),
                "option-presence-only" => Some(CingulateFeatures {
                    option_presence: true,
                    ..Default::default()
                }),
                "absent" | "preview-only" | "no-cingulate-entry" | "undeclared"
                | "other-module" | "unknown" => Some(CingulateFeatures::default()),
                _ => None,
            }
            .map(|expected: CingulateFeatures| CingulateFeatures {
                // Only an entry of Approvals can say no to it.
                history_removals: (!matches!(mode, "no-cingulate-entry" | "other-module"))
                    .then_some(false),
                history_given: (!matches!(mode, "no-cingulate-entry" | "other-module"))
                    .then_some(false),
                ..expected
            }),
            "{mode}"
        );
        peer.await.unwrap();
    }
}

#[test]
fn a_parsed_only_record_has_no_verified_answer_uptime() {
    let raw = json!({
        "elicitation_id":"example",
        "state":"answered",
        "answered_choice_id":"allow_30m",
        "answered_uptime_ms":25,
    });
    let parsed = Record::parse(raw.clone()).unwrap();
    assert_eq!(parsed.answered_uptime_ms(), None);
    assert_eq!(parsed.raw, raw);

    let received = parsed.received_at(Some(26_000_000));
    assert_eq!(received.answered_uptime_ms(), Some(25));
    assert_eq!(received.received_uptime_ns, Some(26_000_000));
    assert_eq!(received.raw, raw);
}

async fn check_filed_cards(reported: Option<CingulateFeatures>, full: bool) {
    for (kind, name, body, deadline) in cards_with_standing(true)
        .into_iter()
        .filter(|(kind, ..)| *kind != CardKind::SecretUse)
    {
        let service = ScriptedCingulate::new();
        service.report_features(reported);
        service.then(wire::CONSENT_REQUEST, created());
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let (live, _) = live_call("head-features");
        let mut session = desk.session(&live).await.unwrap();
        let card = request_for(kind, &body, deadline);
        let mut expected = card.params.clone();
        if !full {
            expected["options"]
                .as_array_mut()
                .unwrap()
                .retain(|option| option["group"] != "danger");
        }
        let supports_single_use = reported.is_some_and(|features| features.single_use);
        if supports_single_use && matches!(kind, CardKind::LoginCapture | CardKind::LoginImport) {
            expected["single_use"] = serde_json::Value::Bool(true);
        }
        let id = session.raise_fixture(card.clone(), name).await.unwrap();
        let sent = &service.calls()[0].1;
        assert_eq!(*sent, expected, "{name}");
        crate::consent_card::core_verdict(sent).unwrap();
        let raised = desk.raised(&id).unwrap();
        assert_eq!(
            raised.grant_ids,
            sent["options"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|option| option["effect"] == "grant")
                .map(|option| option["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        );
        if !full {
            assert!(
                sent["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|option| option.get("group").is_none()),
                "{name}"
            );
            for forbidden in [
                "computer_30m",
                "computer_always",
                "allow_all_sites_30m",
                "allow_all_sites_always",
            ] {
                let record = Record::parse(
                    json!({"elicitation_id":id,"state":"answered","answered_choice_id":forbidden}),
                )
                .unwrap();
                assert_eq!(
                    Ending::of_record(&record, &raised),
                    Some(Ending::Declined {
                        choice_id: forbidden.into()
                    })
                );
            }
        }
    }
}

#[tokio::test]
async fn changed_website_grant_choices_are_not_sent_to_the_peer() {
    use crate::website_grants::BrowserGrantChoice::{AllSitesThirtyMinutes, SiteThirtyMinutes};
    let body = crate::user_browser::website_offer::requested_site_question(
        "https://example.com",
        1,
        &Default::default(),
        &[SiteThirtyMinutes, AllSitesThirtyMinutes],
    );
    let card = request_for(
        CardKind::UserBrowserSite,
        &body,
        crate::user_browser::CONSENT_DEADLINE,
    );
    let service = ScriptedCingulate::new();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let (live, _) = live_call("head-features");
    let mut session = desk.session(&live).await.unwrap();
    let ids = session.delivered_grant_ids(&card);
    assert_eq!(ids, ["allow_30m", "allow_all_sites_30m"]);
    service.report_features(Some(CingulateFeatures::default()));
    let store = crate::agent_grants::AgentGrants::in_memory(Some("test-machine".into()));
    assert!(matches!(
        session
            .raise_with_grant_ids(card.grant(), "site", &ids, &store)
            .await,
        Err(Ending::DeliveryFailed)
    ));
    assert!(service.calls().is_empty());
}

#[tokio::test]
async fn old_or_unknown_cingulate_receives_only_safe_options_and_records_only_safe_answers() {
    check_filed_cards(None, false).await;
    check_filed_cards(
        Some(CingulateFeatures {
            option_group: false,
            single_use: false,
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
            history_removals: Some(false),
            history_given: Some(false),
            card_words: false,
        }),
        false,
    )
    .await;
}

#[tokio::test]
async fn supporting_cingulate_receives_the_full_card_and_records_danger_answers() {
    check_filed_cards(
        Some(CingulateFeatures {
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
            history_removals: Some(false),
            history_given: Some(false),
            card_words: false,
        }),
        true,
    )
    .await;
}

#[tokio::test]
async fn website_and_app_device_checks_keep_their_picks_only_gate() {
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: false,
        ..Default::default()
    }));
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    for (kind, id) in [
        (CardKind::WebsiteAccessInCall, "el_website"),
        (CardKind::AppControl, "el_app"),
    ] {
        let mut reply = vector_result("cerebellum-ref-reply.json");
        reply["elicitation_id"] = json!(id);
        peer.then(wire::CONSENT_REQUEST, Reply::Result(reply));
        let raised_id = session
            .raise_fixture(vector_card(kind).everyday(true), "subject")
            .await
            .unwrap();
        assert_eq!(raised_id, id);
    }
    assert_eq!(
        desk.raised("el_website").unwrap().kind,
        CardKind::WebsiteAccessInCall
    );
    assert_eq!(desk.raised("el_app").unwrap().kind, CardKind::AppControl);
    assert_eq!(peer.calls().len(), 2);
    assert!(peer
        .calls()
        .iter()
        .all(|(_, params)| params["require_presence"] == true));
}

/// The whole request of every kind of card, by what Approvals can do and by
/// our own older setting. Only an everyday card changes with either.
#[tokio::test]
async fn only_everyday_cards_leave_the_device_check_to_approvals() {
    for (approvals_decides, setting, member) in [
        (false, false, None),
        (false, true, Some("require_presence")),
        (true, false, Some("everyday")),
        (true, true, Some("everyday")),
    ] {
        for (kind, name, body, deadline) in cards_with_standing(true) {
            let service = ScriptedCingulate::new();
            service.report_features(Some(CingulateFeatures {
                option_group: true,
                secret_use_approval: true,
                card_picks: true,
                card_check_setting: approvals_decides,
                ..Default::default()
            }));
            service.then(wire::CONSENT_REQUEST, created());
            let desk = ConsentDesk::new(Arc::new(service.clone()));
            let (live, _) = live_call("head-features");
            let mut session = desk.session(&live).await.unwrap();
            let mut card = request_for(kind, &body, deadline);
            let mut expected = card.params.clone();
            let everyday = matches!(
                kind,
                CardKind::WebsiteAccessInCall
                    | CardKind::WebsiteAccessInAdvance
                    | CardKind::UserBrowserSite
                    | CardKind::AppControl
                    | CardKind::Takeover
            );
            if everyday {
                card = card.everyday(setting);
                if let Some(member) = member {
                    expected[member] = json!(true);
                }
            }
            session.raise_fixture(card, name).await.unwrap();
            assert_eq!(
                service.calls()[0].1,
                expected,
                "{name}: approvals decides: {approvals_decides}, our setting: {setting}"
            );
        }
    }
}

/// Approvals may ask for the check on such cards, and a card without the mark
/// would then ask for less. So it isn't filed, and the next call reads the
/// catalog again.
#[tokio::test]
async fn an_everyday_card_waits_until_the_catalog_of_approvals_was_read() {
    let service = ScriptedCingulate::new();
    let desk = ConsentDesk::new(Arc::new(service.clone()));
    let (live, _) = live_call("head-features");
    for setting in [false, true] {
        service.report_features(None);
        let session = desk.session(&live).await.unwrap();
        assert_eq!(
            session.everyday_device_check(setting),
            Err(Ending::DeliveryFailed)
        );
        // An older version was read, and doesn't have the setting.
        service.report_features(Some(CingulateFeatures {
            card_picks: true,
            ..Default::default()
        }));
        let session = desk.session(&live).await.unwrap();
        assert_eq!(session.everyday_device_check(setting), Ok(setting));
    }
}

/// Our setting must not refuse a card over a missing capability that is
/// needed only when we demand the check ourselves.
#[tokio::test]
async fn an_everyday_card_needs_no_other_capability_when_approvals_decides() {
    for approvals_decides in [false, true] {
        let service = ScriptedCingulate::new();
        service.report_features(Some(CingulateFeatures {
            card_check_setting: approvals_decides,
            ..Default::default()
        }));
        if approvals_decides {
            service.then(wire::CONSENT_REQUEST, created());
        }
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let (live, _) = live_call("head-features");
        let mut session = desk.session(&live).await.unwrap();
        let raised = session
            .raise_fixture(vector_card(CardKind::AppControl).everyday(true), "subject")
            .await;
        if approvals_decides {
            raised.unwrap();
        } else {
            assert_eq!(raised, Err(Ending::NoCard(NoCard::DeviceCheckUnsupported)));
        }
    }
}
