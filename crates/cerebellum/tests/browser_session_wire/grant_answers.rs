use super::{cingulate_answer, HANG_GUARD, MANAGEMENT_CHANNEL, MANAGEMENT_EPOCH};
use cerebellum::browser_standing_grants::ManualWallClock;
use cerebellum::Planes;
use serde_json::{json, Value};
use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};

/// Send `browser.open_grant` with exactly `params`, allow the question, and
/// wait until the grant is minted. Returns the reply with the minted ceiling.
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
    let opening = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        MANAGEMENT_CHANNEL,
        MANAGEMENT_EPOCH,
        corr,
        serde_json::to_vec(&json!({
            "method": cerebellum::management::OPEN_GRANT,
            "params": params,
        }))
        .unwrap(),
    )
    .unwrap();
    let store = planes.management.agent_grants();
    let mut answer = json!({"decision": "allow_30m"});
    if clock.is_some() {
        answer["answered_at_ms"] = json!(store.now_ms() + 1);
    }
    let reply = cingulate_answer::answer_cards_observing(
        planes,
        opening,
        answer,
        "browser.open_grant",
        |_| {
            // Advance after the card is raised so a replacement can prove the
            // answer is newer than both the request and the existing grant.
            if let Some(clock) = clock {
                clock.advance_ms(1);
            }
        },
    )
    .await
    .expect("the grant request and its question complete");
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    tokio::time::timeout(HANG_GUARD, async {
        while !store
            .live_rows(None, store.now_ms())
            .unwrap()
            .iter()
            .any(|row| row.card_ref.as_deref() == reply["ask_id"].as_str())
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the affirmative answer mints a grant");
    reply
}
