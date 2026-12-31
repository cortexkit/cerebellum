use super::*;
use crate::call_mode_tests::classic_stop as classic;
use crate::cingulate_client::{wire, Reply};

fn stop(key: &str) -> Value {
    json!({"name":"tool.withdraw","arguments":{"call_key":key,"reason":"person_stopped"}})
}

fn withdrawn(id: &str) -> Reply {
    Reply::Result(json!({"elicitation_id":id,"state":"withdrawn"}))
}

fn withdrawals(consent: &tests::ScriptedConsent) -> Vec<Value> {
    let calls = consent.script.calls();
    assert!(!calls
        .iter()
        .any(|(method, _)| method == wire::CONSENT_DETACH));
    calls
        .into_iter()
        .filter_map(|(method, params)| (method == wire::CONSENT_WITHDRAW).then_some(params))
        .collect()
}

fn classic_navigation() -> Frame {
    let mut body = navigate_request();
    body["call_key"] = json!(classic::CALL_KEY);
    request(8, 41, body)
}

#[tokio::test]
async fn classic_person_stop_closes_the_site_card_in_both_frame_orders() {
    for cancel_first in [false, true] {
        let (planes, consent, page, _) = fixture().await;
        classic::check_both_stop_frames(
            &planes,
            &consent.script,
            classic_navigation(),
            "browser-card",
            cancel_first,
        )
        .await;
        let yes = answered_accepted(&planes, "browser-card", "allow_30m");
        classic::check_late_answer_ignored(&planes, &consent.script, (8, 3), yes).await;
        assert_eq!(page.navigations.load(Ordering::SeqCst), 0);
        let grants = planes.management.agent_grants();
        assert!(grants.live_rows(None, grants.now_ms()).unwrap().is_empty());
    }
}

