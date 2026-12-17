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
async fn profile_direct_answer_uptime_capability_controls_timed_grants_only() {
    for (choice, capability, granted) in [
        (SiteThirtyMinutes, false, false),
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
async fn profile_delayed_answer_uptime_capability_is_read_on_the_receiving_route() {
    for (choice, receiving, granted) in [
        (SiteThirtyMinutes, Some(false), false),
        (SiteThirtyMinutes, None, false),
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
            assert_eq!(row.granted_at_ms, stamp, "{case}");
            let label = row.expires_at_ms.unwrap();
            assert!(
                label > stamp && label <= stamp + 30 * MINUTE,
                "{case}: {label}"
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
            // A minute passes before the rest of the walk arrives and the
            // answer is applied.
            fixture.advance_ms(MINUTE);
            send_page.send(json!({"records":[],"cursor":3})).unwrap();
        };
        tokio::join!(fixture.call("test.drain", json!({})), second_page);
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
