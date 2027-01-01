use super::*;
use crate::for_tests::abilities::use_tool::withdrawal::{fixture_with, withheld, KEY, TITLE};

/// The refusal in place of an answer says that the ability may have changed
/// something, both when the answer is first sent and when it is repeated.
#[tokio::test]
async fn a_withheld_answer_says_that_the_ability_had_acted() {
    let fixture = fixture_with(None);
    let stamp = fixture.store().snapshot(AGENT, CALENDAR).unwrap().stamp;
    let kept =
        cerebellum_ability_service::for_tests::ability_use::kept_after_one_action(CALENDAR, stamp);
    fixture.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    let answer = json!({"ability": CALENDAR, "result": TITLE});

    let facts = fixture.planes.routes.get(CHANNEL, 1).unwrap();
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::tool_dispatch::ability_calls::send_replay(
        &fixture.planes,
        &facts,
        &writer,
        (subc_protocol::PROTOCOL_VERSION, CHANNEL, 1, 7),
        answer.clone(),
        Some(kept.clone()),
        KEY.into(),
    )
    .await
    .unwrap();
    let sent = serde_json::from_slice(&outgoing.try_recv().unwrap().body).unwrap();
    let repeated = crate::ability_use::check_delivery(
        fixture.planes.ability_lookup(),
        AGENT,
        &answer,
        Some(&kept),
    )
    .await
    .unwrap()
    .unwrap();
    for refusal in [sent, repeated] {
        withheld(&refusal);
        assert_eq!(
            refusal["ability_progress"],
            json!({"host_calls":1,"acted":true})
        );
        assert!(
            refusal["remedy"]
                .as_str()
                .unwrap()
                .starts_with("Earlier steps may already have run"),
            "{refusal}"
        );
    }
}
