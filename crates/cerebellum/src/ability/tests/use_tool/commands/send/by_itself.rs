//! Alfonso restarts Mail himself for an email that the person allowed, while
//! nobody is at the computer.

use super::{
    restart::{restart_needed, NO_MORE_EMAILS},
    review::{filed, requester_approve, scripted_file, start},
    *,
};
use crate::mail_restart::{
    self,
    tests::{Act, Desk, OnQuit, Seen},
    MailRestarts,
};

const FIRST: &str = "Alfonso restarted Apple Mail first, because Mail had reached its limit for emails made by programs.";
const RESTARTING: &str = "Alfonso is restarting Apple Mail, because Mail had reached its limit for emails made by programs. Nothing was sent. Try again in a minute.";
const NOT_REOPENED: &str = "Alfonso closed Apple Mail to restart it and couldn't open it again. Nothing was sent. Ask the person to open Apple Mail.";

/// A Mail at its limit that can be restarted.
pub(super) struct Office {
    pub(super) f: Fixture,
    pub(super) fake: Fake,
    pub(super) desk: Arc<Desk>,
}

impl Office {
    fn new(fake: Fake, change: impl FnOnce(&mut Seen)) -> Self {
        Self::watched(fake, change, |_| {})
    }

    /// `on_act` sees what happens to Mail right after it happened.
    fn watched(
        fake: Fake,
        change: impl FnOnce(&mut Seen),
        on_act: impl Fn(Act) + std::marker::Send + Sync + 'static,
    ) -> Self {
        Self::in_fixture(rig_for(&fake, true), fake, change, on_act)
    }

    pub(super) fn in_fixture(
        f: Fixture,
        fake: Fake,
        change: impl FnOnce(&mut Seen),
        on_act: impl Fn(Act) + std::marker::Send + Sync + 'static,
    ) -> Self {
        fake.blocks(&[48]);
        let mail = fake.clone();
        let desk = Desk::new(change).with(fake.text_lock(), move |act, _| {
            match act {
                Act::Ended => mail.close(),
                Act::Opened => mail.open_again(),
                _ => {}
            }
            on_act(act);
        });
        let desk = Arc::new(desk);
        let journal = mail_restart::journal(
            Arc::clone(&f.planes.browser),
            tokio::runtime::Handle::current(),
        );
        restarts(&f).connect(Arc::<Desk>::clone(&desk), journal);
        Self { f, fake, desk }
    }

    async fn allowed(fake: Fake, change: impl FnOnce(&mut Seen)) -> Self {
        let office = Self::new(fake, change);
        add(&office.f, Effect::Allow).await;
        office
    }

    /// What `mail_restart` wrote into the module's journal.
    async fn rows(&self) -> Vec<Value> {
        let export = self.f.planes.browser.journal_export_for_test().await;
        let rows = export.lines();
        rows.map(|line| serde_json::from_str::<Value>(line).unwrap()["detail"].take())
            .filter(|detail| detail["event"] == "mail_restart")
            .collect()
    }

    async fn until_over(&self) -> Vec<Value> {
        loop {
            let rows = self.rows().await;
            if !rows.is_empty() && restarts(&self.f).running().is_none() {
                return rows;
            }
            tokio::task::yield_now().await;
        }
    }

    fn made(&self) -> bool {
        self.fake.steps().contains(&Make)
    }
}

fn restarts(f: &Fixture) -> &Arc<MailRestarts> {
    &f.planes.management.email_rules.restarts
}

/// The steps of an email whose Mail was restarted: the accounts are read again
/// before anything is made.
fn after_restart() -> Vec<Step> {
    let mut steps = built();
    steps.insert(1, ReReadAccounts);
    steps.extend([SaveBeforeSend, FinalReadBack, FinalSignature, Send]);
    steps
}

fn assert_sent_after_restart(reply: &Value) {
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!(reply["message"], FIRST);
}

