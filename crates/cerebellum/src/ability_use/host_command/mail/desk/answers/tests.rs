//! The attended replies with the pretend Mail: what the check with the real
//! Mail relies on when it judges a case.

use cerebellum_ability::items::Address;
use cortexkit_test_support::ScratchDir;

use super::*;
use crate::{
    ability_use::host_command::mail::tests::{Change, Fake, Step, WRITER},
    mail_address::fake::{FakeMail, Message},
};

const OWN: &str = "From@example.net";
const TEXT: &str = "Thank you.\n\nTwo  spaces.";

struct Rig {
    mail: MailOfAddress,
    inbox: FakeMail,
    fake: Fake,
    replies: Replies,
    _home: ScratchDir,
}

impl Rig {
    fn new(fake: Fake) -> Self {
        let home = ScratchDir::new("mail-desk-answers");
        let now = i64::try_from(crate::wall_clock_ms() / 1_000).unwrap();
        let inbox = FakeMail::new(vec![original(7, now - 60), original(8, now - 30)]);
        let worker = MailWorker::start(inbox.clone()).unwrap();
        let mail = MailOfAddress::new(worker, OWN).unwrap();
        let rules = home.join("journal").join(email_rules::FILE);
        let notes = rules.with_file_name(crate::mail_replies::FILE);
        let rules = email_rules::Store::isolated_disk(rules);
        let mut replies = Replies::new(&mail, rules, notes).unwrap();
        let management = Arc::get_mut(&mut replies.planes.management).unwrap();
        management.abilities.set_mail_computer_fixture(
            email_rules::ComputerId::from_connected_devices_self("1".repeat(32)),
        );
        Self {
            mail,
            inbox,
            fake,
            replies,
            _home: home,
        }
    }

    /// The ids, the newest mail first.
    fn ids(&self) -> Vec<String> {
        let list = self.mail.read("messages.list", &json!({"limit": 50}));
        let items = list.unwrap().reply["items"].take();
        let ids = items.as_array().unwrap().iter();
        ids.map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    }

    fn answer(&self, id: &str, at_card: impl FnOnce(&Value) -> bool + Send + 'static) -> Answered {
        let run = self.fake.reply_driver();
        let answered =
            self.replies
                .answer_with(id, TEXT, Box::new(at_card), move |context, request| {
                    run(context, request)
                });
        answered.unwrap()
    }

    fn made(&self) -> bool {
        self.fake.steps().contains(&Step::MakeReply)
    }
}

fn original(number: u64, second: i64) -> Message {
    let mut mail = Message::new("inbox-account", number, second, OWN);
    mail.full.details.from = Some(Address {
        name: None,
        address: WRITER.into(),
    });
    mail.headers = Some(format!("From: {WRITER}\n"));
    mail
}

#[test]
fn two_replies_in_a_row_are_sent_as_approved_and_both_noted() {
    let rig = Rig::new(Fake::default());
    let ids = rig.ids();
    assert_eq!(rig.replies.noted(), Ok(0));
    for id in &ids {
        let answered = rig.answer(id, |_| true);
        let reply = json!({"result": {"status": "sent"}});
        assert_eq!(answered.reply, reply);
        let card = answered.card.unwrap();
        assert_eq!(card["title"], "Reply to this email?");
        let shown = card["transient_preview"]["text"].as_str().unwrap();
        assert!(shown.starts_with(&format!("From: {OWN}\nTo: {WRITER}\nSubject: Re: ")));
        assert!(shown.ends_with(&format!("\n\n{TEXT}")), "{shown}");
    }
    let numbers = ids
        .iter()
        .map(|id| crate::mail_address::desk::number(id).unwrap());
    assert_eq!(rig.fake.replied_to(), numbers.collect::<Vec<_>>());
    assert_eq!(rig.fake.texts(), [TEXT, TEXT]);
    assert_eq!(rig.replies.noted(), Ok(2));
}

#[test]
fn only_an_approved_card_sends() {
    let rig = Rig::new(Fake::default());
    let answered = rig.answer(&rig.ids()[0], |_| false);
    assert_eq!(answered.reply, json!({"outcome": "declined"}));
    assert!(answered.card.is_some());
    assert!(!rig.made());
    assert_eq!(rig.replies.noted(), Ok(0));
}

#[test]
fn a_mail_that_leaves_the_inbox_behind_the_card_is_not_answered() {
    let rig = Rig::new(Fake::default());
    // The first mail of the inbox is the older one.
    let id = rig.ids().pop().unwrap();
    let inbox = rig.inbox.clone();
    let answered = rig.answer(&id, move |_| {
        inbox.change(|mail| mail.inbox = false);
        true
    });
    assert_eq!(answered.reply["outcome"], "original_changed");
    assert_eq!(answered.reply.get("residual_message"), None);
    assert!(!rig.made());
    assert_eq!(rig.replies.noted(), Ok(0));
}

#[test]
fn a_reply_that_is_stopped_right_before_the_send_leaves_no_note() {
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(|step| {
        (step == Step::Send).then_some(Change::Identity)
    }));
    let rig = Rig::new(fake);
    let answered = rig.answer(&rig.ids()[0], |_| true);
    assert_eq!(answered.reply["outcome"], "mail_identity_refused");
    assert_eq!(answered.reply["residual_message"], true);
    assert!(rig.made());
    assert_eq!(rig.replies.noted(), Ok(0));
}
