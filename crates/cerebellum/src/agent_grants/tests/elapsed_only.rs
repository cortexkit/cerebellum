//! A temporary website permission runs 30 minutes on the elapsed clock from
//! the moment this computer accepted the answer. These tests move the wall
//! clock far forward and back around receipt and use, and check that only the
//! elapsed clock decides when the permission ends.

use std::sync::Arc;

use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::agent_grants::{
    AgentGrant, AgentGrants, BrowserTarget, GrantDemand, GrantHolder, GrantSubject,
    TestWebsiteClock,
};
use crate::authorization::Severity;
use crate::browser_standing_grants::ManualWallClock;
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;

const MACHINE: &str = "this-machine";
const SITE: &str = "https://example.com";
const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
/// The wall time of the request and the answer's wall stamp: ten hours, so
/// the wall clock can be set hours back.
const T: u64 = 10 * HOUR;

fn store() -> (
    Arc<AgentGrants>,
    Arc<ManualWallClock>,
    Arc<TestWebsiteClock>,
) {
    let wall = Arc::new(ManualWallClock::at(T));
    let uptime = TestWebsiteClock::new();
    uptime.set_ms(MINUTE);
    let store = Arc::new(
        AgentGrants::in_memory(Some(MACHINE.into()))
            .with_clock(wall.clone())
            .with_lease_clock(uptime.clone()),
    );
    (store, wall, uptime)
}

fn row(card: &str, stamp: u64, expires: u64) -> AgentGrant {
    AgentGrant {
        id: String::new(),
        holder: GrantHolder::Head {
            agent_id: "head".into(),
        },
        subject: GrantSubject::Origin(SITE.into()),
        browser_target: Some(BrowserTarget::UserBrowser),
        machine_uuid: MACHINE.into(),
        granted_at_ms: stamp,
        expires_at_ms: Some(expires),
        card_ref: Some(card.into()),
        max_level: 2,
        hazards: vec![],
        team_id: None,
        designated_requirement: None,
    }
}

fn demand() -> GrantDemand {
    GrantDemand::Browser {
        target: BrowserTarget::UserBrowser,
        origin: SITE.into(),
        severity: Severity::new(2, false, false),
        hazards: Default::default(),
    }
}

fn holder() -> GrantHolder {
    GrantHolder::Head {
        agent_id: "head".into(),
    }
}

/// Request at elapsed minute 1, answer accepted at minute 3 and stamped `T`,
/// reply arriving at minute 4, the wall clock set to `receipt_wall` before the
/// reply arrives, settlement at minute 5. The permission ends at elapsed
/// minute 33.
fn grant_after_wall_jump(
    store: &Arc<AgentGrants>,
    wall: &ManualWallClock,
    uptime: &TestWebsiteClock,
    receipt_wall: u64,
) -> Result<BrowserAnswerWrite, crate::agent_grants::AgentGrantStoreError> {
    let request = store.observe_website_time();
    uptime.advance_ms(2 * MINUTE);
    let accepted = Some(3 * MINUTE);
    uptime.advance_ms(MINUTE);
    wall.set_ms_for_test(receipt_wall);
    let arrival = store.arrival_uptime_ns();
    uptime.advance_ms(MINUTE);
    let settled = store.observe_website_time();
    let deadline = request
        .deadline(&settled, arrival, T, accepted)
        .expect("a verified elapsed answer has 28 minutes left");
    store.apply_browser_answer(
        vec![(
            row("el-timed", T, deadline.wall_ms()),
            BrowserAnswerAdmission::Insert,
        )],
        Some(T),
        settled.wall_ms,
        Some(&deadline),
    )
}