#[tokio::test]
async fn classic_person_stop_leaves_a_site_card_if_only_cancelled_or_already_timed_out() {
    for send_cancel in [false, true] {
        let (planes, consent, page, _) = fixture().await;
        let call = classic_navigation();
        let (called, waiting) = tokio::sync::oneshot::channel();
        let (_hold, reply) = tokio::sync::oneshot::channel();
        consent
            .script
            .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
        let (writer, mut outgoing) = mpsc::channel(8);
        let park = Duration::from_secs(30);
        crate::BROWSER_CONSENT_PARK_LIMIT
            .scope(park, handle_frame_for_test(call.clone(), &writer, &planes))
            .await
            .unwrap();
        tokio::time::timeout(HANG_GUARD, waiting)
            .await
            .unwrap()
            .unwrap();
        if send_cancel {
            // A plain withdrawal is an inquiry for a Classic call, not a cancellation.
            consent.feed(json!([]));
            assert_eq!(
                classic::withdraw(&planes, &call, false).await["answer"],
                "already_started"
            );
            assert!(!planes.cancellations.get((8, 3, 41)).unwrap().is_cancelled());
        }
        consent
            .script
            .then(wire::CONSENT_DETACH, classic::detach_reply("browser-card"));
        if send_cancel {
            handle_frame_for_test(crate::turn_stop_vectors::cancel(&call), &writer, &planes)
                .await
                .unwrap();
        } else {
            tokio::time::pause();
            tokio::time::advance(park + Duration::from_millis(1)).await;
            tokio::time::resume();
        }
        let reply = classic::next_reply(&mut outgoing).await;
        if !send_cancel {
            let result = decode(reply);
            assert_eq!(result["outcome"], "consent_pending", "{result}");
        }
        classic::stopped(&planes, &call).await;

        if !send_cancel {
            assert_eq!(
                classic::withdraw(&planes, &call, true).await["answer"],
                "withdrawn"
            );
        }
        let methods = consent.methods();
        assert_eq!(
            methods
                .iter()
                .filter(|m| *m == wire::CONSENT_DETACH)
                .count(),
            1
        );
        assert!(!methods.iter().any(|m| m == wire::CONSENT_WITHDRAW));
        assert!(planes.consent.raised("browser-card").is_some());
        assert_eq!(page.navigations.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn person_stop_closes_the_held_site_card_and_a_late_yes_cannot_be_used() {
    let (planes, consent, page, _) = fixture().await;
    start_navigation(&planes).await;
    consent
        .script
        .then(wire::CONSENT_WITHDRAW, withdrawn("browser-card"));
    let stopped = exchange(&planes, 9, 4, stop("held-navigation")).await;
    assert_eq!(decode(stopped), json!({"answer":"withdrawn"}));
    assert_eq!(
        withdrawals(&consent),
        [json!({"elicitation_id":"browser-card"})]
    );
    assert!(planes.consent.raised("browser-card").is_none());

    // Even if the service includes a late record for the old id when a new
    // card is being read, it cannot authorize the next call.
    consent.raises("new-browser-card");
    let mut next = navigate_request();
    next["call_key"] = json!("next-navigation");
    assert_held(&decode(exchange(&planes, 9, 5, next).await), "consent");
    consent.feed(json!([answered_accepted(
        &planes,
        "browser-card",
        "allow_30m"
    )]));
    let late = late_key(&planes, 9, "held-navigation").await;
    assert_eq!(late["entries"][0]["detail"]["consent"], "withdrawn");
    assert_eq!(consent.cards().len(), 2);
    assert_eq!(withdrawals(&consent).len(), 1);
    assert_eq!(page.navigations.load(Ordering::SeqCst), 0);
    let grants = planes.management.agent_grants();
    assert!(grants.live_rows(None, grants.now_ms()).unwrap().is_empty());
}

#[tokio::test]
async fn person_stop_leaves_a_shared_card_until_the_last_program_stops() {
    let (planes, consent, page, _) = fixture().await;
    start_navigation(&planes).await;
    let mut next = navigate_request();
    next["call_key"] = json!("second-navigation");
    consent.feed(json!([]));
    assert_held(&decode(exchange(&planes, 9, 4, next).await), "consent");
    assert_eq!(consent.cards().len(), 1);

    assert_eq!(
        decode(exchange(&planes, 9, 5, stop("held-navigation")).await)["answer"],
        "withdrawn"
    );
    assert!(withdrawals(&consent).is_empty());
    assert!(planes.consent.raised("browser-card").is_some());

    consent
        .script
        .then(wire::CONSENT_WITHDRAW, withdrawn("browser-card"));
    assert_eq!(
        decode(exchange(&planes, 9, 6, stop("second-navigation")).await)["answer"],
        "withdrawn"
    );
    assert_eq!(
        withdrawals(&consent),
        [json!({"elicitation_id":"browser-card"})]
    );
    assert_eq!(page.navigations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn person_stop_keeps_a_yes_confirmed_by_the_first_withdrawal() {
    let (planes, consent, page, _) = fixture().await;
    start_navigation(&planes).await;
    let answered = answered_accepted(&planes, "browser-card", "allow_30m");
    consent
        .script
        .then(wire::CONSENT_WITHDRAW, Reply::Result(answered.clone()));
    assert_eq!(
        decode(exchange(&planes, 9, 4, stop("held-navigation")).await)["answer"],
        "withdrawn"
    );

    consent.feed(json!([answered]));
    let late = late_key(&planes, 9, "held-navigation").await;
    assert_eq!(late["entries"][0]["detail"]["consent"], "withdrawn");
    assert_eq!(page.navigations.load(Ordering::SeqCst), 0);

    let mut next = navigate_request();
    next["call_key"] = json!("next-navigation");
    let reply = decode(exchange(&planes, 9, 5, next).await);
    assert_ne!(reply["outcome"], "consent_pending", "{reply}");
    assert_eq!(consent.cards().len(), 1);
    assert_eq!(withdrawals(&consent).len(), 1);
    assert_eq!(page.navigations.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn person_stop_while_the_site_card_is_being_filed() {
    let consent = tests::ScriptedConsent::new();
    consent.script.advertise_answer_uptime();
    let (filed, filed_request) = tokio::sync::oneshot::channel();
    let (give_id, receive_id) = tokio::sync::oneshot::channel();
    consent.script.then(
        wire::CONSENT_REQUEST,
        Reply::Controlled {
            called: filed,
            reply: receive_id,
        },
    );
    let (planes, page, _) =
        fixture_service(&consent, Planes::short_test_browser_config(), None).await;
    consent
        .script
        .then(wire::CONSENT_WITHDRAW, withdrawn("filing-card"));
    let running = exchange(&planes, 9, 3, navigate_request());
    let stopping = async {
        filed_request.await.unwrap();
        // The Stop reply is bounded even when Approvals has not sent the id.
        let response = exchange(&planes, 9, 4, stop("held-navigation")).await;
        assert_eq!(decode(response)["answer"], "already_started");
        give_id
            .send(json!({"elicitation_id":"filing-card","state":"pending"}))
            .unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        tokio::join!(running, stopping);
        while withdrawals(&consent).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("stopped filing is taken back");
    assert_eq!(
        withdrawals(&consent),
        [json!({"elicitation_id":"filing-card"})]
    );
    assert_eq!(page.navigations.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn person_stop_marks_the_card_even_when_the_settlement_lock_is_busy() {
    let (planes, consent, page, _) = fixture().await;
    start_navigation(&planes).await;
    let card = planes.consent.raised("browser-card").unwrap();
    let lock = planes.consent.settlement_lock(&card.session);
    let pass = lock.lock().await;
    let started = tokio::time::Instant::now();
    let reply = exchange(&planes, 9, 4, stop("held-navigation")).await;
    assert_eq!(decode(reply), json!({"answer":"withdrawn"}));
    assert!(started.elapsed() <= Duration::from_secs(5));
    assert!(withdrawals(&consent).is_empty());
    assert!(
        planes
            .consent
            .raised("browser-card")
            .unwrap()
            .lifecycle
            .taken_back
    );
    drop(pass);

    let answered = answered_accepted(&planes, "browser-card", "allow_30m");
    consent
        .script
        .then(wire::CONSENT_WITHDRAW, Reply::Result(answered.clone()));
    consent.feed(json!([answered]));
    let reply = late_key(&planes, 9, "held-navigation").await;
    assert_eq!(reply["entries"][0]["detail"]["consent"], "withdrawn");
    assert_eq!(page.navigations.load(Ordering::SeqCst), 0);
    assert_eq!(
        withdrawals(&consent),
        [json!({"elicitation_id":"browser-card"})]
    );

    consent.raises("new-browser-card");
    let mut next = navigate_request();
    next["call_key"] = json!("next-navigation");
    assert_held(&decode(exchange(&planes, 9, 5, next).await), "consent");
}
