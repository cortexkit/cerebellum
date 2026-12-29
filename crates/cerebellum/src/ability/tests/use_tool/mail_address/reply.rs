//! A Fonso answers one email that came to its address, and the person approves
//! each reply. Mail is a stand-in for reading and another one for writing.

use std::{future::Future, sync::Mutex, time::Duration};

use cortexkit_test_support::ScratchDir;
use subc_protocol::BindIdentity;
use tokio::sync::{oneshot, Notify};

use super::*;
use crate::{
    ability_use::host_command::mail::tests::{Change, Fake, Step, Step::*, TEXT, WRITER},
    email_rules::{self, Add, ComputerId, Effect, RecipientScope, ReviewedAccount},
};

mod changes;
mod copy;
mod memory;
mod order;
mod place;
mod refusals;
mod samples;

/// The saved address. Mail's account lists it in another spelling.
const OWN: &str = "From@example.net";
const MACHINE: &str = "11223344556677889900aabbccddeeff";
const REQUEST: &str = wire::CONSENT_REQUEST;
const AWAIT: &str = wire::CONSENT_AWAIT;
const REPLY_KEY: &str = "reply-key";
const BODY: &str = "Thank you, private-body-marker.\n日本語\n";
/// From a sender that the account's own provider has checked.
const HEADERS: &str = "Return-Path: <writer@example.com>\nAuthentication-Results: mx.google.com;\n       dkim=pass header.i=@example.com header.s=s1 header.b=abc;\n       spf=pass (google.com: domain of writer@example.com designates 192.0.2.1 as permitted sender) smtp.mailfrom=writer@example.com;\n       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=example.com\nFrom: Wera Writer <writer@example.com>\nTo: From@example.net\nSubject: Private question\nMessage-ID: <private-id@example.com>\nDate: Mon, 14 Dec 2026 10:00:00 +0000\n";
const NOT_SENT: &str = "No email was sent. A draft of it may be in Drafts in Apple Mail.";

fn original() -> Message {
    let mut mail = Message::new("inbox-account", 7, 1_800_000_000, OWN);
    let details = &mut mail.full.details;
    details.mail.key.message_id = Some("<private-id@example.com>".into());
    details.from = Some(Address {
        name: Some("Wera Writer".into()),
        address: WRITER.into(),
    });
    details.subject = Some("Private question".into());
    mail.headers = Some(HEADERS.into());
    mail.server = Some("imap.gmail.com".into());
    mail
}

struct Replies {
    f: Fixture,
    mail: FakeMail,
    fake: Fake,
}

impl Replies {
    fn new() -> Self {
        Self::with(Fake::default())
    }

    fn with(fake: Fake) -> Self {
        let mut f = Fixture::with_source(Platform::MacOs, FakeStore::default());
        let mail = FakeMail::new(vec![original()]);
        f.planes.mail_address = Some(Arc::new(MailWorker::start(mail.clone()).unwrap()));
        f.service.report_features(Some(CingulateFeatures {
            transient_preview_once: true,
            ..Default::default()
        }));
        let management = Arc::get_mut(&mut f.planes.management).unwrap();
        management.abilities.set_mail_computer_fixture(computer());
        management.abilities.ability_access_fixture.reply_to_mail = Some(fake.reply_driver());
        management
            .abilities
            .email_rules
            .leftovers
            .connect(fake.remover());
        f.head();
        save_address(f.store(), OWN);
        Self { f, mail, fake }
    }

    /// The files of the email rules and the replies are on disk, in this folder.
    fn with_disk(fake: Fake, home: &ScratchDir) -> Self {
        let mut rig = Self::with(fake);
        let management = Arc::get_mut(&mut rig.f.planes.management).unwrap();
        let rules = home.join("journal").join(email_rules::FILE);
        management.abilities.email_rules = Arc::new(email_rules::Store::isolated_disk(rules));
        rig
    }

    fn grants(&self) -> Arc<AbilityGrants> {
        Arc::clone(
            self.f
                .planes
                .management
                .abilities
                .ability_grants
                .as_ref()
                .unwrap(),
        )
    }

