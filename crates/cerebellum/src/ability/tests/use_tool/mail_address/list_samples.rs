//! What a Fonso gets from `messages.list`, recorded from the real handler.

use super::*;
use crate::test_support::mail_address_samples::sample;

#[tokio::test]
async fn a_list_with_skipped_messages_and_its_request_match_the_recorded_samples() {
    let Some(rig) = Rig::new() else { return };
    let mut inbox = [message(1, ADDRESS), message(2, ADDRESS)];
    inbox[1].passed_over = true;
    rig.mail.replace(inbox.into());
    let input = json!({"limit": 5});
    let arguments = json!({"ability": MAIL_ADDRESS, "action": "messages.list", "input": input});
    let request = json!({"name": ABILITY_USE, "arguments": arguments});
    sample(
        "messages-list.skipped.request",
        &serde_json::to_vec(&request).unwrap(),
    );
    let reply = rig.read("messages.list", input, None).await;
    assert_eq!(reply["result"]["skipped"], 1);
    assert_eq!(reply["result"]["items"].as_array().unwrap().len(), 1);
    sample(
        "messages-list.skipped.reply",
        &serde_json::to_vec(&reply).unwrap(),
    );
}
