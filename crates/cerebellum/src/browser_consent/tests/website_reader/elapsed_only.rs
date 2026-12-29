//! The agent-profile reader runs a temporary website permission only on the
//! elapsed clock: 30 minutes from this computer's acceptance of the answer,
//! bounded by the reply's arrival, never shortened or ended by wall time.

use super::*;
use crate::cingulate_client::features::CingulateFeatures;

const HOUR: u64 = 60 * MINUTE;
/// The wall time when the card is requested: ten hours, so the wall clock can
/// be set hours back.
const ASKED: u64 = 10 * HOUR;

/// A fixture whose wall clock reads `ASKED` and whose elapsed clock reads one
/// minute, with one 30-minute card filed for `FIRST`.
async fn filed(choice: BrowserGrantChoice) -> Fixture {
    let fixture = Fixture::new(false);
    fixture.clock.set_ms_for_test(ASKED);
    fixture.uptime.set_ms(MINUTE);
    if choice.all_sites() {
        fixture
            .file("ahead", &[FIRST], Full, &[SiteThirtyMinutes, choice])
            .await;
    } else {
        fixture.file("ahead", &[FIRST], Browse, &[choice]).await;
    }
    fixture
}

/// An answer stamped `stamp` on the wall clock and accepted at elapsed `accepted`.
fn accepted(id: &str, choice: BrowserGrantChoice, stamp: u64, accepted: u64) -> Value {
    let mut record = answer(id, choice, stamp);
    record["answered_uptime_ms"] = json!(accepted);
    record
}

#[tokio::test]
async fn profile_direct_answers_use_the_elapsed_time_the_record_carries() {
    for (choice, capability, granted) in [
        (SiteThirtyMinutes, false, true),
        (SiteThirtyMinutes, true, true),
        (OriginAlways, false, true),
    ] {
        let fixture = Fixture::new(false);
        fixture.service.report_features(Some(CingulateFeatures {
            answer_uptime: capability,
            ..Default::default()
        }));
        let (_, settlement) = fixture.in_call(choice, || {}).await;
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
        assert_eq!(fixture.rows().len(), usize::from(granted), "{case}");
        if !granted {
            assert_eq!(fixture.effect("held"), Some(WebsiteEffect::NotApplied));
        }
    }
}

#[tokio::test]
async fn profile_delayed_answers_use_the_elapsed_time_the_record_carries() {
    for (choice, receiving, granted) in [
        (SiteThirtyMinutes, Some(false), true),
        (SiteThirtyMinutes, None, true),
        (SiteThirtyMinutes, Some(true), true),
        (OriginAlways, None, true),
    ] {
        let fixture = Fixture::new(false);
        fixture.clock.set_ms_for_test(ASKED);
        fixture.uptime.set_ms(MINUTE);
        fixture.service.report_features(Some(CingulateFeatures {
            answer_uptime: receiving != Some(true),
            ..Default::default()
        }));
        fixture.file("ahead", &[FIRST], Browse, &[choice]).await;
        fixture
            .service
            .report_features(receiving.map(|answer_uptime| CingulateFeatures {
                answer_uptime,
                ..Default::default()
            }));
        fixture.advance_ms(2 * MINUTE);
        let record = accepted("ahead", choice, ASKED + MINUTE, 2 * MINUTE);
        fixture.feed(vec![record]).await;
        let case = format!("{choice:?}, receiving capability={receiving:?}");
        assert_eq!(reads_first(&fixture), granted, "{case}");
        assert_eq!(fixture.rows().len(), usize::from(granted), "{case}");
        if !granted {
            assert_eq!(fixture.effect("ahead"), Some(WebsiteEffect::NotApplied));
        }
    }
}

