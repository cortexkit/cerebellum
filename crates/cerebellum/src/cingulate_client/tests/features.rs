use super::*;
use crate::cingulate_client::features::CingulateFeatures;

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
    let body = cerebellum_chrome::for_tests::policy::requested_site_question(
        "https://example.com",
        1,
        &Default::default(),
        &[SiteThirtyMinutes, AllSitesThirtyMinutes],
    );
    let card = request_for(
        CardKind::UserBrowserSite,
        &body,
        cerebellum_chrome::for_tests::policy::CONSENT_DEADLINE,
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
            option_presence: false,
            transient_preview_once: false,
            deny_revoke_check: false,
            answer_uptime: false,
            card_check_setting: false,
            permissions_sign: false,
            option_grant: false,
            own_cards: false,
            history_removals: Some(false),
            history_given: Some(false),
            card_words: false,
            withdraw_person_stopped: false,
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
            option_presence: false,
            transient_preview_once: false,
            deny_revoke_check: false,
            answer_uptime: false,
            card_check_setting: false,
            permissions_sign: false,
            option_grant: false,
            own_cards: false,
            history_removals: Some(false),
            history_given: Some(false),
            card_words: false,
            withdraw_person_stopped: false,
        }),
        true,
    )
    .await;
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
