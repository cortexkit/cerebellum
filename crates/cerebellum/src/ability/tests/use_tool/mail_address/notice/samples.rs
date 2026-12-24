//! What an automation gets from its checks, recorded from the real handler.

use super::*;
use crate::test_support::mail_address_samples::sample;

const NINE_MS: u64 = 1_798_016_400_000;
const FIVE_MINUTES_MS: u64 = 300_000;

impl Rig {
    /// One check as sent and its reply, both compared with their samples.
    async fn sampled(&self, name: &str, arguments: Value) -> Value {
        let body = serde_json::to_vec(&json!({"name": NAME, "arguments": arguments})).unwrap();
        sample(&format!("check.{name}.request"), &body);
        let (ty, reply) = send_bytes(&self.f, FLOW, body).await;
        assert_eq!(ty, FrameType::Response, "{name}");
        sample(&format!("check.{name}.reply"), &reply);
        serde_json::from_slice(&reply).unwrap()
    }
}

#[tokio::test]
async fn an_automations_checks_match_the_recorded_samples() {
    let Some(mut rig) = automation().await else {
        return;
    };
    let clock = rig.set_mail_notice_clock(NINE_MS);
    // Mail that came one minute after the check before.
    let receive = |numbers: Vec<u64>| {
        let since = clock.fetch_add(FIVE_MINUTES_MS, Ordering::Relaxed);
        let second = (since / 1_000) as i64 + 60;
        rig.mail.replace(
            numbers
                .into_iter()
                .map(|number| Message::new("account-a", number, second, ADDRESS))
                .collect(),
        );
    };
    let from = |reply: &Value| json!({"cursor": reply["cursor"]});
    let found = |reply: &Value| (reply["count"].as_u64(), reply["more"].as_bool());

    receive(vec![]);
    let first = rig.sampled("first", json!({})).await;
    assert_eq!(found(&first), (Some(0), Some(false)));
    receive(vec![]);
    let none = rig.sampled("nothing-new", from(&first)).await;
    assert_eq!(found(&none), (Some(0), Some(false)));
    receive(vec![1, 2]);
    let two = rig.sampled("two-new", from(&none)).await;
    assert_eq!(found(&two), (Some(2), Some(false)));
    receive((11..=61).collect());
    let more = rig.sampled("more", from(&two)).await;
    assert_eq!(found(&more), (Some(50), Some(true)));
    let rest = rig.sampled("rest", from(&more)).await;
    assert_eq!(found(&rest), (Some(1), Some(false)));

    change(&rig.grants(), Some(NEW_ADDRESS));
    let reset = rig.sampled("reset", from(&rest)).await;
    assert_eq!(reset["reset"], true);
    assert_eq!(found(&reset), (Some(0), Some(false)));
    let since = clock.fetch_add(FIVE_MINUTES_MS, Ordering::Relaxed);
    let second = (since / 1_000) as i64 + 60;
    let mut mails = [71, 72].map(|number| Message::new("account-a", number, second, NEW_ADDRESS));
    mails[0].passed_over = true;
    rig.mail.replace(mails.into());
    let skipped = rig.sampled("skipped", from(&reset)).await;
    assert_eq!(found(&skipped), (Some(1), Some(false)));
    assert_eq!(skipped["skipped"], 1);
    rig.mail.set_state(State::NotRunning);
    let closed = rig.sampled("mail-unavailable", from(&reset)).await;
    assert_eq!(closed["outcome"], "mail_unavailable");
    change(&rig.grants(), None);
    let off = rig.sampled("mail-address-off", from(&reset)).await;
    assert_eq!(off["outcome"], "mail_address_off");

    let row = catalog_row(&rig.f, FLOW).await.expect("the row");
    sample("catalog-row", &serde_json::to_vec(&row).unwrap());
}
