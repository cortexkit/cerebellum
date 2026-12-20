use super::{
    body, consent_frame, permission_support, ScriptedCarrier, MANAGEMENT_CHANNEL, MANAGEMENT_EPOCH,
};
use cerebellum::agent_grants::AgentGrants;
use cerebellum::browser_standing_grants::ManualWallClock;
use cerebellum::cingulate_client::ScriptedAnswer;
use cerebellum::{BrowserConfig, JournalPersistence, Planes};
use cerebellum_core::clock::MonotonicClock;
use cerebellum_core::health::HealthState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};
use tokio::sync::mpsc;

pub(super) fn planes_on_clock(config: BrowserConfig) -> (Planes, Arc<ManualWallClock>) {
    let wall = Arc::new(ManualWallClock::at(100));
    let grants = AgentGrants::in_memory(Some("test-machine".into())).with_clock(wall.clone());
    let planes = permission_support::planes_with_grants(
        Arc::new(HealthState::new()),
        Some(config),
        JournalPersistence::Isolated,
        grants,
    );
    planes.lease_clock().pause_for_test();
    (planes, wall)
}

fn accepted_website_answer(planes: &Planes, decision: &str) -> Value {
    // Frozen offers need the wall stamp for the receipt and an acceptance
    // reading on the same suspend-inclusive clock as the offered lease.
    json!({
        "decision": decision,
        "answered_at_ms": planes.management.agent_grants().now_ms(),
        "answered_uptime_ms": planes.lease_clock().suspend_inclusive_now().as_nanos() / 1_000_000,
    })
}

pub(super) async fn answer_browser(
    planes: &Planes,
    _tx: &mpsc::Sender<Frame>,
    question: &Frame,
    decision: &str,
) {
    let outcome = match decision {
        "no_answer" => ScriptedAnswer::NoAnswer,
        "not_put_to_anyone" | "refused" => ScriptedAnswer::NotPutToAnyone,
        "undeliverable" => ScriptedAnswer::Undeliverable,
        "allow_30m" | "allow_origin_always" | "allow_all_sites_30m" | "allow_all_sites_always" => {
            ScriptedAnswer::Answered(accepted_website_answer(planes, decision))
        }
        _ => ScriptedAnswer::Answered(json!({"decision": decision})),
    };
    assert!(ScriptedCarrier::for_planes(planes)
        .answer_id(body(question)["id"].as_str().unwrap(), outcome));
}

/// Send `browser.open_grant` with exactly `params`, allow the question, and
/// wait until the grant is minted. Return the original waiting reply.
pub(super) async fn open_grant_and_allow(planes: &Planes, corr: u64, params: Value) -> Value {
    open_grant(planes, corr, params, None).await
}

/// Use the grant store's manual clock to order the answer after the request.
pub(super) async fn open_grant_and_allow_on_clock(
    planes: &Planes,
    corr: u64,
    params: Value,
    clock: &ManualWallClock,
) -> Value {
    open_grant(planes, corr, params, Some(clock)).await
}

async fn open_grant(
    planes: &Planes,
    corr: u64,
    params: Value,
    clock: Option<&ManualWallClock>,
) -> Value {
    let service = ScriptedCarrier::default();
    let configured = service.install(planes.clone());
    let (writer, mut frames) = mpsc::channel(8);
    let request = |corr, method, params| {
        Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            MANAGEMENT_CHANNEL,
            MANAGEMENT_EPOCH,
            corr,
            serde_json::to_vec(&json!({"method": method, "params": params})).unwrap(),
        )
        .unwrap()
    };
    cerebellum::handle_frame_for_test(
        request(corr, cerebellum::management::OPEN_GRANT, params),
        &writer,
        &configured,
    )
    .await
    .unwrap();
    let pending = consent_frame(&mut frames).await;
    assert_eq!(pending.header.ty, FrameType::Response);
    assert_eq!(pending.header.corr, corr);
    let reply = body(&pending);
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    let ask_id = reply["ask_id"].as_str().expect("the pending request id");
    assert!(!ask_id.is_empty() && reply.get("severity_ceiling").is_none());
    let card = service.card(MANAGEMENT_CHANNEL, MANAGEMENT_EPOCH).await;
    assert_eq!(body(&card)["id"], ask_id);
    if let Some(clock) = clock {
        // A replacement answer must be newer than the existing grant. Advance
        // both clocks after the card is raised and then record acceptance.
        clock.advance_ms(1);
        planes
            .lease_clock()
            .advance_for_test(Duration::from_millis(1));
    }
    let answer = accepted_website_answer(planes, "allow_30m");
    let answered_at_ms = answer["answered_at_ms"].as_u64().unwrap();
    assert!(service.answer_id(ask_id, ScriptedAnswer::Answered(answer)));

    // The pending call has returned, so a new management request drains the
    // registered answer before the test reads the resulting permission.
    cerebellum::handle_frame_for_test(
        request(99001, "test.drain", json!({})),
        &writer,
        &configured,
    )
    .await
    .unwrap();
    let drained = consent_frame(&mut frames).await;
    assert_eq!(drained.header.corr, 99001);
    assert_eq!(drained.header.ty, FrameType::Error);

    let store = planes.management.agent_grants();
    assert!(
        store
            .live_rows(None, store.now_ms())
            .unwrap()
            .iter()
            .any(|row| {
                row.card_ref.as_deref() == Some(ask_id)
                    && row.granted_at_ms == answered_at_ms
                    && row.expires_at_ms.is_some()
            }),
        "the affirmative answer mints a timed grant for {ask_id} at {answered_at_ms}"
    );
    reply
}

/// The level of the grant minted by the answer to the question `ask_id`.
/// The pending reply itself never states the level the person was offered.
pub(super) fn minted_level(planes: &Planes, ask_id: &str) -> Value {
    let store = planes.management.agent_grants();
    let row = store
        .live_rows(None, store.now_ms())
        .unwrap()
        .into_iter()
        .find(|row| row.card_ref.as_deref() == Some(ask_id))
        .expect("the answered question minted a grant");
    json!(row.max_level)
}
