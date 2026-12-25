//! Mail can be set to put the sender into Cc or Bcc of every message, replies
//! included.

use super::*;
use crate::ability_use::host_command::mail::tests::Added;

/// The account lists the saved address in this spelling.
const ME: &[&str] = &["From@EXAMPLE.net"];
const NONE: Added = Some(&[]);
const COPIED: &str =
    "Mail's settings add a copy for the sender, so one also went to From@example.net.";

fn rig(first: (Added, Added), last: (Added, Added)) -> Replies {
    Replies::with(hooked(move |step| {
        let (cc, bcc) = match step {
            ReadBack => first,
            FinalReadBack => last,
            _ => return None,
        };
        Some(Change::Added { cc, bcc })
    }))
}

#[tokio::test]
async fn a_reply_goes_out_with_the_copy_that_mail_adds_for_the_sender() {
    for added in [(Some(ME), NONE), (NONE, Some(ME)), (Some(ME), Some(ME))] {
        let rig = rig(added, added);
        let input = json!({"id": rig.id().await, "text": BODY});
        let shown = rig.shown().await;
        // The person sees the email as the Fonso wrote it.
        let preview = shown.card["transient_preview"]["text"].as_str().unwrap();
        assert!(!preview.contains("Cc"), "{preview}");
        let reply = shown.answer("approve").await;
        assert_eq!(
            reply,
            json!({
                "ability": MAIL_ADDRESS, "version": "1.0.0", "action": "messages.reply",
                "result": {"status": "sent", "copy_to_sender": true}, "message": COPIED,
            })
        );

        // The first answer again, and in the form that a model reads.
        let again = receive(&mut rig.start_with(input.clone(), REPLY_KEY).await).await;
        assert_eq!(again, reply);
        declare_tool_result_reader(&rig.f);
        let again = receive(&mut rig.start_with(input, REPLY_KEY).await).await;
        assert_eq!(again["structuredContent"], reply);
        assert_eq!(again["content"], json!([{"type": "text", "text": COPIED}]));
        assert_eq!(rig.sent(), 1);
        // It checks that no address is in the journal.
        assert_eq!(rig.journal().await[0]["outcome"], "sent");
    }
}

#[tokio::test]
async fn anybody_else_in_cc_or_bcc_stops_a_reply_at_either_look() {
    let refusal = json!({
        "outcome": "content_mismatch", "cause": "cc_bcc",
        "residual_message": true, "message": NOT_SENT,
    });
    let others: [Added; 4] = [
        Some(&["extra@example.net"]),
        Some(&["private-mail-alias@example.net"]),
        Some(&["From@EXAMPLE.net", "extra@example.net"]),
        None,
    ];
    for other in others {
        for wrong in [(other, NONE), (NONE, other)] {
            for (first, last) in [(wrong, (NONE, NONE)), ((Some(ME), Some(ME)), wrong)] {
                let rig = rig(first, last);
                assert_eq!(rig.approved().await, refusal, "{first:?} {last:?}");
                assert_eq!(rig.sent(), 0, "{first:?} {last:?}");
            }
        }
    }
}
