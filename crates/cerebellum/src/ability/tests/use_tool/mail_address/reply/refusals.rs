//! What a reply refuses before the person is asked, and what it finds wrong
//! with the message that Mail made.

use super::*;

fn outcome(code: &str, message: &str) -> Value {
    json!({"outcome": code, "message": message})
}

const UNCLEAR: &str =
    "This email doesn't name one clear sender, so it can't be answered. Nothing was sent.";
const UNSUPPORTED: &str = "This sender's address has characters that Alfonso can't send to. Nothing was sent. Tell the person, who can answer in Mail.";
const NO_SENDER: &str = "Mail on this computer can't send from this address. Nothing was sent. Tell the person, who can add the address to the account in Mail's settings.";

#[tokio::test]
async fn an_email_without_one_clear_sender_gets_no_card() {
    type Case = Box<dyn Fn(&mut Message)>;
    let from = |header: &'static str| -> Case {
        Box::new(move |mail| {
            let line = "From: Wera Writer <writer@example.com>";
            mail.headers = Some(HEADERS.replace(line, header));
        })
    };
    let cases: [Case; 6] = [
        from("From: writer@example.com, other@example.com"),
        from("X-Without: a sender"),
        from("From: From@example.net"),
        // Mail shows somebody else.
        from("From: other@example.com"),
        Box::new(|mail| mail.headers = None),
        Box::new(|mail| mail.full.details.from = None),
    ];
    for (case, change) in cases.into_iter().enumerate() {
        let rig = Replies::new();
        rig.mail.change(change);
        let refusal = outcome("reply_recipient_unclear", UNCLEAR);
        assert_eq!(rig.refused().await, refusal, "{case}");
        assert_eq!(rig.fake.steps(), [], "{case}");
    }
}

/// The rules compare addresses by a grammar that doesn't know these, so a
/// "Don't allow" would silently let them through.
#[tokio::test]
async fn an_address_that_no_rule_can_match_is_refused_by_itself() {
    for address in [
        "o'brien@example.com",
        "\"wera writer\"@example.com",
        "wéra@example.com",
        "wera@exämple.com",
    ] {
        let rig = Replies::new();
        rig.add_rule(Effect::Block, RecipientScope::Anyone {}).await;
        rig.mail.change(|mail| {
            let headers = HEADERS.replace(WRITER, address);
            mail.headers = Some(headers);
            mail.full.details.from.as_mut().unwrap().address = address.into();
        });
        let reply = rig.refused().await;
        assert_eq!(reply["outcome"], "reply_recipient_unclear", "{address}");
        if address.starts_with("o'") {
            assert_eq!(reply["message"], UNSUPPORTED);
        }
        // The rules weren't even asked: that needs the accounts.
        assert_eq!(rig.fake.steps(), [], "{address}");
    }
}

#[tokio::test]
async fn a_saved_address_that_mail_does_not_list_gets_no_card() {
    for address in ["somebody@example.net", "o'brien@example.net"] {
        let rig = Replies::new();
        change(&rig.grants(), Some(address));
        rig.mail.change(|mail| {
            mail.full.details.mail.to[0].address = address.into();
        });
        assert_eq!(
            rig.refused().await,
            outcome("reply_sender_unavailable", NO_SENDER)
        );
        rig.assert_nothing_made();
    }
}

