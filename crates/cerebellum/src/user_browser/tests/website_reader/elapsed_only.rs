//! The Your Chrome reader runs a temporary website permission only on the
//! elapsed clock: 30 minutes from this computer's acceptance of the answer,
//! bounded by the reply's arrival, never shortened or ended by wall time.

use super::*;
use crate::cingulate_client::features::CingulateFeatures;

/// An answer stamped `stamp` on the wall clock and accepted at elapsed `accepted`.
fn accepted_at(id: &str, choice: &str, stamp: u64, accepted: u64) -> Value {
    let mut record = answer(id, choice, Some(stamp));
    record["answered_uptime_ms"] = json!(accepted);
    record
}

#[tokio::test]
async fn chrome_direct_answer_uptime_capability_controls_timed_grants_only() {
    for (choice, capability, granted) in [
        (SITE, false, false),
        (SITE, true, true),
        (ALWAYS, false, true),
    ] {
        let (store, clock, uptime) = elapsed_store();
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        *fixture.site.clock.lock().unwrap() = Some(clock);
        *fixture.site.elapsed.lock().unwrap() = Some(uptime.clone());
        fixture.site.features.lock().unwrap().answer_uptime = capability;
        let tab = fixture.claim(1).await;
        let (result, cards) = fixture.snapshot(1, &tab, choice).await;
        let case = format!("{choice}, capability={capability}");
        assert_eq!(cards.len(), 1, "{case}");
        let answers = fixture.site.answers.lock().unwrap();
        assert_eq!(answers[0]["answered_uptime_ms"], MINUTE + 1, "{case}");
        assert_eq!(result["outcome"] == "ok", granted, "{case}: {result}");
        assert_eq!(rows(&store).len(), usize::from(granted), "{case}");
    }
}

#[tokio::test]
async fn chrome_delayed_answer_uptime_capability_is_read_on_the_receiving_route() {
    for (choice, receiving, granted) in [
        (SITE, Some(false), false),
        (SITE, None, false),
        (SITE, Some(true), true),
        (ALWAYS, None, true),
    ] {
        let (store, clock, uptime) = elapsed_store();
        let script = ScriptedCingulate::new().accept_execution_reports();
        script.report_features(Some(CingulateFeatures {
            answer_uptime: receiving != Some(true),
            ..Default::default()
        }));
        let card = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[choice]);
        let fixture = detach_offers(&store, &[card], Some(&script)).await;
        script.report_features(receiving.map(|answer_uptime| CingulateFeatures {
            answer_uptime,
            ..Default::default()
        }));
        uptime.advance_ms(2 * MINUTE);
        clock.advance_ms(2 * MINUTE);
        let record = accepted_at("el_timed", choice, T + MINUTE, 2 * MINUTE);
        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[record],"cursor":1})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"ok":true})));
        crate::computer_grants::tests::drain_call(&fixture.planes, 1, 1).await;
        let case = format!("{choice}, receiving capability={receiving:?}");
        assert_eq!(rows(&store).len(), usize::from(granted), "{case}");
        if !granted {
            assert_eq!(
                effect(&fixture, "el_timed"),
                Some(WebsiteEffect::NotApplied)
            );
        }
    }
}