#[tokio::test]
async fn an_email_with_a_rule_restarts_mail_and_goes_out_once() {
    let office = Office::allowed(Fake::default(), |_| {}).await;
    let reply = send(&office.f, SEND).await;
    assert_sent_after_restart(&reply);
    assert_eq!(office.fake.steps(), after_restart());
    assert_eq!(office.fake.run(), 1);
    assert_eq!(send(&office.f, SEND).await, reply, "the same answer again");
    writes(&office.fake, 1);
    no_card_or_read(&office.f);
    assert_audit(&office.f, "sent", None).await;
    let rows = office.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["outcome"], "restarted");
    assert_eq!(rows[0]["away_ms"], 13_000);
    for private in ["example", "private", "account"] {
        assert!(!rows[0].to_string().contains(private), "{}", rows[0]);
    }
}

#[tokio::test]
async fn a_cards_yes_restarts_mail_and_sends_exactly_this_email_once() {
    let office = Office::new(Fake::default(), |_| {});
    let (waiting, approval) = scripted_file(&office.f);
    let (_writer, mut outgoing) = start(&office.f, SEND).await;
    entered(waiting).await;
    assert_eq!(office.desk.asked_to_quit(), 0, "not before the answer");
    let card = filed(&office.f);
    approval
        .send(requester_approve(&card, "local-desktop.json"))
        .unwrap();
    assert_sent_after_restart(&receive(&mut outgoing).await.1);
    assert_eq!(office.fake.steps(), after_restart());
    writes(&office.fake, 1);
    let rules = &office.f.planes.management.email_rules;
    assert_eq!(rules.open_review_count().await, 0);

    // The next email gets a card of its own.
    let (waiting, approval) = scripted_file(&office.f);
    let (writer, mut outgoing) = mpsc::channel(8);
    let next = raw(CHANNEL, 8, command("send", SEND, "", Some("next-key")));
    crate::handle_frame_for_test(next, &writer, &office.f.planes)
        .await
        .unwrap();
    entered(waiting).await;
    drop(approval);
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    assert_eq!(office.desk.asked_to_quit(), 1);
}

#[tokio::test]
async fn an_answer_that_is_no_leaves_mail_open() {
    let office = Office::new(Fake::default(), |_| {});
    let (waiting, approval) = scripted_file(&office.f);
    let (_writer, mut outgoing) = start(&office.f, SEND).await;
    entered(waiting).await;
    let mut no = requester_approve(&filed(&office.f), "local-desktop.json");
    no["answered_choice_id"] = json!("deny");
    approval.send(no).unwrap();
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "declined");
    assert_eq!(office.desk.asked_to_quit(), 0);
}

#[tokio::test]
async fn a_draft_never_restarts_mail() {
    let office = Office::allowed(Fake::default(), |_| {}).await;
    let draft = command("create_draft", SEND, "", Some("draft-key"));
    assert_eq!(wire_call(&office.f, draft).await.1, restart_needed());
    assert_eq!(office.desk.acts(), []);
    assert_eq!(office.fake.steps(), []);
}

#[tokio::test]
async fn while_somebody_is_there_the_refusal_comes_at_once_and_without_a_card() {
    let office = Office::new(Fake::default(), |seen| {
        seen.idle = Some(Duration::from_secs(299));
    });
    assert_eq!(send(&office.f, SEND).await, restart_needed());
    assert_eq!(office.f.service.opens(), 0);
    assert_eq!(office.fake.steps(), []);
    assert_eq!(office.desk.acts(), []);
}

/// The person comes back while the card is open, or answers it at this computer.
#[tokio::test]
async fn an_answer_at_the_computer_leaves_mail_open_and_is_used_up() {
    let office = Office::new(Fake::default(), |_| {});
    let (waiting, approval) = scripted_file(&office.f);
    let (_writer, mut outgoing) = start(&office.f, SEND).await;
    entered(waiting).await;
    office.desk.change(|seen| seen.idle = Some(Duration::ZERO));
    approval
        .send(requester_approve(&filed(&office.f), "local-desktop.json"))
        .unwrap();
    assert_eq!(receive(&mut outgoing).await.1, restart_needed());
    assert_eq!(office.desk.asked_to_quit(), 0);
    assert!(!office.made());
    let rules = &office.f.planes.management.email_rules;
    assert_eq!(rules.open_review_count().await, 0);
}