#[tokio::test]
async fn a_message_that_isnt_the_approved_one_is_never_sent() {
    let mut sender = outcome(
        "reply_sender_unavailable",
        &format!("{NO_SENDER} A draft of it may be in Drafts in Apple Mail."),
    );
    sender["residual_message"] = json!(true);
    let other = |cause: &str| {
        json!({
            "outcome": "content_mismatch", "cause": cause,
            "residual_message": true, "message": NOT_SENT,
        })
    };
    for (step, change, expected) in [
        (SetSender, Change::KeepsSender, sender.clone()),
        (ReadBack, Change::ExtraTo, other("recipients")),
        (ReadBack, Change::Cc, other("cc_bcc")),
        (ReadBack, Change::Bcc, other("cc_bcc")),
        (ReadBack, Change::Attachment, other("content")),
        (ReadBack, Change::Subject, other("subject")),
        (ReadSignature, Change::OtherText, other("content")),
        (FinalReadBack, Change::Sender, sender),
        (FinalReadBack, Change::ExtraTo, other("recipients")),
        (FinalReadBack, Change::Attachment, other("content")),
        (FinalSignature, Change::OtherSignature, other("content")),
    ] {
        let fake = hooked(move |at| (at == step).then_some(change));
        let rig = Replies::with(fake);
        assert_eq!(rig.approved().await, expected, "{step:?}");
        assert_eq!(rig.sent(), 0, "{step:?}");
        assert_eq!(rig.fake.signatures(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_closed_mail_and_an_unknown_email_refuse_as_a_read_does() {
    let rig = Replies::new();
    let id = rig.id().await;
    rig.mail.set_state(State::NotRunning);
    let input = json!({"id": id, "text": BODY});
    let closed = receive(&mut rig.start_with(input, "closed").await).await;
    assert_eq!(closed["outcome"], "mail_unavailable");
    assert_eq!(closed["reason"], "not_running");
    let get = json!({"id": id});
    let read = rig.f.call(CHANNEL, MAIL_ADDRESS, "messages.get", get, None);
    assert_eq!(closed, read.await.1);

    rig.mail.set_state(State::Ready);
    let input = json!({"id": "made-up", "text": BODY});
    let unknown = receive(&mut rig.start_with(input, "unknown").await).await;
    assert_eq!(unknown, json!({"outcome": "mail_not_found"}));
    assert_eq!(rig.f.service.opens(), 0, "no card");
    assert_eq!(rig.fake.steps(), []);
}

#[tokio::test]
async fn only_an_id_and_a_text_are_taken_and_only_with_a_call_key() {
    let rig = Replies::new();
    let asked = rig.mail.questions();
    let body = |input: &str, key: &str| {
        format!(
            r#"{{"name":"ability_use","arguments":{{"ability":"{MAIL_ADDRESS}","action":"messages.reply","input":{input}}}{key}}}"#
        )
    };
    let keyless = rig.start_raw(body(r#"{"id":"a","text":"b"}"#, "")).await;
    let mut keyless = keyless;
    assert_eq!(
        receive(&mut keyless).await,
        json!({"outcome": "call_key_required"})
    );

    let long = format!(r#"{{"id":"a","text":"{}"}}"#, "x".repeat(65_537));
    for (n, (input, reason)) in [
        (r#"{"id":"a"}"#, None),
        (r#"{"text":"b"}"#, None),
        (r#"{"id":"a","text":""}"#, None),
        (r#"{"id":"a","text":7}"#, None),
        (r#"{"id":"a","text":"b","to":["eve@example.com"]}"#, None),
        (r#"{"id":"a","text":"b","subject":"c"}"#, None),
        (long.as_str(), None),
        (
            r#"{"id":"a","text":"b","text":"c"}"#,
            Some("duplicate_member"),
        ),
        (r#"{"id":"a","text":" \n"}"#, Some("blank")),
        (r#"{"id":"a","text":"a\u0000b"}"#, Some("text_control")),
        (r#"{"id":"a","text":"a\u202eb"}"#, Some("text_control")),
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!(r#","call_key":"key-{n}""#);
        let reply = receive(&mut rig.start_raw(body(input, &key)).await).await;
        assert_eq!(
            reply["outcome"], "ability_input_invalid",
            "{input}: {reply}"
        );
        let given = reply["detail"]["reason_code"].as_str();
        assert_eq!(given, reason, "{input}: {reply}");
    }
    assert_eq!(rig.mail.questions(), asked);
    assert_eq!(rig.f.service.opens(), 0, "no card");
}