#[tokio::test]
async fn malformed_profile_answer_uptime_refuses_timed_grants_but_not_always() {
    // A saturated deadline would still have a whole millisecond left, so the
    // check for sub-millisecond leases cannot hide an unchecked overflow.
    let overflow_ms = u64::MAX / 1_000_000 - 1;
    for (case, reading, request_ms, wait_ms) in [
        ("string", Some(json!("25")), 0, 30),
        ("negative", Some(json!(-1)), 0, 30),
        ("fraction", Some(json!(1.5)), 0, 30),
        ("zero", Some(json!(0)), 0, 30),
        ("max", Some(json!(u64::MAX)), 0, 30),
        (
            "nanosecond overflow",
            Some(json!(overflow_ms)),
            overflow_ms - 1,
            1,
        ),
        ("missing", None, 0, 30),
    ] {
        for choice in [SiteThirtyMinutes, OriginAlways] {
            let fixture = Fixture::new(false);
            fixture.clock.set_ms_for_test(ASKED);
            // Start inside the first tick for zero, and near the end of the
            // clock range for overflow, so those values reach their own checks.
            fixture.uptime.set_ms(request_ms);
            fixture.uptime.advance_ns(1);
            fixture.file("ahead", &[FIRST], Browse, &[choice]).await;
            fixture.service.report_features(Some(CingulateFeatures {
                answer_uptime: true,
                ..Default::default()
            }));
            fixture.advance_ms(wait_ms);
            let mut record = answer("ahead", choice, ASKED + wait_ms);
            if let Some(reading) = &reading {
                record["answered_uptime_ms"] = reading.clone();
            }
            fixture.feed(vec![record]).await;
            let granted = choice == OriginAlways;
            assert_eq!(
                fixture.rows().len(),
                usize::from(granted),
                "{case}: {choice:?}"
            );
            assert_eq!(reads_first(&fixture), granted, "{case}: {choice:?}");
            if !granted {
                assert!(
                    fixture.grant_storage.inner.load().unwrap().is_none(),
                    "{case}"
                );
                assert_eq!(
                    fixture.effect("ahead"),
                    Some(WebsiteEffect::NotApplied),
                    "{case}"
                );
            }
        }
    }
}

#[tokio::test]
async fn an_agent_browser_always_answer_cannot_settle_after_restart() {
    for restart in [false, true] {
        let fixture = Fixture::new(false);
        fixture.raised("el_always");
        let opened = fixture.open().await;
        assert_eq!(opened["ask_id"], "el_always");
        let pending = fixture.planes.consent.raised("el_always").unwrap();
        assert!(pending.grant_ids.contains(&OriginAlways.option_id().into()));
        assert!(!pending.applied);

        let fixture = if restart {
            let mut reopened = Fixture::new(false);
            std::fs::copy(fixture.registry_path(), reopened.registry_path()).unwrap();
            drop(fixture);
            reopened.planes = reopened.planes.clone().with_cingulate(
                Arc::new(reopened.service.clone()),
                Arc::new(FileRegistryStore::new(reopened.registry_path())),
            );
            assert_eq!(reopened.planes.consent.raised("el_always"), Some(pending));
            reopened
        } else {
            fixture
        };
        fixture.advance_ms(MINUTE);
        let record = answer("el_always", OriginAlways, 100 + MINUTE);
        if restart {
            // The drain checks the orphaned card before reading the answer feed.
            fixture
                .service
                .then("consent.get", Reply::Result(record.clone()));
        }
        fixture.feed(vec![record]).await;
        assert!(fixture
            .service
            .methods()
            .iter()
            .any(|method| method == "consent.ack"));
        let rows = fixture.rows();
        assert_eq!(rows.len(), usize::from(!restart), "restart={restart}");
        if !restart {
            assert!(rows[0].expires_at_ms.is_none());
            assert_eq!(rows[0].card_ref.as_deref(), Some("el_always"));
        }
    }
}

#[tokio::test]
async fn profile_acceptance_can_equal_either_clock_bound_but_not_exceed_arrival() {
    // A coarse host clock can give the same reading to two different events.
    const TICK: u64 = 16;
    let arrival = MINUTE + 2 * TICK;
    for (acceptance, granted) in [(MINUTE, true), (arrival, true), (arrival + TICK, false)] {
        let fixture = filed(SiteThirtyMinutes).await;
        fixture.advance_ms(2 * TICK);
        let record = accepted("ahead", SiteThirtyMinutes, ASKED + TICK, acceptance);
        // Settle a tick after arrival so the late acceptance would give a
        // 30-minute lease, not one the store would reject as too long.
        feed_with_settlement_delay(&fixture, record, TICK).await;
        assert_eq!(reads_first(&fixture), granted, "acceptance {acceptance}");
        assert_eq!(fixture.rows().len(), usize::from(granted));
        if !granted {
            assert_eq!(fixture.effect("ahead"), Some(WebsiteEffect::NotApplied));
        }
    }
}

