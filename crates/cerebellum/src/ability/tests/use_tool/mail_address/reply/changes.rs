//! Something changes while the person looks at the card, or while the reply is
//! being built.

use super::*;
use crate::{mail_address::SourceError, management_dispatch::ability_access};

const CHANGED: &str =
    "The original email changed or was moved meanwhile. Nothing was sent. Read it again.";

type MailChange = fn(&mut Message);

/// Every way in which the answered email can stop being the one on the card.
const MAIL_CHANGES: [MailChange; 6] = [
    |mail| mail.inbox = false,
    |mail| mail.full.details.mail.junk = true,
    |mail| mail.full.details.mail.to[0].address = "other@example.net".into(),
    |mail| mail.full.details.mail.key.message_id = Some("<other@example.com>".into()),
    |mail| {
        let headers = HEADERS.replace(WRITER, "eve@example.com");
        mail.headers = Some(headers);
        mail.full.details.from.as_mut().unwrap().address = "eve@example.com".into();
    },
    |mail| mail.headers = None,
];

/// Stops the worker in Mail at `step`, and lets the test do something there.
fn paused_at(step: Step) -> (Fake, Arc<Notify>, std::sync::mpsc::Sender<()>) {
    let entered = Arc::new(Notify::new());
    let (release, pause) = std::sync::mpsc::channel();
    let (ready, pause) = (Arc::clone(&entered), Mutex::new(pause));
    let fake = hooked(move |at| {
        if at == step {
            ready.notify_one();
            pause.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
        }
        None
    });
    (fake, entered, release)
}