#[tokio::test]
async fn a_new_chrome_card_is_not_blocked_by_an_expired_timed_rows_receipt() {
    let (store, wall, uptime) = elapsed_store();
    let stamp = T + 120 * MINUTE;
    wall.set_ms_for_test(stamp - MINUTE);
    let first = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
    let fixture = detach_offers(&store, &[first], None).await;
    uptime.advance_ms(MINUTE);
    let settlement = stamp - 60 * MINUTE;
    wall.set_ms_for_test(settlement);
    drain(
        &fixture,
        vec![accepted_at("el_timed", SITE, stamp, 2 * MINUTE)],
    )
    .await;
    assert_eq!(rows(&store).len(), 1);
    let receipt = fixture.planes.consent.raised("el_timed").unwrap();
    assert!(receipt.applied);
    uptime.advance_ms(30 * MINUTE);
    assert!(rows(&store).is_empty());

    // The new request observes the exact same row and receipt after its lease
    // ended, even though its wall stamp and the receipt both look too recent.
    wall.set_ms_for_test(settlement - MINUTE);
    let fresh = saved_card("el_fresh", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
    let fixture = detach_offers(&store, &[receipt, fresh], None).await;
    wall.advance_ms(1);
    uptime.advance_ms(1);
    drain(
        &fixture,
        vec![accepted_at(
            "el_fresh",
            SITE,
            store.now_ms(),
            uptime.now_ms(),
        )],
    )
    .await;
    let current = rows(&store);
    assert_eq!(
        current.len(),
        1,
        "the fresh timed answer did not install a row"
    );
    assert_eq!(current[0].card_ref.as_deref(), Some("el_fresh"));
}

#[tokio::test]
async fn fresh_chrome_answer_after_a_setback_can_follow_a_consumed_receipt_without_a_row() {
    const ORIGIN_WITH_PORT: &str = "https://example.com:8443";
    for choice in [SITE, ALWAYS] {
        let (store, wall, uptime) = elapsed_store();
        let first = saved_card("el_first", ORIGIN_WITH_PORT, Browse, &[SITE]);
        let fixture = detach_offers(&store, &[first], None).await;
        wall.advance_ms(MINUTE);
        uptime.advance_ms(MINUTE);
        let first_stamp = store.now_ms();
        drain(
            &fixture,
            vec![answer_accepted(&store, "el_first", SITE, Some(first_stamp))],
        )
        .await;
        let [first] = rows(&store).try_into().unwrap();
        let receipt = fixture.planes.consent.raised("el_first").unwrap();
        assert!(receipt.applied);
        assert!(store.revoke(&first.id, store.now_ms()).unwrap());

        wall.set_ms_for_test(T - 60 * MINUTE);
        let fresh = saved_card("el_fresh", ORIGIN_WITH_PORT, Edit, &[choice]);
        let fixture = detach_offers(&store, &[receipt, fresh], None).await;
        wall.advance_ms(MINUTE);
        uptime.advance_ms(MINUTE);
        assert!(store.now_ms() < first_stamp);
        drain(
            &fixture,
            vec![answer_accepted(
                &store,
                "el_fresh",
                choice,
                Some(store.now_ms()),
            )],
        )
        .await;
        let rows = rows(&store);
        assert_eq!(rows.len(), 1, "fresh {choice} answer did not install a row");
        assert_ne!(rows[0].id, first.id);
        assert_eq!(rows[0].card_ref.as_deref(), Some("el_fresh"));
        assert_eq!(rows[0].expires_at_ms.is_some(), choice == SITE);
    }
}

#[tokio::test]
async fn timestamped_revoke_retires_an_expired_chrome_id_before_timed_settlement() {
    check_revoke_before_chrome_settlement(SITE, false).await;
}

#[tokio::test]
async fn timestamped_revoke_retires_an_expired_chrome_id_before_always_settlement() {
    check_revoke_before_chrome_settlement(ALWAYS, false).await;
}

#[tokio::test]
async fn operator_revoke_retires_an_expired_chrome_id_before_settlement() {
    for choice in [SITE, ALWAYS] {
        check_revoke_before_chrome_settlement(choice, true).await;
    }
}

async fn check_revoke_before_chrome_settlement(choice: &str, operator: bool) {
    // At a non-default port both choices replace the same origin row.
    const ORIGIN_WITH_PORT: &str = "https://example.com:8443";
    let (store, wall, uptime) = elapsed_store();
    let first = saved_card("el_old", ORIGIN_WITH_PORT, Browse, &[SITE]);
    let fixture = detach_offers(&store, &[first], None).await;
    wall.advance_ms(MINUTE);
    uptime.advance_ms(MINUTE);
    drain(
        &fixture,
        vec![answer_accepted(
            &store,
            "el_old",
            SITE,
            Some(store.now_ms()),
        )],
    )
    .await;
    let [old] = rows(&store).try_into().unwrap();
    let receipt = fixture.planes.consent.raised("el_old").unwrap();
    wall.advance_ms(28 * MINUTE);
    uptime.advance_ms(28 * MINUTE);
    let upgrade = saved_card("el_pending", ORIGIN_WITH_PORT, Edit, &[choice]);
    let fixture = detach_offers(&store, &[receipt, upgrade], None).await;
    wall.advance_ms(MINUTE);
    uptime.advance_ms(MINUTE);
    let pending = answer_accepted(&store, "el_pending", choice, Some(store.now_ms()));
    assert_eq!(rows(&store), vec![old.clone()]);

    // Apply the revoke after the predecessor expires, but before reading
    // the answer that was already accepted for its replacement.
    let requested = store.now_ms();
    wall.advance_ms(MINUTE);
    uptime.advance_ms(MINUTE);
    assert!(rows(&store).is_empty());
    if operator {
        let reply = crate::permissions::operator_revoke_response(&fixture.planes, &old.id).await;
        assert_eq!(reply, serde_json::json!({"outcome": "revoked"}));
    } else {
        let outcome = crate::permissions::revoke(
            &fixture.planes,
            &old.id,
            Some(requested),
            crate::email_rules::DenialCheck::Absent,
        )
        .await
        .unwrap();
        assert_eq!(outcome, (crate::permissions::RevokeOutcome::Revoked, false));
    }
    drain(&fixture, vec![pending]).await;
    assert!(
        rows(&store).is_empty(),
        "the accepted replacement reused the revoked ID"
    );
    assert_eq!(
        effect(&fixture, "el_pending"),
        Some(WebsiteEffect::NotApplied)
    );

    fixture
        .state
        .lock()
        .unwrap()
        .tabs
        .get_mut("handed")
        .unwrap()
        .url = format!("{ORIGIN_WITH_PORT}/");
    let tab = fixture.claim(1).await;
    let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
    assert_eq!(cards.len(), 1, "the next request must ask again");
}

#[tokio::test]
async fn a_chrome_lease_survives_large_wall_jumps_before_receipt_and_during_use() {
    let stamp = T + MINUTE;
    for (receipt_wall, use_wall) in [
        (stamp + 9 * 60 * MINUTE, stamp - 100 * MINUTE),
        (stamp - 100 * MINUTE, stamp + 9 * 60 * MINUTE),
    ] {
        for choice in [SITE, PUBLIC] {
            let case = format!("{choice}: receipt wall {receipt_wall}, use wall {use_wall}");
            let (store, clock, uptime) = elapsed_store();
            let card = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[choice]);
            let fixture = detach_offers(&store, &[card], None).await;
            fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
            // Accepted at elapsed minute 2; the reply arrives at minute 3,
            // after the wall clock jumped.
            uptime.advance_ms(MINUTE);
            let approved = accepted_at("el_timed", choice, stamp, 2 * MINUTE);
            uptime.advance_ms(MINUTE);
            clock.set_ms_for_test(receipt_wall);
            drain(&fixture, vec![approved]).await;
            let [row] = rows(&store).try_into().unwrap();
            assert_eq!(row.granted_at_ms, receipt_wall, "{case}");
            assert_eq!(
                row.expires_at_ms,
                Some(receipt_wall + 29 * MINUTE),
                "{case}"
            );

            let tab = fixture.claim(1).await;
            clock.set_ms_for_test(use_wall);
            let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(snapshot["outcome"], "ok", "{case}: {snapshot}");
            assert!(cards.is_empty(), "{case}");
            // It ends at elapsed minute 32, excluded: one millisecond before,
            // typing still works.
            uptime.advance_ms(29 * MINUTE - 1);
            let typed = fixture
                .call(1, type_message(&tab, &snapshot), "deny")
                .await
                .0;
            assert_eq!(typed["outcome"], "ok", "{case}: {typed}");
            uptime.advance_ms(1);
            let inputs = fixture.state.lock().unwrap().inputs.len();
            let (refused, _) = fixture.snapshot(1, &tab, "deny").await;
            assert_eq!(refused["reason"], "consent_declined", "{case}: {refused}");
            let (typed, _) = fixture.call(1, type_message(&tab, &snapshot), "deny").await;
            assert_eq!(typed["input_dispatched"], false, "{case}: {typed}");
            assert_eq!(fixture.state.lock().unwrap().inputs.len(), inputs, "{case}");
            assert!(rows(&store).is_empty(), "{case}");
        }
    }
}

