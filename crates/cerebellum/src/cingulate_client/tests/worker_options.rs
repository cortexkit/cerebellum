//! Exact worker option sets for the original card families, including single-use cards.

use super::*;

#[test]
fn legacy_generic_worker_card_kinds_have_only_thirty_minute_or_single_use_options() {
    let facts = crate::tests::management_bound_planes(1, 1)
        .routes
        .get(1, 1)
        .unwrap()
        .with_scope(Some(super::super::worker_vectors::worker_stamp()));
    assert!(crate::standing_offer_agent(&facts).is_none());
    let cards = cards_with_standing(crate::standing_offer_agent(&facts).is_some());
    let expected = [
        (CardKind::WebsiteAccessInCall, vec!["allow_30m", "deny"]),
        (CardKind::WebsiteAccessInAdvance, vec!["allow_30m", "deny"]),
        (
            CardKind::AppControl,
            vec!["allow_30m", "computer_30m", "deny"],
        ),
        (
            CardKind::Takeover,
            vec!["allow_once", "computer_30m", "deny"],
        ),
        (
            CardKind::LoginImport,
            vec!["transfer:chrome", "hand_off", "deny"],
        ),
        (CardKind::LoginCapture, vec!["allow", "deny"]),
        (CardKind::ProfileReidentification, vec!["allow", "deny"]),
        (CardKind::StuckProfileClearance, vec!["clear", "keep"]),
        (CardKind::UserBrowserSite, vec!["allow_30m", "deny"]),
    ];
    assert_eq!(cards.len(), legacy_card_kinds().count());
    assert_eq!(expected.len(), legacy_card_kinds().count() - 1);
    for (kind, _, body, deadline) in cards
        .into_iter()
        .filter(|(kind, ..)| *kind != CardKind::SecretUse)
    {
        let card = FixtureCard::from_body(kind, &body, deadline, None, None)
            .unwrap()
            .into_details();
        let ids: Vec<_> = card.params["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            expected.iter().find(|row| row.0 == kind).unwrap().1,
            "{kind:?}"
        );
        let raised = RaisedCard {
            elicitation_id: "el_worker".into(),
            session: LiveCall::with_hold_for_test(
                Some(&super::super::worker_vectors::worker_stamp()),
                Arc::new(TestHold(AtomicBool::new(true))),
            )
            .unwrap()
            .session()
            .clone(),
            kind,
            subject: "test".into(),
            grant_ids: card.grant_ids,
            decline_id: card.decline_id,
            next_steps: card.next_steps,
            applied: false,
            lifecycle: Default::default(),
        };
        for forbidden in [
            "allow_always",
            "allow_origin_always",
            "computer_always",
            "allow_all_sites_always",
        ] {
            let record = Record::parse(json!({"elicitation_id":"el_worker","state":"answered","answered_choice_id":forbidden})).unwrap();
            assert_eq!(
                Ending::of_record(&record, &raised),
                Some(Ending::Declined {
                    choice_id: forbidden.into()
                }),
                "{kind:?}: {forbidden}"
            );
        }
    }
}
