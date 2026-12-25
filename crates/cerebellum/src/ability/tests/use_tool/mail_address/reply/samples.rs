//! What the Fonso gets for a reply, and the card as it is filed with Approvals,
//! recorded from the real handler.

use super::*;
use crate::test_support::mail_address_samples::sample;

const TEXT_SENT: &str = "Thank you. The invoice is on its way.\n";

struct Sampled(Replies);

impl Sampled {
    fn new(fake: Fake) -> Self {
        Self(Replies::with(fake))
    }

    /// Every sample answers the same request.
    async fn start(&self) -> mpsc::Receiver<Frame> {
        let arguments = json!({
            "ability": MAIL_ADDRESS, "action": "messages.reply",
            "input": {"id": self.0.id().await, "text": TEXT_SENT},
        });
        let body = json!({
            "name": ABILITY_USE, "arguments": arguments, "call_key": "a-new-key-for-each-reply",
        })
        .to_string();
        sample("reply.request", body.as_bytes());
        self.0.start_raw(body).await
    }

    async fn shown(&self) -> Shown {
        self.0.shown_by(self.start()).await
    }
}

async fn finish(name: &str, outgoing: &mut mpsc::Receiver<Frame>) {
    let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.ty, FrameType::Response, "{name}");
    sample(&format!("reply.{name}.reply"), &reply.body);
}

/// The random name of the review and the time that is left are replaced.
fn filed(name: &str, mut card: Value) {
    let id = card["requester_ref"].as_str().unwrap();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    card["requester_ref"] = json!("00000000000000000000000000000001");
    let expiry = card["expires_in_ms"].as_u64().unwrap();
    // Longer than an email's card may stay, unless the call ends before.
    assert!(expiry > 600_000 && expiry <= 1_800_000, "{expiry}");
    card["expires_in_ms"] = json!(900_000);
    let request = json!({"method": REQUEST, "params": card});
    sample(name, &serde_json::to_vec(&request).unwrap());
}

#[tokio::test]
async fn replies_and_their_cards_match_the_recorded_samples() {
    let rig = Sampled::new(Fake::default());
    let shown = rig.shown().await;
    filed("reply.card", shown.card.clone());
    finish("sent", &mut shown.choose("approve")).await;

    // Mail is set to add the sender to Cc of every message.
    let rig = Sampled::new(hooked(|at| {
        matches!(at, ReadBack | FinalReadBack).then_some(Change::Added {
            cc: Some(&[OWN]),
            bcc: Some(&[]),
        })
    }));
    let shown = rig.shown().await;
    finish("sent.copy-to-sender", &mut shown.choose("approve")).await;

    // The same email once more, now with everything a card can say.
    let rig = Sampled::new(hooked(|at| (at == Send).then_some(Change::LostReply)));
    rig.0.mail.set_quoted(true);
    rig.0
        .mail
        .change(|mail| mail.headers = Some(HEADERS.replace("dmarc=pass", "dmarc=fail")));
    let shown = rig.shown().await;
    filed("reply.card.not-proven", shown.card.clone());
    finish("uncertain", &mut shown.choose("approve")).await;

    // Two notes on one card: already answered, at an unknown provider.
    let rig = Sampled::new(Fake::default());
    rig.0.mail.change(|mail| {
        mail.server = Some("imap.example.net".into());
        mail.replied_to = Some(true);
    });
    let shown = rig.shown().await;
    filed("reply.card.two-notes", shown.card.clone());
    assert_eq!(shown.answer("deny").await["outcome"], "declined");

    let rig = Sampled::new(Fake::default());
    let shown = rig.shown().await;
    rig.0.mail.change(|mail| mail.inbox = false);
    finish("original-changed", &mut shown.choose("approve")).await;

    let rig = Sampled::new(Fake::default());
    let shown = rig.shown().await;
    rig.0.mail.change(|mail| mail.replied_to = Some(true));
    finish("original-answered", &mut shown.choose("approve")).await;

    let rig = Sampled::new(hooked(|at| {
        (at == SetSender).then_some(Change::KeepsSender)
    }));
    let shown = rig.shown().await;
    finish("sender-unavailable.draft", &mut shown.choose("approve")).await;

    for (name, from) in [
        ("recipient-unclear", "ada@example.com, eve@example.com"),
        ("recipient-unsupported", "wera&writer@example.com"),
    ] {
        let rig = Sampled::new(Fake::default());
        rig.0.mail.change(|mail| {
            mail.headers = Some(format!("From: {from}\n"));
            mail.full.details.from.as_mut().unwrap().address = from.into();
        });
        finish(name, &mut rig.start().await).await;
    }

    // No enabled account of Mail lists the saved address.
    let rig = Sampled::new(hooked(|at| {
        (at == Accounts).then_some(Change::DisableAccount)
    }));
    finish("sender-unavailable", &mut rig.start().await).await;
}