#[tokio::test]
async fn a_chrome_always_answer_in_the_future_needs_proof_of_a_clock_change() {
    let (store, _, uptime) = elapsed_store();
    let card = saved_card("el_always", ORIGIN, WebsiteAccessOffer::Edit, &[ALWAYS]);
    let fixture = detach_offers(&store, &[card], None).await;
    uptime.advance_ms(MINUTE);
    let approved = answer("el_always", ALWAYS, Some(T + 60 * MINUTE));
    drain(&fixture, vec![approved]).await;
    assert!(rows(&store).is_empty());
}

#[tokio::test]
async fn a_verified_chrome_always_answer_survives_the_wall_clock_going_back() {
    let (store, wall, uptime) = elapsed_store();
    let card = saved_card("el_always", ORIGIN, WebsiteAccessOffer::Edit, &[ALWAYS]);
    let fixture = detach_offers(&store, &[card], None).await;
    uptime.advance_ms(MINUTE);
    wall.set_ms_for_test(T - MINUTE);
    let approved = accepted_at("el_always", ALWAYS, T + MINUTE, 2 * MINUTE);
    drain(&fixture, vec![approved]).await;
    let saved = rows(&store);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].expires_at_ms, None);
}

/// An Always answer can't have been given before its card was requested. A
/// stamp that says so needs an elapsed reading showing that the answer came
/// after the request and the wall clock was set back in between.
#[tokio::test]
async fn a_chrome_always_answer_stamped_before_its_request_needs_proof_of_a_clock_change() {
    for choice in [ALWAYS, PUBLIC_ALWAYS] {
        for (stamp, accepted, granted) in [
            (T, None, true),
            (T - 1, None, false),
            // This reading is from before the request, so it proves nothing.
            (T - 1, Some(MINUTE - 1), false),
            (T - 1, Some(2 * MINUTE), true),
        ] {
            let case = format!("{choice} stamped {stamp}, accepted {accepted:?}");
            // The card is requested at wall time T, one elapsed minute in.
            let (store, wall, uptime) = elapsed_store();
            let card = saved_card("el_always", ORIGIN, WebsiteAccessOffer::Edit, &[choice]);
            let fixture = detach_offers(&store, &[card], None).await;
            uptime.advance_ms(MINUTE);
            wall.set_ms_for_test(if accepted == Some(2 * MINUTE) {
                stamp
            } else {
                T + MINUTE
            });
            let record = match accepted {
                Some(accepted) => accepted_at("el_always", choice, stamp, accepted),
                None => answer("el_always", choice, Some(stamp)),
            };
            drain(&fixture, vec![record]).await;
            assert_eq!(rows(&store).len(), usize::from(granted), "{case}");
            if !granted {
                assert_eq!(
                    effect(&fixture, "el_always"),
                    Some(WebsiteEffect::NotApplied),
                    "{case}"
                );
            }
        }
    }
}