#[tokio::test]
async fn a_profile_lease_survives_large_wall_jumps_before_receipt_and_during_use() {
    let stamp = ASKED + MINUTE;
    for (receipt_wall, use_wall) in [
        (stamp + 5 * HOUR, stamp - 5 * HOUR),
        (stamp - 5 * HOUR, stamp + 5 * HOUR),
        (stamp + 9 * HOUR, stamp + 2 * HOUR),
        (stamp - 9 * HOUR, stamp - 2 * HOUR),
    ] {
        let case = format!("receipt wall {receipt_wall}, use wall {use_wall}");
        for choice in [SiteThirtyMinutes, AllSitesThirtyMinutes] {
            let fixture = filed(choice).await;
            // Accepted at elapsed minute 2; the reply arrives at minute 3,
            // after the wall clock jumped.
            fixture.uptime.advance_ms(MINUTE);
            let record = accepted("ahead", choice, stamp, 2 * MINUTE);
            fixture.uptime.advance_ms(MINUTE);
            fixture.clock.set_ms_for_test(receipt_wall);
            fixture.feed(vec![record]).await;
            let [row] = fixture.rows().try_into().unwrap();
            assert_eq!(row.granted_at_ms, receipt_wall, "{case}");
            assert_eq!(
                row.expires_at_ms,
                Some(receipt_wall + 29 * MINUTE),
                "{case}"
            );
            assert!(reads_first(&fixture), "{case}: not granted");

            fixture.clock.set_ms_for_test(use_wall);
            assert!(reads_first(&fixture), "{case}: a wall jump ended it");
            // It ends at elapsed minute 32, excluded.
            fixture.uptime.advance_ms(29 * MINUTE - 1);
            assert!(reads_first(&fixture), "{case}: ended early");
            fixture.uptime.advance_ms(1);
            assert!(!reads_first(&fixture), "{case}: still usable");
            assert!(fixture.rows().is_empty(), "{case}");
        }
    }
}

#[tokio::test]
async fn after_a_clock_setback_an_expired_profile_grant_cannot_block_new_answers() {
    // Both timed and Always choices use the exact origin for a non-default port.
    const SITE: &str = "https://first.example.org:8443";
    let fixture = Fixture::new(false);
    fixture.clock.set_ms_for_test(ASKED);
    fixture.uptime.set_ms(MINUTE);
    fixture
        .file("ahead", &[SITE], Browse, &[SiteThirtyMinutes])
        .await;
    // An overlapping unanswered offer keeps the receipt for "ahead" alive
    // after its answer settles and its lease expires.
    fixture
        .file("overlapping", &[SITE], Edit, &[SiteThirtyMinutes])
        .await;
    fixture.advance_ms(MINUTE);
    let accepted_before_setback = accepted("ahead", SiteThirtyMinutes, ASKED + MINUTE, 2 * MINUTE);
    let settlement = ASKED + MINUTE - 5 * HOUR;
    fixture.clock.set_ms_for_test(settlement);
    fixture.feed(vec![accepted_before_setback]).await;
    assert_eq!(fixture.rows().len(), 1);
    fixture.advance_ms(30 * MINUTE);
    assert!(fixture.rows().is_empty());

    // Even the original local settlement stamp is now ahead of the clock.
    fixture.clock.set_ms_for_test(settlement - HOUR);
    for (id, choice) in [("timed", SiteThirtyMinutes), ("always", OriginAlways)] {
        fixture.file(id, &[SITE], Browse, &[choice]).await;
        fixture.advance_ms(MINUTE);
        let now = fixture.planes.management.agent_grants().now_ms();
        fixture.feed(vec![fixture.answer(id, choice, now)]).await;
        let rows = fixture.rows();
        assert_eq!(rows.len(), 1, "{id} did not install a live row");
        assert_eq!(rows[0].card_ref.as_deref(), Some(id));
        assert_eq!(rows[0].subject, GrantSubject::Origin(SITE.into()));
        assert_eq!(rows[0].expires_at_ms.is_some(), choice == SiteThirtyMinutes);
    }
}