async fn entered(signal: &Notify) {
    tokio::time::timeout(HANG_GUARD, signal.notified())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_email_that_changed_behind_the_card_is_not_answered() {
    for (case, change) in MAIL_CHANGES.into_iter().enumerate() {
        let rig = Replies::new();
        let shown = rig.shown().await;
        rig.mail.change(change);
        let expected = json!({"outcome": "original_changed", "message": CHANGED});
        assert_eq!(shown.answer("approve").await, expected, "{case}");
        rig.assert_nothing_made();
    }
}

#[tokio::test]
async fn an_email_that_changes_while_the_reply_is_built_is_not_answered() {
    for (case, change) in MAIL_CHANGES.into_iter().enumerate() {
        let (fake, building, release) = paused_at(SaveBeforeSend);
        let rig = Replies::with(fake);
        let mut outgoing = rig.shown().await.choose("approve");
        entered(&building).await;
        rig.mail.change(change);
        release.send(()).unwrap();
        let draft = "A draft of it may be in Drafts in Apple Mail.";
        let expected = json!({
            "outcome": "original_changed", "message": format!("{CHANGED} {draft}"),
            "residual_message": true,
        });
        assert_eq!(receive(&mut outgoing).await, expected, "{case}");
        assert_eq!(rig.sent(), 0, "{case}");
    }
}

#[tokio::test]
async fn the_same_email_under_another_number_is_answered_by_that_number() {
    let rig = Replies::new();
    let shown = rig.shown().await;
    rig.mail
        .change(|mail| mail.full.details.mail.key.number = 99);
    assert_eq!(shown.answer("approve").await["result"]["status"], "sent");
    assert_eq!(rig.fake.replied_to(), [99]);
}

#[tokio::test]
async fn a_mail_that_closes_meanwhile_gives_its_reason() {
    let (fake, building, release) = paused_at(SaveBeforeSend);
    let rig = Replies::with(fake);
    let mut outgoing = rig.shown().await.choose("approve");
    entered(&building).await;
    rig.mail.fail_original(SourceError::NotRunning);
    release.send(()).unwrap();
    let reply = receive(&mut outgoing).await;
    assert_eq!(reply["outcome"], "mail_unavailable");
    assert_eq!(reply["reason"], "not_running");
    assert_eq!(reply["residual_message"], true);
    assert_eq!(rig.sent(), 0);
}

#[tokio::test]
async fn a_permission_that_ends_behind_the_card_ends_the_reply() {
    for address in [None, Some("orders@example.com")] {
        let rig = Replies::new();
        let shown = rig.shown().await;
        let asked = rig.mail.questions();
        change(&rig.grants(), address);
        let reply = shown.answer("approve").await;
        assert_eq!(reply, json!({"outcome": "withdrawn"}), "{address:?}");
        rig.assert_nothing_made();
        assert_eq!(rig.mail.questions(), asked, "the email isn't read again");
    }
}

#[tokio::test]
async fn a_permission_or_rule_that_changes_while_the_reply_is_built_stops_it() {
    for step in [SetSubject, SaveBeforeSend, FinalReadBack] {
        for blocked in [false, true] {
            let (fake, building, release) = paused_at(step);
            let rig = Replies::with(fake);
            let mut outgoing = rig.shown().await.choose("approve");
            entered(&building).await;
            let code = if blocked {
                rig.add_rule(Effect::Block, RecipientScope::Anyone {}).await;
                "blocked_by_rule"
            } else {
                change(&rig.grants(), None);
                "withdrawn"
            };
            release.send(()).unwrap();
            let expected = json!({
                "outcome": code, "residual_message": true, "message": NOT_SENT,
            });
            assert_eq!(receive(&mut outgoing).await, expected, "{step:?}");
            assert_eq!(rig.sent(), 0, "{step:?}");
        }
    }
}

#[tokio::test]
async fn a_dont_allow_that_comes_behind_the_card_takes_it_back() {
    let rig = Replies::new();
    let shown = rig.shown().await;
    rig.add_rule(Effect::Block, RecipientScope::Anyone {}).await;
    let reply = shown.answer("approve").await;
    assert_eq!(reply, json!({"outcome": "withdrawn"}));
    rig.assert_nothing_made();
}

async fn withdraw(rig: &Replies) -> Value {
    let settings = CHANNEL + 5;
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("ability-use-fixture", "settings"),
        Some(subc_protocol::Principal::Direct),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    facts.operator_app = Some(subc_protocol::peer::OperatorApp::new("alfonso-desktop", 42));
    rig.f.planes.routes.insert(settings, 1, facts);
    let params = json!({"agent_id": AGENT, "ability": MAIL_ADDRESS});
    let body = json!({"method": ability_access::REVOKE, "params": params}).to_string();
    let flags = crate::control_flags();
    let frame = Frame::build(FrameType::Request, flags, settings, 1, 7, body.into()).unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, &rig.f.planes)
        .await
        .unwrap();
    receive(&mut outgoing).await
}

#[tokio::test]
async fn a_withdrawal_waits_for_a_reply_that_is_being_handed_over() {
    let withdrawn = json!({"result": {"state": "none"}});
    let (mut fake, _, _) = paused_at(Send);
    let entering = Arc::new(Notify::new());
    let (release, pause) = std::sync::mpsc::channel();
    let (ready, pause) = (Arc::clone(&entering), Mutex::new(pause));
    fake.hook = None;
    fake.before_event = Some(Arc::new(move |at| {
        if at == Send {
            ready.notify_one();
            pause.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
        }
        None
    }));
    let rig = Replies::with(fake);
    let mut outgoing = rig.shown().await.choose("approve");
    entered(&entering).await;

    // Mail gets the reply only after the wait has run out.
    let unconfirmed = withdraw(&rig).await;
    assert_eq!(unconfirmed["outcome"], "save_unconfirmed", "{unconfirmed}");
    assert_eq!(rig.sent(), 0);
    let uncertain = receive(&mut outgoing).await;
    assert_eq!(uncertain["result"]["status"], "uncertain");
    assert_eq!(uncertain["effect_status"], "effect_indeterminate");

    {
        let repeat = withdraw(&rig);
        tokio::pin!(repeat);
        let early = tokio::time::timeout(Duration::from_millis(100), repeat.as_mut()).await;
        assert!(early.is_err(), "confirmed during the Send");
        release.send(()).unwrap();
        assert_eq!(repeat.await, withdrawn);
    }
    assert_eq!(rig.sent(), 1);
}
