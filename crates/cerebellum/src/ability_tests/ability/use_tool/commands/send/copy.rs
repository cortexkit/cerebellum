//! Mail can be set to put the sender into Cc or Bcc of every message. Such an
//! email goes out with the copy, and nobody else may be there.

use super::*;
use cerebellum_ability_service::for_tests::mail_commands::Added;

/// The sender as Mail shows it. The account lists it in this spelling, too.
const ME: &[&str] = &["From@EXAMPLE.net"];
const NONE: Added = Some(&[]);

const COMMANDS: [(&str, &str, &str); 2] = [
    (
        "send",
        "sent",
        "Mail's settings add a copy for the sender, so one also went to From@example.net.",
    ),
    (
        "create_draft",
        "created",
        "Mail's settings add a copy for the sender, so the draft also names From@example.net.",
    ),
];

/// A Mail whose message has these in Cc and Bcc at the first look and at the last.
fn mail(first: (Added, Added), last: (Added, Added)) -> Fake {
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(move |step| {
        let (cc, bcc) = match step {
            ReadBack => first,
            FinalReadBack => last,
            _ => return None,
        };
        Some(Change::Added { cc, bcc })
    }));
    fake
}

async fn call(f: &Fixture, action: &str) -> Value {
    wire_call(f, command(action, SEND, "", Some("copy-key")))
        .await
        .1
}

/// What the model reads of this reply.
fn shown(reply: &Value) -> Value {
    let encoded = crate::tool_result::encode(reply.clone()).unwrap();
    let mut encoded: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(encoded["structuredContent"], *reply);
    encoded["content"].take()
}

#[tokio::test]
async fn a_copy_that_mail_adds_for_the_sender_goes_along_and_the_reply_says_so() {
    for (action, status, message) in COMMANDS {
        for (cc, bcc) in [(Some(ME), NONE), (NONE, Some(ME)), (Some(ME), Some(ME))] {
            let fake = mail((cc, bcc), (cc, bcc));
            let f = rig_for(&fake, false);
            add(&f, Effect::Allow).await;
            let reply = call(&f, action).await;
            assert_eq!(
                reply["result"],
                json!({"status": status, "copy_to_sender": true}),
                "{action} {cc:?} {bcc:?}: {reply}"
            );
            assert_eq!(reply["message"], message);
            assert_eq!(shown(&reply), json!([{"type": "text", "text": message}]));
            assert_eq!(call(&f, action).await, reply, "the same answer again");
            let done = if action == "send" { Send } else { Save };
            let times = fake.steps().iter().filter(|step| **step == done).count();
            assert_eq!(times, 1);
            // The address stays out of the journal.
            assert!(!audit(&f).await[0].to_string().contains("example.net"));
        }
    }
}

#[tokio::test]
async fn an_email_without_a_copy_says_nothing_about_one() {
    // The setting can be turned off meanwhile, so only the last look counts.
    for first in [(NONE, NONE), (Some(ME), NONE)] {
        for (action, status, _) in COMMANDS {
            let fake = mail(first, (NONE, NONE));
            let f = rig_for(&fake, false);
            add(&f, Effect::Allow).await;
            let reply = call(&f, action).await;
            assert_eq!(reply["result"], json!({"status": status}), "{first:?}");
            assert_eq!(reply.get("message"), None);
            assert_eq!(shown(&reply), json!([{"type": "text", "text": "Done."}]));
        }
    }
    // It can also be turned on.
    let fake = mail((NONE, NONE), (Some(ME), NONE));
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let reply = call(&f, "send").await;
    assert_eq!(reply["result"]["copy_to_sender"], true, "{reply}");
}

#[tokio::test]
async fn anybody_else_in_cc_or_bcc_stops_the_email_at_either_look() {
    let others: [Added; 7] = [
        Some(&["extra@example.net"]),
        // Another address of the person's own, in the same account.
        Some(&["private-mail-alias@example.net"]),
        Some(&["From@EXAMPLE.net", "extra@example.net"]),
        Some(&["From@EXAMPLE.net", "From@EXAMPLE.net"]),
        Some(&["From@example.net <extra@example.net>"]),
        Some(&["\"From@example.net\" <From@example.net>"]),
        // Mail doesn't say who it is.
        None,
    ];
    for (action, ..) in COMMANDS {
        let left_behind = match action {
            "send" => NOT_SENT,
            _ => "The draft wasn't finished. An incomplete one may be in Drafts in Apple Mail.",
        };
        for other in others {
            for wrong in [(other, NONE), (NONE, other), (Some(ME), other)] {
                // What was right at the first look doesn't excuse the last one.
                for (first, last) in [(wrong, (NONE, NONE)), ((Some(ME), Some(ME)), wrong)] {
                    let fake = mail(first, last);
                    let f = rig_for(&fake, false);
                    add(&f, Effect::Allow).await;
                    let mut refusal = left(json!({
                        "outcome": "content_mismatch", "cause": "cc_bcc",
                    }));
                    refusal["message"] = json!(left_behind);
                    assert_eq!(call(&f, action).await, refusal, "{first:?} {last:?}");
                    let steps = fake.steps();
                    let done = |step: &Step| matches!(step, Send | Save | Id);
                    assert!(!steps.iter().any(done), "{action}: {steps:?}");
                }
            }
        }
    }
}

#[tokio::test]
async fn an_email_that_may_not_have_gone_out_claims_no_copy() {
    let mut fake = mail((Some(ME), NONE), (Some(ME), NONE));
    let copies = fake.hook.take().unwrap();
    fake.hook = Some(Arc::new(move |step| match step {
        Send => Some(Change::LostReply),
        _ => copies(step),
    }));
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let reply = call(&f, "send").await;
    assert_eq!(reply["result"], json!({"status": "uncertain"}), "{reply}");
    assert_eq!(
        reply["message"],
        "The email may have gone out from Apple Mail."
    );
}

/// The text of the email may also be left among Mail's signatures. The reply then
/// tells both.
#[tokio::test]
async fn a_copy_and_a_signature_that_is_left_are_both_told() {
    let mut fake = mail((Some(ME), NONE), (Some(ME), NONE));
    let copies = fake.hook.take().unwrap();
    fake.hook = Some(Arc::new(move |step| match step {
        DeleteSignature => Some(Change::LostReply),
        _ => copies(step),
    }));
    let f = rig_for(&fake, false);
    add(&f, Effect::Allow).await;
    let reply = call(&f, "send").await;
    let message = reply["message"].as_str().unwrap();
    let both = "The email was sent. Mail's settings add a copy for the sender, so one also went to From@example.net. Its text may still be in Mail's list of signatures as";
    assert!(message.starts_with(both), "{message}");
    assert_eq!(shown(&reply)[0]["text"], *message);
}