/// Everything the person can take back while Mail is closed.
#[tokio::test]
async fn a_permission_taken_back_during_the_restart_makes_nothing() {
    for (what, expected) in [
        ("permission", "withdrawn"),
        ("rule", "withdrawn"),
        ("block", "blocked_by_rule"),
    ] {
        let (quit, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let office = Office::watched(
            Fake::default(),
            |_| {},
            move |act| {
                if act == Act::Ended {
                    quit.send(()).unwrap();
                    gate.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
                }
            },
        );
        let f = &office.f;
        let rule = add(f, Effect::Allow).await;
        let (_writer, mut outgoing) = start(f, SEND).await;
        asked.recv().await.unwrap();
        match what {
            "permission" => {
                f.store().revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
            }
            "rule" => {
                let removed = crate::grant_revokes::mail_test_feed::deliver(&f.planes, &rule);
                assert_eq!(removed.await.unwrap()["outcome"], "revoked");
            }
            _ => {
                add(f, Effect::Block).await;
            }
        }
        go.send(()).unwrap();
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["outcome"], expected, "{what}: {reply}");
        assert!(!office.made(), "{what}");
        // Mail is back all the same.
        assert_eq!(office.until_over().await[0]["outcome"], "restarted");
        assert_eq!(office.desk.acts().last(), Some(&Act::Opened));
    }
}

#[tokio::test]
async fn a_permission_taken_back_before_the_restart_leaves_mail_open() {
    // The last look at the limit comes with the lock of the Mail commands.
    let mut fake = Fake::default();
    let f = rig_for(&fake, true);
    let store = Arc::clone(f.planes.management.ability_grants.as_ref().unwrap());
    let reads = AtomicUsize::new(0);
    fake.checks.read_grant = Some(Arc::new(move || {
        if reads.fetch_add(1, Ordering::SeqCst) == 0 {
            store.revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
        }
    }));
    let mut f = f;
    with_adapter(&mut f, fake.driver());
    let office = Office::in_fixture(f, fake, |_| {}, |_| {});
    add(&office.f, Effect::Allow).await;
    let reply = send(&office.f, SEND).await;
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    assert_eq!(office.desk.asked_to_quit(), 0);
}

#[tokio::test]
async fn the_new_mail_has_to_have_the_sender_and_to_be_below_its_limit() {
    let mut fake = Fake::default();
    let passes = AtomicUsize::new(0);
    fake.hook = Some(Arc::new(move |step| {
        let first = step == ReReadAccounts && passes.fetch_add(1, Ordering::SeqCst) == 0;
        first.then_some(Change::AliasMoved)
    }));
    let office = Office::allowed(fake, |_| {}).await;
    let reply = send(&office.f, SEND).await;
    assert_eq!(reply["outcome"], "sender_unresolved", "{reply}");
    assert!(!office.made());

    // Other programs fill the new Mail at once. One call restarts Mail once.
    let fake = Fake::default();
    let full = fake.clone();
    let office = Office::watched(
        fake,
        |_| {},
        move |act| {
            if act == Act::Opened {
                full.blocks(&[50]);
            }
        },
    );
    add(&office.f, Effect::Allow).await;
    assert_eq!(send(&office.f, SEND).await, restart_needed());
    assert_eq!(office.desk.asked_to_quit(), 1);
    assert!(!office.made());
}

/// Mail waits in its quit event until the test says so.
fn held_at_quit() -> (
    impl Fn(Act) + std::marker::Send + Sync + 'static,
    tokio::sync::mpsc::UnboundedReceiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (quit, asked) = tokio::sync::mpsc::unbounded_channel();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let hold = move |act| {
        if act == Act::AskedToQuit {
            quit.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
        }
    };
    (hold, asked, go)
}

async fn begin(f: &Fixture, channel: u16, action: &str, key: &str) -> mpsc::Receiver<Frame> {
    let (writer, outgoing) = mpsc::channel(8);
    let frame = raw(channel, 7, command(action, SEND, "", Some(key)));
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    outgoing
}