    async fn id(&self) -> Value {
        let list = self
            .f
            .call(CHANNEL, MAIL_ADDRESS, "messages.list", json!({}), None);
        let (_, listed) = list.await;
        listed["result"]["items"][0]["id"].clone()
    }

    async fn start_with(&self, input: Value, key: &str) -> mpsc::Receiver<Frame> {
        let arguments = json!({
            "ability": MAIL_ADDRESS, "action": "messages.reply", "input": input,
        });
        let body = json!({"name": ABILITY_USE, "arguments": arguments, "call_key": key});
        self.start_raw(body.to_string()).await
    }

    async fn start_raw(&self, body: String) -> mpsc::Receiver<Frame> {
        let flags = crate::control_flags();
        let frame = Frame::build(FrameType::Request, flags, CHANNEL, 1, 7, body.into()).unwrap();
        let (writer, outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(frame, &writer, &self.f.planes)
            .await
            .unwrap();
        outgoing
    }

    async fn start(&self, key: &str) -> mpsc::Receiver<Frame> {
        let input = json!({"id": self.id().await, "text": BODY});
        self.start_with(input, key).await
    }

    /// The reply to a call that shows no card.
    async fn refused(&self) -> Value {
        let mut outgoing = self.start(REPLY_KEY).await;
        let reply = receive(&mut outgoing).await;
        assert_eq!(self.f.service.opens(), 0, "no card");
        reply
    }

    /// Start a reply and wait until the person sees its card.
    async fn shown(&self) -> Shown {
        self.shown_by(self.start(REPLY_KEY)).await
    }

    async fn shown_by(&self, start: impl Future<Output = mpsc::Receiver<Frame>>) -> Shown {
        let filed = Reply::Result(json!({"elicitation_id": "el_1"}));
        self.f.service.then(REQUEST, filed);
        let (called, waiting) = oneshot::channel();
        let (answer, reply) = oneshot::channel();
        let held = Reply::Controlled { called, reply };
        self.f.service.then(AWAIT, held);
        let outgoing = start.await;
        tokio::time::timeout(HANG_GUARD, waiting)
            .await
            .expect("the card must be shown")
            .unwrap();
        let mut calls = self.f.service.calls().into_iter().rev();
        let (_, card) = calls.find(|(method, _)| method == REQUEST).unwrap();
        Shown {
            card,
            answer,
            outgoing,
        }
    }

    /// Reply, approve, and return what the Fonso gets.
    async fn approved(&self) -> Value {
        self.shown().await.answer("approve").await
    }

    async fn journal(&self) -> Vec<Value> {
        let export = self.f.planes.activity_lines_for_test();
        for private in ["example.net", "example.com", "rivate", "Wera", "account"] {
            assert!(!export.contains(private), "{private} is in the journal");
        }
        activity_endings(&export, &["messages.reply"])
    }

    fn sent(&self) -> usize {
        let steps = self.fake.steps();
        steps.iter().filter(|step| **step == Send).count()
    }

    /// Nothing went out, and Mail wasn't even asked about its signatures.
    fn assert_nothing_made(&self) {
        let steps = self.fake.steps();
        assert!(steps.iter().all(|step| *step == Accounts), "{steps:?}");
    }

    async fn add_rule(&self, effect: Effect, recipients: RecipientScope) -> String {
        let add = Add {
            agent_id: AGENT,
            computer: &computer().unwrap(),
            accounts: &[ReviewedAccount {
                mail_account_id: "private-account-id".into(),
                addresses: vec!["From@EXAMPLE.net".into()],
            }],
            recipients: &recipients,
            effect,
        };
        let rules = &self.f.planes.management.abilities.email_rules;
        let added = rules.add(add, || true).await.unwrap();
        added[0].rule_id.clone()
    }
}

/// A Mail in which `hook` sees every step and can let it go wrong.
fn hooked(hook: impl Fn(Step) -> Option<Change> + std::marker::Send + Sync + 'static) -> Fake {
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(hook));
    fake
}

