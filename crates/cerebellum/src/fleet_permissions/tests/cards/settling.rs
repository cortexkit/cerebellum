//! How an answer is settled: by one of several calls, after a removal, and with an older
//! permission of this computer beside it. And which choice asks for the device check.

use super::stand_in::{removal_by_row, tapped};
use super::*;

impl Module {
    /// What the card's own history says came of the answer.
    fn history(&self) -> Value {
        let card = self.planes.consent.raised(CARD).unwrap();
        serde_json::to_value(card.lifecycle).unwrap()["website_effect"].clone()
    }
}

/// Approvals takes a second to say whether a tap is enough. Meanwhile another call of the
/// same Fonso reads the answers.
#[tokio::test]
async fn another_call_settles_an_answer_like_the_one_that_still_takes_it_in() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    desk.setting.hangs.store(true, Ordering::SeqCst);
    let (called, asked) = tokio::sync::oneshot::channel();
    let (send, reply) = tokio::sync::oneshot::channel();
    module
        .consent
        .raises(CARD)
        .script
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let other_call = async {
        tokio::time::timeout(HANG_GUARD, asked)
            .await
            .expect("the call asks the person")
            .unwrap();
        desk.pass(2);
        let card = module.consent.cards().pop().unwrap();
        let (answer, _) = tapped(&desk, &card);
        module.consent.feed(json!([answer.clone()]));
        send.send(answer).unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            while desk.setting.asked.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the first call takes the answer in");
        let status = json!({"name": "browser_use", "arguments": {"action": "status"}});
        exchange(&module.planes, HEAD, 4, status).await;
    };
    let (reply, ()) = tokio::join!(module.call(open_page(SITE)), other_call);
    assert_eq!(desk.setting.asked.load(Ordering::SeqCst), 2);
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(module.navigations(), 1);
    let [row] = &desk.rows_of_this_computer()[..] else {
        panic!("one row for 30 minutes");
    };
    let history = module.history();
    assert_eq!(history["outcome"], "applied", "{history}");
    assert_eq!(
        history["expires_no_later_than_ms"],
        json!(row.expires_at_ms)
    );
}

#[tokio::test]
async fn the_history_says_what_the_settled_answer_did() {
    let applied = |history: &Value| history["outcome"] == "applied";
    let desk = Desk::ready().await;
    let signed = module(&desk).await;
    let answer = async |card: &Value| desk.signed(card, ALWAYS);
    signed.open_page(&desk, SITE, answer).await;
    let history = signed.history();
    assert!(applied(&history), "{history}");
    assert_eq!(history.get("expires_no_later_than_ms"), None);

    let desk = Desk::ready().await;
    let refused = module(&desk).await;
    let answer = async |_: &Value| desk.chosen(ALWAYS, Some(json!(["nothing"])));
    refused.open_page(&desk, SITE, answer).await;
    assert_eq!(refused.history(), json!({"outcome": "not_applied"}));

    // Nobody waits, and the permission can't count yet. It can begin to at any moment.
    let desk = Desk::ready().await;
    let later = module(&desk).await;
    let card = later.card_for(&[SITE], 3).await;
    desk.pass(2);
    let (answer, _) = tapped(&desk, &card);
    later.consent.feed(json!([answer]));
    later.asks_again(SITE).await;
    assert!(later.planes.consent.raised(CARD).unwrap().applied);
    assert_eq!(later.history(), Value::Null);
}

#[tokio::test]
async fn an_answer_that_a_removal_has_overtaken_says_so() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    let answer = async |card: &Value| {
        let removal = removal_by_row(9, &row_key(FONSO, EXAMPLE), desk.clock_now());
        desk.deliver(&removal).await.unwrap();
        desk.signed(card, ALWAYS)
    };
    let reply = module.open_page(&desk, SITE, answer).await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(
        reply["detail"]["decision"], "removed_since_asked",
        "{reply}"
    );
    assert_eq!(
        reply["remedy"],
        "The person removed a permission for this site after this question was asked, so this answer doesn't count. Retry the action to ask again."
    );
    assert_eq!(module.navigations(), 0);
    assert!(desk.grants.shared_rows().is_empty());
    assert!(desk.rows_of_this_computer().is_empty());
    assert_eq!(module.history(), json!({"outcome": "not_applied"}));
    module.asks_again(SITE).await;
}

/// A program hears it as every other answer that allows nothing.
#[tokio::test]
async fn a_programs_suspended_call_ends_when_a_removal_has_overtaken_the_answer() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    module.consent.raises(CARD);
    let mut request = open_page(SITE);
    request["call_key"] = json!(PROGRAM_CALL);
    let held = decode(exchange(&module.planes, PROGRAM, 3, request).await);
    assert_held(&held, "consent");
    desk.pass(2);
    let removal = removal_by_row(9, &row_key(FONSO, EXAMPLE), desk.clock_now());
    desk.deliver(&removal).await.unwrap();
    let card = module.consent.cards().pop().unwrap();
    module.consent.feed(json!([desk.signed(&card, ALWAYS)]));
    let late = late_key(&module.planes, PROGRAM, PROGRAM_CALL).await;
    assert_eq!(late["entries"][0]["detail"]["consent"], "denied", "{late}");
    assert_eq!(module.navigations(), 0);
}