#[test]
fn large_wall_jumps_before_receipt_and_during_use_neither_shorten_nor_end_the_lease() {
    for (before_receipt, during_use) in [
        (T + 5 * HOUR, T - 5 * HOUR),
        (T - 5 * HOUR, T + 5 * HOUR),
        (T + 2 * HOUR, T + 9 * HOUR),
        (T - 2 * HOUR, T - 9 * HOUR),
    ] {
        let case = format!("receipt wall {before_receipt}, use wall {during_use}");
        let (store, wall, uptime) = store();
        let written = grant_after_wall_jump(&store, &wall, &uptime, before_receipt).unwrap();
        assert!(
            matches!(written, BrowserAnswerWrite::Applied(_)),
            "{case}: {written:?}"
        );
        let [stored] = store
            .live_rows(None, store.now_ms())
            .unwrap()
            .try_into()
            .unwrap();
        // The label stays after the stamp and within 30 minutes of it.
        let label = stored.expires_at_ms.unwrap();
        assert!(
            label > T && label <= T + THIRTY_MINUTES_MS,
            "{case}: {label}"
        );
        let used = store.authorize(&holder(), demand()).expect(&case);
        wall.set_ms_for_test(during_use);
        assert!(used.is_live(), "{case}: a wall jump ended the lease");
        assert!(store.authorize(&holder(), demand()).is_some(), "{case}");
        // The person sees the current wall time plus the 28 minutes left.
        let [shown] = store
            .shown_rows(None, during_use)
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(
            shown.expires_at_ms,
            Some(during_use + 28 * MINUTE),
            "{case}"
        );
        assert_eq!(
            stored,
            store.live_rows(None, during_use).unwrap()[0],
            "{case}"
        );
        // Elapsed minute 33 is the end, excluded.
        uptime.advance_ms(28 * MINUTE - 1);
        assert!(used.is_live(), "{case}");
        uptime.advance_ms(1);
        assert!(!used.is_live(), "{case}");
        assert!(store.authorize(&holder(), demand()).is_none(), "{case}");
        assert!(
            store.shown_rows(None, during_use).unwrap().is_empty(),
            "{case}"
        );
    }
}

#[test]
fn a_reply_arriving_after_the_elapsed_window_grants_nothing_while_wall_time_looks_in_range() {
    let (store, wall, uptime) = store();
    let request = store.observe_website_time();
    // Accepted at elapsed minute 2; the reply arrives 30 elapsed minutes
    // later, at minute 32, while the wall clock has moved one minute.
    uptime.advance_ms(MINUTE);
    let accepted = Some(2 * MINUTE);
    uptime.advance_ms(THIRTY_MINUTES_MS);
    wall.advance_ms(MINUTE);
    let arrival = store.arrival_uptime_ns();
    let settled = store.observe_website_time();
    assert!(request.deadline(&settled, arrival, T, accepted).is_none());
    // One millisecond earlier it would still have had a millisecond left.
    let (store, wall, uptime) = self::store();
    let request = store.observe_website_time();
    uptime.advance_ms(MINUTE + THIRTY_MINUTES_MS - 1);
    wall.advance_ms(MINUTE);
    let arrival = store.arrival_uptime_ns();
    let settled = store.observe_website_time();
    let deadline = request.deadline(&settled, arrival, T, accepted).unwrap();
    assert_eq!(deadline.wall_ms(), T + MINUTE + 1);
}

#[test]
fn an_acceptance_reading_after_the_reply_arrived_is_refused() {
    let (store, _, uptime) = store();
    let request = store.observe_website_time();
    uptime.advance_ms(2 * MINUTE);
    let arrival = store.arrival_uptime_ns();
    // Settlement waits a further minute for its ordering.
    uptime.advance_ms(MINUTE);
    let settled = store.observe_website_time();
    let arrived_ms = 3 * MINUTE;
    for (accepted, verified) in [
        (arrived_ms + 1, false),
        (arrived_ms + MINUTE, false),
        (arrived_ms, true),
        (MINUTE, true),
        (MINUTE - 1, false),
    ] {
        assert_eq!(
            request
                .deadline(&settled, arrival, T, Some(accepted))
                .is_some(),
            verified,
            "accepted at {accepted}"
        );
    }
    // Without an arrival reading nothing is verified.
    assert!(request.deadline(&settled, None, T, Some(MINUTE)).is_none());
    // An arrival reading outside the request and settlement is refused.
    for arrival in [MINUTE * 1_000_000 - 1, 4 * MINUTE * 1_000_000 + 1] {
        assert!(request
            .deadline(&settled, Some(arrival), T, Some(MINUTE))
            .is_none());
    }
}