fn computer() -> Option<ComputerId> {
    ComputerId::from_connected_devices_self(MACHINE.into())
}

struct Shown {
    card: Value,
    answer: oneshot::Sender<Value>,
    outgoing: mpsc::Receiver<Frame>,
}

impl Shown {
    fn choose(self, choice: &str) -> mpsc::Receiver<Frame> {
        let answered = json!({
            "elicitation_id": "el_1", "state": "answered", "answered_choice_id": choice,
            "requester_ref": self.card["requester_ref"],
        });
        let _ = self.answer.send(answered);
        self.outgoing
    }

    async fn answer(self, choice: &str) -> Value {
        receive(&mut self.choose(choice)).await
    }
}

async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> Value {
    let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.ty, FrameType::Response);
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    serde_json::from_slice(&reply.body).unwrap()
}

/// All steps in Mail until the reply is complete, after the accounts were read.
fn built() -> Vec<Step> {
    let mut steps = vec![
        ListSignatures,
        DraftsBefore,
        MakeReply,
        SetSender,
        SetSubject,
    ];
    steps.extend(TEXT);
    steps.extend([
        ReadBack,
        ReReadAccounts,
        SaveBeforeSend,
        DraftsAfter,
        ReadDraftHead,
        ReadDraft,
    ]);
    steps
}

#[tokio::test]
async fn a_reply_reads_asks_reads_again_and_is_built_checked_and_sent_once() {
    let rig = Replies::new();
    let id = rig.id().await;
    let before = rig.mail.questions().len();
    let since = |rig: &Replies| rig.mail.questions().split_off(before);
    let input = json!({"id": id, "text": BODY});

    let shown = rig.shown().await;
    let mut questions = since(&rig);
    // The helper lists once more to find the id.
    questions.drain(..3);
    assert_eq!(questions, [Question::State, Question::Original]);
    assert_eq!(rig.fake.steps(), [Accounts]);
    let card = shown.card.clone();
    let text = format!("From: {OWN}\nTo: {WRITER}\nSubject: Re: Private question\n\n{BODY}");
    assert_eq!(
        card["transient_preview"],
        json!({"label": "Email", "complete": true, "text": text})
    );
    assert_eq!(card["title"], "Reply to this email?");
    assert_eq!(card["prompt"], "Send this reply with Apple Mail?");
    assert_eq!(
        card["options"],
        json!([
            {"id": "approve", "label": "Send the reply", "effect": "grant", "once": true},
            {"id": "deny", "label": "Don't send the reply", "effect": "decline"},
        ])
    );
    assert_eq!(card["default"], "deny");
    assert_eq!(card["on_expiry"], "deny");
    assert_eq!(card.get("facts"), None);
    let mut kept = card.clone();
    kept["transient_preview"]["text"].take();
    for private in ["example", "rivate", "Wera", "account"] {
        assert!(!kept.to_string().contains(private), "{private}: {kept}");
    }

    let reply = shown.answer("approve").await;
    assert_eq!(
        reply,
        json!({
            "ability": MAIL_ADDRESS, "version": "1.0.0", "action": "messages.reply",
            "result": {"status": "sent"},
        })
    );
    let mut steps = vec![Accounts];
    steps.extend(built());
    steps.extend([FinalReadBack, FinalSignature, Send]);
    assert_eq!(rig.fake.steps(), steps);
    assert_eq!(since(&rig).split_off(5), [Question::Original; 2]);
    assert_eq!(rig.fake.replied_to(), [7]);
    assert_eq!(rig.fake.sender().as_deref(), Some(OWN));
    assert_eq!(rig.fake.texts(), [BODY]);
    assert_eq!(rig.fake.signatures(), Vec::<String>::new());

    // The first answer again, and never a second email.
    let asked = rig.mail.questions().len();
    let mut again = rig.start_with(input, REPLY_KEY).await;
    assert_eq!(receive(&mut again).await, reply);
    assert_eq!(rig.sent(), 1);
    assert_eq!(rig.mail.questions().len(), asked);
    assert_eq!(rig.f.service.methods(), [REQUEST, AWAIT]);

    let journal = rig.journal().await;
    assert_eq!(journal.len(), 1, "{journal:?}");
    let entry = &journal[0];
    assert_eq!(entry["how"], "sent");
    assert_eq!(entry["what"], "messages.reply");
    assert_eq!(entry["do"], "end");
    assert!(!rig
        .f
        .planes
        .activity_lines_for_test()
        .contains(card["requester_ref"].as_str().unwrap()));
    assert_eq!(entry.get("card_notes"), None);
}