/// After a restart no elapsed reading can be tied to the request, so the
/// saved request time alone decides.
#[tokio::test]
async fn a_restored_chrome_always_answer_stamped_before_its_request_grants_nothing() {
    for (stamp, granted) in [(T - 1, false), (T, true)] {
        let (store, wall, uptime) = elapsed_store();
        let card = saved_card("el_always", ORIGIN, WebsiteAccessOffer::Edit, &[ALWAYS]);
        let saved = persisted_after_detach(&store, &[card]).await;
        assert_eq!(saved[0].lifecycle.raised_at_ms, Some(T));
        let fixture = recovered(&store, &saved);
        uptime.advance_ms(MINUTE);
        wall.advance_ms(MINUTE);
        let record = accepted_at("el_always", ALWAYS, stamp, 2 * MINUTE);
        drain(&fixture, vec![record]).await;
        assert_eq!(rows(&store).len(), usize::from(granted), "stamped {stamp}");
    }
}

/// Cards raised before choices were bound to their sites keep accepting an
/// early stamp.
#[tokio::test]
async fn an_old_format_chrome_always_answer_keeps_its_early_stamp() {
    let bare = subject::user_browser_site(ORIGIN);
    for old_subject in [bare.clone(), format!("{bare}:demand=[1,[]]")] {
        let (store, wall, uptime) = elapsed_store();
        let mut card = saved_card("el_old", ORIGIN, Edit, &[PUBLIC_ALWAYS]);
        card.subject = old_subject.clone();
        let fixture = detach_offers(&store, &[card], None).await;
        uptime.advance_ms(MINUTE);
        wall.advance_ms(MINUTE);
        let record = answer("el_old", PUBLIC_ALWAYS, Some(T - 1));
        drain(&fixture, vec![record]).await;
        assert_eq!(rows(&store).len(), 1, "{old_subject}");
    }
}