#[tokio::test]
async fn two_emails_and_a_draft_share_one_restart() {
    let (hold, mut asked, go) = held_at_quit();
    let office = Office::watched(Fake::default(), |_| {}, hold);
    add(&office.f, Effect::Allow).await;
    let mut first = begin(&office.f, CHANNEL, "send", "first").await;
    asked.recv().await.unwrap();
    let mut second = begin(&office.f, CHANNEL, "send", "second").await;
    let mut draft = begin(&office.f, CHANNEL, "create_draft", "draft").await;
    go.send(()).unwrap();
    assert_sent_after_restart(&receive(&mut first).await.1);
    let second = receive(&mut second).await.1;
    assert_eq!(second["result"]["status"], "sent", "{second}");
    let draft = receive(&mut draft).await.1;
    assert_eq!(draft["result"]["status"], "created", "{draft}");
    assert_eq!(office.desk.asked_to_quit(), 1);
    let sends = office.fake.steps();
    assert_eq!(sends.iter().filter(|step| **step == Send).count(), 2);
    assert_eq!(office.rows().await.len(), 1);
}

/// An automation waits about 25 s. The clock only moves while everything waits.
#[tokio::test(start_paused = true)]
async fn an_automation_gets_its_answer_in_time_and_mail_comes_back_after_it() {
    let (hold, _asked, go) = held_at_quit();
    let office = Office::watched(Fake::default(), |_| {}, hold);
    add(&office.f, Effect::Allow).await;
    office.f.bind(
        CHANNEL + 1,
        "commands-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    let started = Instant::now();
    let mut outgoing = begin(&office.f, CHANNEL + 1, "send", "flow-key").await;
    let restarting = json!({"outcome": "mail_restarting", "message": RESTARTING});
    assert_eq!(receive(&mut outgoing).await.1, restarting);
    let took = started.elapsed();
    let time = Duration::from_secs(10)..Duration::from_secs(20);
    assert!(time.contains(&took), "{took:?}");
    assert!(!office.made());

    // Another call that comes meanwhile hears the same.
    let mut later = begin(&office.f, CHANNEL + 1, "send", "later-key").await;
    assert_eq!(receive(&mut later).await.1, restarting);
    assert_eq!(office.fake.steps(), [Accounts]);

    go.send(()).unwrap();
    assert_eq!(office.until_over().await[0]["outcome"], "restarted");
    assert_eq!(office.desk.acts().last(), Some(&Act::Opened));
    let mut again = begin(&office.f, CHANNEL + 1, "send", "again-key").await;
    let reply = receive(&mut again).await.1;
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!(office.desk.asked_to_quit(), 1);
}

#[tokio::test]
async fn a_mail_that_did_not_quit_or_come_back_is_said_and_nothing_is_made() {
    let office = Office::allowed(Fake::default(), |seen| seen.on_quit = OnQuit::Refuses).await;
    assert_eq!(send(&office.f, SEND).await, restart_needed());
    assert_eq!(office.until_over().await[0]["outcome"], "not_quit");
    // The next email doesn't try it again.
    let mut next = begin(&office.f, CHANNEL, "send", "next").await;
    assert_eq!(receive(&mut next).await.1, restart_needed());
    assert_eq!(office.desk.asked_to_quit(), 1);

    let office = Office::allowed(Fake::default(), |seen| seen.opens_fail = 1).await;
    assert_eq!(
        send(&office.f, SEND).await,
        json!({"outcome": "mail_not_reopened", "message": NOT_REOPENED})
    );
    assert!(!office.made());
    assert_eq!(office.until_over().await[0]["outcome"], "reopened_late");
}

/// Mail is only at its limit again when the call has its turn to make the email.
#[tokio::test]
async fn a_limit_reached_behind_the_first_look_restarts_mail_as_well() {
    let office = Office::allowed(Fake::default(), |_| {}).await;
    office.fake.blocks(&[20, 48]);
    assert_sent_after_restart(&send(&office.f, SEND).await);
    assert_eq!(office.fake.steps(), after_restart());
}

/// The tool result shows these sentences as they are, not a general text for the
/// outcome.
#[test]
fn the_fonso_reads_the_decided_sentences() {
    use crate::tool_result::refusal_text;
    for (outcome, message) in [
        ("mail_restart_needed", NO_MORE_EMAILS),
        ("mail_restarting", RESTARTING),
        ("mail_not_reopened", NOT_REOPENED),
    ] {
        let reply = json!({"outcome": outcome, "message": message});
        let told = refusal_text::text(reply.as_object().unwrap());
        assert_eq!(told.as_deref(), Some(message));
    }
}