/// A rule for the recipient wouldn't cover the next reply, so the card doesn't
/// offer one, also when everything else that an email's card needs for it is
/// there.
#[tokio::test]
async fn the_card_of_a_reply_never_offers_to_save_a_rule() {
    let rig = Replies::with(Fake::sole_owner());
    rig.f.service.report_features(Some(CingulateFeatures {
        transient_preview_once: true,
        option_presence: true,
        ..Default::default()
    }));
    let mut shown = rig.shown().await;
    assert_eq!(
        shown.card["options"],
        json!([
            {"id": "approve", "label": "Send the reply", "effect": "grant", "once": true},
            {"id": "deny", "label": "Don't send the reply", "effect": "decline"},
        ])
    );
    let answered = json!({
        "elicitation_id": "el_1", "state": "answered", "answered_choice_id": "always_exact",
        "presence": "verified", "requester_ref": shown.card["requester_ref"],
    });
    let withdrawn = json!({"elicitation_id": "el_1", "state": "answered"});
    rig.f
        .service
        .then(wire::CONSENT_WITHDRAW, Reply::Result(withdrawn));
    shown.answer.send(answered).unwrap();
    let reply = receive(&mut shown.outgoing).await;
    assert_eq!(
        reply,
        json!({"outcome": "consent_unavailable", "retryable": true})
    );
    rig.assert_nothing_made();
    let rules = &rig.f.planes.management.abilities.email_rules;
    assert!(rules.list(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_card_says_what_the_person_should_know_about_the_email() {
    let forwarded = HEADERS.replace("dmarc=pass", "dmarc=fail");
    let listed = format!("List-Id: <news.example.com>\n{HEADERS}");
    type Change = Box<dyn Fn(&mut Message)>;
    let cases: [(Change, &str, &str); 5] = [
        (
            Box::new(move |mail| mail.headers = Some(forwarded.clone())),
            "not_proven",
            "Alfonso can't tell whether this email really comes from this address.",
        ),
        (
            Box::new(|mail| mail.server = None),
            "not_proven",
            "Alfonso can't tell whether this email really comes from this address.",
        ),
        (
            Box::new(move |mail| mail.headers = Some(listed.clone())),
            "automatic",
            "This looks like an automatic email. Maybe nobody reads the answer.",
        ),
        (
            Box::new(|mail| mail.replied_to = Some(true)),
            "answered",
            "This email was already answered.",
        ),
        (
            Box::new(|mail| mail.replied_to = None),
            "unchecked",
            "Alfonso couldn't check this email. It may be faked or already answered.",
        ),
    ];
    for (change, code, text) in cases {
        for quoted in [false, true] {
            let rig = Replies::new();
            rig.mail.change(&*change);
            rig.mail.set_quoted(quoted);
            let shown = rig.shown().await;
            let mut facts = vec![json!({"label": "Note", "value": text})];
            if quoted {
                facts.push(
                    json!({"label": "Original email", "value": "Mail adds it below the reply."}),
                );
            }
            assert_eq!(shown.card["facts"], json!(facts), "{code}");
            // It only informs the person, who still decides.
            assert_eq!(shown.answer("approve").await["result"]["status"], "sent");
            assert!(rig.journal().await[0].get("card_notes").is_none());
        }
    }
}

#[tokio::test]
async fn every_note_that_applies_is_one_note_fact_in_order() {
    const ANSWERED: &str = "This email was already answered.";
    const UNCHECKED: &str =
        "Alfonso couldn't check this email. It may be faked or already answered.";
    const NOT_PROVEN: &str =
        "Alfonso can't tell whether this email really comes from this address.";
    const AUTOMATIC: &str = "This looks like an automatic email. Maybe nobody reads the answer.";

    let failed = HEADERS.replace("dmarc=pass", "dmarc=fail");
    let failed_answered = failed.clone();
    let failed_auto = failed.clone();
    let failed_unknown = failed.clone();
    type Change = Box<dyn Fn(&mut Message)>;
    let cases: [(Change, &[&str], &[&str]); 5] = [
        (
            Box::new(move |mail| {
                mail.headers = Some(failed_answered.clone());
                mail.replied_to = Some(true);
            }),
            &["answered", "not_proven"],
            &[ANSWERED, NOT_PROVEN],
        ),
        (
            Box::new(move |mail| {
                mail.headers = Some(format!("List-Id: <news.example.com>\n{failed_auto}"));
            }),
            &["not_proven", "automatic"],
            &[NOT_PROVEN, AUTOMATIC],
        ),
        (
            Box::new(|mail| {
                mail.replied_to = Some(true);
                mail.headers = Some(format!("Precedence: bulk\n{HEADERS}"));
            }),
            &["answered", "automatic"],
            &[ANSWERED, AUTOMATIC],
        ),
        (
            // Whether it was answered can't be found out, so `not_proven` stays
            // out even though DMARC failed.
            Box::new(move |mail| {
                mail.headers = Some(format!("List-Id: <news.example.com>\n{failed_unknown}"));
                mail.replied_to = None;
            }),
            &["unchecked", "automatic"],
            &[UNCHECKED, AUTOMATIC],
        ),
        (
            Box::new(move |mail| {
                mail.headers = Some(format!("List-Id: <news.example.com>\n{failed}"));
                mail.replied_to = Some(true);
            }),
            &["answered", "not_proven", "automatic"],
            &[ANSWERED, NOT_PROVEN, AUTOMATIC],
        ),
    ];
    for (change, codes, sentences) in cases {
        for quoted in [false, true] {
            let rig = Replies::new();
            rig.mail.change(&*change);
            rig.mail.set_quoted(quoted);
            let shown = rig.shown().await;
            let mut facts = vec![json!({"label": "Note", "value": sentences.join(" ")})];
            if quoted {
                facts.push(
                    json!({"label": "Original email", "value": "Mail adds it below the reply."}),
                );
            }
            assert_eq!(shown.card["facts"], json!(facts), "{codes:?}");
            assert_eq!(shown.answer("approve").await["result"]["status"], "sent");
            assert!(
                rig.journal().await[0].get("card_notes").is_none(),
                "{codes:?}"
            );
        }
    }
}

#[tokio::test]
async fn an_answered_email_at_an_unknown_provider_shows_both_answered_and_not_proven() {
    const VALUE: &str = concat!(
        "This email was already answered. ",
        "Alfonso can't tell whether this email really comes from this address."
    );
    // Mail itself marks the email as answered.
    let rig = Replies::new();
    rig.mail.change(|mail| {
        mail.server = Some("imap.example.net".into());
        mail.replied_to = Some(true);
    });
    let shown = rig.shown().await;
    assert_eq!(
        shown.card["facts"],
        json!([{"label": "Note", "value": VALUE}])
    );
    assert_eq!(shown.answer("approve").await["result"]["status"], "sent");
    assert!(rig.journal().await[0].get("card_notes").is_none());

    // Or Mail doesn't mark it, and only Alfonso's own record of the first
    // answer knows. A second answer is still told both.
    let rig = Replies::new();
    rig.mail
        .change(|mail| mail.server = Some("imap.example.net".into()));
    let first = rig.shown().await;
    assert_eq!(
        first.card["facts"],
        json!([{"label": "Note", "value": "Alfonso can't tell whether this email really comes from this address."}])
    );
    assert_eq!(first.answer("approve").await["result"]["status"], "sent");

    let input = json!({"id": rig.id().await, "text": BODY});
    let second = rig
        .shown_by(rig.start_with(input, "another-reply-key"))
        .await;
    assert_eq!(
        second.card["facts"],
        json!([{"label": "Note", "value": VALUE}])
    );
    assert_eq!(second.answer("approve").await["result"]["status"], "sent");
    let journal = rig.journal().await;
    assert_eq!(journal.len(), 2);
    assert!(journal[1].get("card_notes").is_none());
}

#[tokio::test]
async fn a_saved_allow_still_shows_the_card_and_a_dont_allow_refuses_without_one() {
    let exact = || RecipientScope::parse("exact", Some(WRITER)).unwrap();
    for recipients in [exact(), RecipientScope::Anyone {}] {
        let rig = Replies::new();
        rig.add_rule(Effect::Allow, recipients).await;
        let declined = rig.shown().await.answer("deny").await;
        assert_eq!(declined, json!({"outcome": "declined"}));
        rig.assert_nothing_made();
    }
    let domain = RecipientScope::parse("domain", Some("example.com")).unwrap();
    // The sender of an email chooses the capital letters in its address.
    let other_case = RecipientScope::parse("exact", Some(&WRITER.to_uppercase())).unwrap();
    let tagged = RecipientScope::parse("exact", Some("writer+x@example.com")).unwrap();
    for recipients in [
        exact(),
        other_case,
        tagged,
        domain,
        RecipientScope::Anyone {},
    ] {
        let rig = Replies::new();
        rig.add_rule(Effect::Allow, exact()).await;
        rig.add_rule(Effect::Block, recipients).await;
        assert_eq!(rig.refused().await, json!({"outcome": "blocked_by_rule"}));
        rig.assert_nothing_made();
    }
}

#[tokio::test]
async fn a_message_that_the_person_has_open_is_never_touched() {
    let fake = Fake::default();
    fake.open_the_persons_message();
    let rig = Replies::with(fake);
    assert_eq!(rig.approved().await["result"]["status"], "sent");
    for (step, target) in rig.fake.events() {
        let own = step.names_the_message().then_some(1);
        assert_eq!(target, own, "{step:?}");
    }
}

#[tokio::test]
async fn an_automation_cannot_reply() {
    let rig = Replies::new();
    let id = rig.id().await;
    let flow = CHANNEL + 1;
    let capability = ABILITY_USE_CAPABILITY;
    rig.f
        .bind(flow, "reply-flow", true, Some(AGENT), true, capability);
    let asked = rig.mail.questions();
    let input = json!({"id": id, "text": BODY});
    let call = rig
        .f
        .call(flow, MAIL_ADDRESS, "messages.reply", input, Some(REPLY_KEY));
    let (_, reply) = call.await;
    assert_eq!(reply, json!({"outcome": "review_unavailable"}));
    assert_eq!(rig.mail.questions(), asked);
    assert_eq!(rig.fake.steps(), []);
    assert_eq!(rig.f.service.opens(), 0, "no card");
}

#[tokio::test]
async fn a_shared_allow_still_shows_the_card_and_a_shared_no_refuses_without_one() {
    use crate::fleet_permissions::tests::signed_mail::{one, sending, Phone};
    let rig = Replies::new();
    let phone = Phone::paired_with(
        rig.f.planes.management.agent_grants(),
        &rig.f.planes.management.abilities.email_rules,
    )
    .await;
    let from = "from@example.net";
    phone.allow(1, vec![sending(AGENT, from, "anyone")]).await;
    let declined = rig.shown().await.answer("deny").await;
    assert_eq!(declined, json!({"outcome": "declined"}));
    rig.assert_nothing_made();

    for to in ["exact:writer+x@example.com", "domain:example.com"] {
        let rig = Replies::new();
        let phone = Phone::paired_with(
            rig.f.planes.management.agent_grants(),
            &rig.f.planes.management.abilities.email_rules,
        )
        .await;
        phone
            .deliver(&phone.no(9, one(AGENT), Some(to)).sign())
            .await;
        assert_eq!(rig.refused().await, json!({"outcome": "blocked_by_rule"}));
        rig.assert_nothing_made();
    }
}