/// The arrival bound is read when the feed page carrying the answer arrives,
/// not when the answer is applied after the rest of the walk. An acceptance
/// reported after that page arrived is refused even though it precedes the
/// application.
#[tokio::test]
async fn a_chrome_acceptance_after_its_feed_page_arrived_is_refused() {
    for (delay_after_arrival, granted) in [(0, true), (MINUTE / 2, false)] {
        let case = format!("accepted {delay_after_arrival} ms after arrival");
        let (store, clock, uptime) = elapsed_store();
        let script = ScriptedCingulate::new()
            .accept_execution_reports()
            .advertise_answer_uptime();
        let card = saved_card("el_timed", ORIGIN, WebsiteAccessOffer::Edit, &[SITE]);
        let fixture = detach_offers(&store, &[card], Some(&script)).await;
        uptime.advance_ms(MINUTE);
        clock.advance_ms(MINUTE);
        // The first page arrives at elapsed minute 2.
        let arrival = uptime.now_ms();
        let approved = accepted_at("el_timed", SITE, T + MINUTE, arrival + delay_after_arrival);
        let (called, started) = tokio::sync::oneshot::channel();
        let (send_page, page) = tokio::sync::oneshot::channel();
        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[approved],"cursor":1,"continuation":1})),
            )
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Controlled {
                    called,
                    reply: page,
                },
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"ok":true})));
        let second_page = async {
            started.await.unwrap();
            // A minute passes before the rest of the walk arrives and the
            // answer is applied.
            uptime.advance_ms(MINUTE);
            clock.advance_ms(MINUTE);
            send_page.send(json!({"records":[],"cursor":2})).unwrap();
        };
        tokio::join!(
            crate::computer_grants::tests::drain_call(&fixture.planes, 1, 1),
            second_page
        );
        assert_eq!(rows(&store).len(), usize::from(granted), "{case}");
        if !granted {
            assert_eq!(
                effect(&fixture, "el_timed"),
                Some(WebsiteEffect::NotApplied),
                "{case}"
            );
        }
    }
}