#[test]
fn only_an_elapsed_discontinuity_ends_a_lease_and_a_pending_request() {
    let (store, wall, uptime) = store();
    let written = grant_after_wall_jump(&store, &wall, &uptime, T).unwrap();
    assert!(matches!(written, BrowserAnswerWrite::Applied(_)));
    let used = store.authorize(&holder(), demand()).unwrap();
    // A pending request's observation survives a wall rollback too.
    let pending = store.observe_website_time();
    wall.set_ms_for_test(T - 9 * HOUR);
    assert!(used.is_live());
    let arrival = store.arrival_uptime_ns();
    let settled = store.observe_website_time();
    let accepted = settled.accepted_ms();
    assert!(pending.deadline(&settled, arrival, T, accepted).is_some());
    // The elapsed clock going back ends both.
    uptime.set_ms(2 * MINUTE);
    assert!(!used.is_live());
    let arrival = store.arrival_uptime_ns();
    let settled = store.observe_website_time();
    assert!(pending
        .deadline(&settled, arrival, T, settled.accepted_ms())
        .is_none());
}

#[test]
fn a_live_lease_stays_revocable_and_unrelated_writes_keep_it_after_wall_jumps() {
    for jump in [T + 9 * HOUR, T - 9 * HOUR] {
        let (store, wall, uptime) = store();
        grant_after_wall_jump(&store, &wall, &uptime, T).unwrap();
        let used = store.authorize(&holder(), demand()).unwrap();
        wall.set_ms_for_test(jump);
        // An unrelated write neither prunes nor ends the timed row.
        let mut always = row("el-always", T, 0);
        always.subject = GrantSubject::Origin("https://other.example".into());
        always.expires_at_ms = None;
        store.upsert(always, jump).unwrap();
        assert!(used.is_live(), "wall {jump}");
        assert_eq!(store.live_rows(None, jump).unwrap().len(), 2, "wall {jump}");
        // The person can still withdraw it.
        assert!(store.revoke(&used.row().id, jump).unwrap(), "wall {jump}");
        assert!(!used.is_live(), "wall {jump}");
        assert!(
            store.authorize(&holder(), demand()).is_none(),
            "wall {jump}"
        );
    }
}

#[test]
fn an_answer_stamped_after_the_local_wall_clock_still_needs_a_lease_to_apply() {
    let (store, _, _) = store();
    // Without a verified elapsed lease (an Always answer), a wall stamp later
    // than this computer's wall clock is refused, as before.
    let mut always = row("el-always", T + HOUR, 0);
    always.expires_at_ms = None;
    assert_eq!(
        store.apply_browser_answer(
            vec![(always, BrowserAnswerAdmission::Insert)],
            Some(T + HOUR),
            T,
            None,
        ),
        Ok(BrowserAnswerWrite::NotApplied)
    );
    assert!(store.live_rows(None, T).unwrap().is_empty());
}

/// The wake that rechecks a running action follows the elapsed lease, so a
/// wall clock set past the row's label does not make it recheck every
/// millisecond.
#[tokio::test(start_paused = true)]
async fn the_use_watcher_does_not_spin_after_the_wall_clock_passes_the_label() {
    let (store, wall, uptime) = store();
    grant_after_wall_jump(&store, &wall, &uptime, T).unwrap();
    let used = store.authorize(&holder(), demand()).unwrap();
    wall.set_ms_for_test(T + 9 * HOUR);
    let checks = std::sync::atomic::AtomicUsize::new(0);
    let watcher = used.invalidated_if(|| {
        checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        used.is_live()
    });
    tokio::pin!(watcher);
    let waited = tokio::time::timeout(std::time::Duration::from_millis(500), &mut watcher).await;
    assert!(
        waited.is_err(),
        "the watcher ended while the lease was live"
    );
    let rechecks = checks.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        rechecks <= 2,
        "the watcher rechecked {rechecks} times in 500 ms"
    );
    // The lease's end is still noticed within the one-second recheck.
    uptime.advance_ms(28 * MINUTE);
    tokio::time::timeout(std::time::Duration::from_millis(1_001), &mut watcher)
        .await
        .expect("the watcher noticed the elapsed end");
}