#[tokio::test]
async fn fresh_profile_answer_after_a_setback_can_follow_a_consumed_receipt_without_a_row() {
    const SITE: &str = "https://first.example.org:8443";
    for choice in [SiteThirtyMinutes, OriginAlways] {
        let fixture = Fixture::new(false);
        let store = fixture.planes.management.agent_grants();
        fixture.clock.set_ms_for_test(ASKED);
        fixture.uptime.set_ms(MINUTE);
        fixture
            .file("overlapping", &[SITE], Edit, &[SiteThirtyMinutes])
            .await;
        fixture
            .file("first", &[SITE], Browse, &[SiteThirtyMinutes])
            .await;
        fixture.advance_ms(MINUTE);
        let first_stamp = store.now_ms();
        fixture
            .feed(vec![fixture.answer(
                "first",
                SiteThirtyMinutes,
                first_stamp,
            )])
            .await;
        let [first] = fixture.rows().try_into().unwrap();
        // The outstanding card keeps the consumed receipt alive after revoke.
        assert!(store.revoke(&first.id, store.now_ms()).unwrap());

        fixture.clock.set_ms_for_test(ASKED - HOUR);
        fixture.file("fresh", &[SITE], Browse, &[choice]).await;
        fixture.advance_ms(MINUTE);
        assert!(store.now_ms() < first_stamp);
        fixture
            .feed(vec![fixture.answer("fresh", choice, store.now_ms())])
            .await;
        let rows = fixture.rows();
        assert_eq!(
            rows.len(),
            1,
            "fresh {choice:?} answer did not install a row"
        );
        assert_ne!(rows[0].id, first.id);
        assert_eq!(rows[0].card_ref.as_deref(), Some("fresh"));
        assert_eq!(rows[0].expires_at_ms.is_some(), choice == SiteThirtyMinutes);
    }
}

#[tokio::test]
async fn timestamped_revoke_retires_an_expired_profile_id_before_timed_settlement() {
    check_revoke_before_profile_settlement(SiteThirtyMinutes, false).await;
}

#[tokio::test]
async fn timestamped_revoke_retires_an_expired_profile_id_before_always_settlement() {
    check_revoke_before_profile_settlement(OriginAlways, false).await;
}

#[tokio::test]
async fn operator_revoke_retires_an_expired_profile_id_before_settlement() {
    for choice in [SiteThirtyMinutes, OriginAlways] {
        check_revoke_before_profile_settlement(choice, true).await;
    }
}

async fn check_revoke_before_profile_settlement(choice: BrowserGrantChoice, operator: bool) {
    // At a non-default port both choices replace the same origin row.
    const SITE: &str = "https://first.example.org:8443";
    let fixture = Fixture::new(false);
    fixture.clock.set_ms_for_test(ASKED);
    fixture.uptime.set_ms(MINUTE);
    let store = fixture.planes.management.agent_grants();
    fixture
        .file("old", &[SITE], Browse, &[SiteThirtyMinutes])
        .await;
    fixture.advance_ms(MINUTE);
    fixture
        .feed(vec![fixture.answer(
            "old",
            SiteThirtyMinutes,
            store.now_ms(),
        )])
        .await;
    let [old] = fixture.rows().try_into().unwrap();
    fixture.advance_ms(28 * MINUTE);
    fixture.file("pending", &[SITE], Edit, &[choice]).await;
    fixture.advance_ms(MINUTE);
    let pending = fixture.answer("pending", choice, store.now_ms());
    assert_eq!(fixture.rows(), vec![old.clone()]);

    // The operator requested revoke while the old row was still live. The
    // reader applies it after expiry but before the accepted answer arrives.
    let requested = store.now_ms();
    fixture.advance_ms(MINUTE);
    assert!(fixture.rows().is_empty());
    if operator {
        let reply = crate::permissions::operator_revoke_response(&fixture.planes, &old.id).await;
        assert_eq!(reply, serde_json::json!({"outcome": "revoked"}));
    } else {
        let outcome = crate::permissions::revoke_without_device_check(
            &fixture.planes,
            &old.id,
            Some(requested),
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            (crate::permission_revoke::RevokeOutcome::Revoked, false)
        );
    }
    fixture.feed(vec![pending]).await;
    assert!(
        fixture.rows().is_empty(),
        "the accepted replacement reused the revoked ID"
    );
    assert_eq!(fixture.effect("pending"), Some(WebsiteEffect::NotApplied));

    let facts = fixture.planes.routes.get(4, 1).unwrap();
    let holder = GrantHolder::Head {
        agent_id: "browser-tests".into(),
    };
    let (_, question) = fixture
        .planes
        .management
        .websites
        .open_browser_grant_for_holder(
            &facts.identity.conversation_key,
            vec![SITE.into()],
            vec![],
            Some(3),
            true,
            Some("browser-tests"),
            Some(&holder),
        )
        .await
        .unwrap();
    assert!(question.is_some(), "the next request must ask again");
    fixture.file("fresh", &[SITE], Edit, &[choice]).await;
    fixture.advance_ms(1);
    fixture
        .feed(vec![fixture.answer("fresh", choice, store.now_ms())])
        .await;
    let [fresh] = fixture.rows().try_into().unwrap();
    assert_ne!(fresh.id, old.id);
    assert_eq!(fresh.card_ref.as_deref(), Some("fresh"));
}

#[tokio::test]
async fn a_rollback_reader_cannot_use_the_saved_profile_row_past_its_elapsed_lease() {
    let fixture = filed(SiteThirtyMinutes).await;
    fixture.advance_ms(MINUTE);
    let stamp = ASKED + MINUTE;
    let record = accepted("ahead", SiteThirtyMinutes, stamp, 2 * MINUTE);
    fixture.advance_ms(MINUTE);
    let settlement = stamp - 5 * HOUR;
    fixture.clock.set_ms_for_test(settlement);
    fixture.feed(vec![record]).await;

    assert!(fixture
        .grant_storage
        .inner
        .load()
        .unwrap()
        .unwrap()
        .grants
        .is_empty());
    let [installed] = fixture.rows().try_into().unwrap();
    // The writer omits timed rows from its real file. Round-trip the exact
    // installed row in an isolated v1 file to exercise the old reader's rule.
    let rollback = FilesystemAgentGrantStorage::new(fixture.root.join("rollback-grants.json"));
    rollback
        .save(&AgentGrantStoreState {
            grants: vec![installed],
            ..Default::default()
        })
        .unwrap();
    let [saved]: [AgentGrant; 1] = rollback.load().unwrap().unwrap().grants.try_into().unwrap();
    let expiry = saved.expires_at_ms.unwrap();
    assert!(expiry <= settlement + 30 * MINUTE, "saved expiry: {expiry}");
    assert_eq!(saved.granted_at_ms, settlement);
    // Older readers compared the decoded row's expiry to wall time; they did
    // not require a live lease on the elapsed clock.
    let store = fixture.planes.management.agent_grants();
    let old_reader_can_use = || saved.expires_at_ms.is_none_or(|end| store.now_ms() < end);
    assert!(old_reader_can_use());
    fixture.advance_ms(29 * MINUTE - 1);
    assert!(old_reader_can_use());
    assert!(reads_first(&fixture));
    fixture.advance_ms(1);
    assert!(!old_reader_can_use());
    assert!(!reads_first(&fixture));
}

#[tokio::test]
async fn a_profile_answer_needs_a_whole_millisecond_left_at_settlement() {
    for (extra_ns, granted) in [(0, true), (500_000, false)] {
        let fixture = filed(SiteThirtyMinutes).await;
        fixture.advance_ms(MINUTE);
        let record = fixture.answer("ahead", SiteThirtyMinutes, ASKED + MINUTE);
        fixture.advance_ms(30 * MINUTE - 1);
        fixture.uptime.advance_ns(extra_ns);
        fixture.feed(vec![record]).await;

        let rows = fixture.rows();
        assert_eq!(rows.len(), usize::from(granted), "extra {extra_ns} ns");
        if granted {
            let now = fixture.planes.management.agent_grants().now_ms();
            assert_eq!(rows[0].expires_at_ms, Some(now + 1));
            fixture.uptime.advance_ms(1);
            assert!(!reads_first(&fixture));
        } else {
            assert!(fixture.grant_storage.inner.load().unwrap().is_none());
            assert_eq!(fixture.effect("ahead"), Some(WebsiteEffect::NotApplied));
        }
    }
}

/// After a timed answer whose wall stamp looks later than this computer's
/// wall clock, a later replacement with an earlier-looking stamp cannot be
/// ordered after it, so it grants nothing and the timed row stays.
#[tokio::test]
async fn a_later_replacement_with_an_earlier_looking_stamp_cannot_grant() {
    let stamp = ASKED + MINUTE;
    let fixture = filed(SiteThirtyMinutes).await;
    fixture.uptime.advance_ms(MINUTE);
    let record = accepted("ahead", SiteThirtyMinutes, stamp, 2 * MINUTE);
    fixture.clock.set_ms_for_test(stamp - 5 * HOUR);
    fixture.feed(vec![record]).await;
    let [timed] = fixture.rows().try_into().unwrap();
    assert_eq!(timed.card_ref.as_deref(), Some("ahead"));

    fixture
        .file("later", &[FIRST], Browse, &[SiteThirtyMinutes])
        .await;
    fixture.advance_ms(MINUTE);
    let later = fixture.planes.management.agent_grants().now_ms();
    let record = accepted("later", SiteThirtyMinutes, later, fixture.uptime.now_ms());
    fixture.feed(vec![record]).await;
    assert_eq!(fixture.rows(), vec![timed]);
    assert_eq!(fixture.effect("later"), Some(WebsiteEffect::NotApplied));
    assert!(reads_first(&fixture));
}

/// An Always answer has no elapsed lease, so a wall stamp later than this
/// computer's wall clock still refuses it.
#[tokio::test]
async fn an_always_answer_stamped_in_the_future_still_grants_nothing() {
    let fixture = filed(OriginAlways).await;
    fixture.uptime.advance_ms(MINUTE);
    let record = accepted("ahead", OriginAlways, ASKED + HOUR, 2 * MINUTE);
    fixture.feed(vec![record]).await;
    assert!(fixture.rows().is_empty());
    assert!(!reads_first(&fixture));
    assert_eq!(fixture.effect("ahead"), Some(WebsiteEffect::NotApplied));
}

/// An Always answer can't have been given before its card was requested. A
/// stamp that says so needs an elapsed reading showing that the answer came
/// after the request and the wall clock was set back in between.
#[tokio::test]
async fn an_always_answer_stamped_before_its_request_needs_proof_of_a_clock_change() {
    for choice in [OriginAlways, AllSitesAlways] {
        for (stamp, reading, granted) in [
            (ASKED, None, true),
            (ASKED - 1, None, false),
            // This reading is from before the request, so it proves nothing.
            (ASKED - 1, Some(MINUTE - 1), false),
            (ASKED - 1, Some(2 * MINUTE), true),
        ] {
            let case = format!("{choice:?} stamped {stamp}, accepted {reading:?}");
            // The card is requested at `ASKED`, one elapsed minute in.
            let fixture = filed(choice).await;
            fixture.uptime.advance_ms(MINUTE);
            fixture
                .clock
                .set_ms_for_test(if reading == Some(2 * MINUTE) {
                    stamp
                } else {
                    ASKED + MINUTE
                });
            let record = match reading {
                Some(reading) => accepted("ahead", choice, stamp, reading),
                None => answer("ahead", choice, stamp),
            };
            fixture.feed(vec![record]).await;
            assert_eq!(fixture.rows().len(), usize::from(granted), "{case}");
            if !granted {
                assert_eq!(
                    fixture.effect("ahead"),
                    Some(WebsiteEffect::NotApplied),
                    "{case}"
                );
            }
        }
    }
}

/// Deliver the answer on the first page, then advance both clocks while the
/// drain is waiting for the last page, before it can apply the answer.
async fn feed_with_settlement_delay(fixture: &Fixture, record: Value, delay_ms: u64) {
    let (called, started) = tokio::sync::oneshot::channel();
    let (send_page, page) = tokio::sync::oneshot::channel();
    fixture
        .service
        .then(
            "consent.answers",
            Reply::Result(json!({"records":[record],"cursor":3,"continuation":1})),
        )
        .then(
            "consent.answers",
            Reply::Controlled {
                called,
                reply: page,
            },
        )
        .then("consent.ack", Reply::Result(json!({"cursor":3})));
    let second_page = async {
        started.await.unwrap();
        fixture.advance_ms(delay_ms);
        send_page.send(json!({"records":[],"cursor":3})).unwrap();
    };
    tokio::join!(fixture.call("test.drain", json!({})), second_page);
}

/// The arrival bound is read when the feed page carrying the answer arrives,
/// not when the answer is applied after the rest of the walk. An acceptance
/// reported after that page arrived is refused even though it precedes the
/// application.
#[tokio::test]
async fn an_acceptance_after_its_feed_page_arrived_is_refused() {
    for (delay_after_arrival, granted) in [(0, true), (MINUTE / 2, false)] {
        let fixture = filed(SiteThirtyMinutes).await;
        fixture.advance_ms(MINUTE);
        // The first page arrives at elapsed minute 2.
        let arrival = fixture.uptime.now_ms();
        let record = accepted(
            "ahead",
            SiteThirtyMinutes,
            ASKED + MINUTE,
            arrival + delay_after_arrival,
        );
        feed_with_settlement_delay(&fixture, record, MINUTE).await;
        let case = format!("accepted {delay_after_arrival} ms after arrival");
        assert_eq!(reads_first(&fixture), granted, "{case}");
        assert_eq!(fixture.rows().len(), usize::from(granted), "{case}");
        if !granted {
            assert_eq!(
                fixture.effect("ahead"),
                Some(WebsiteEffect::NotApplied),
                "{case}"
            );
        }
    }
}
