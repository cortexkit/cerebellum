//! Alfonso restarts Mail himself for an email that the person allowed, while
//! nobody is at the computer.

use super::{
    restart::{restart_needed, NO_MORE_EMAILS},
    review::{filed, requester_approve, scripted_file, start},
    *,
};
use crate::mail_restart::{
    self,
    tests::{started_long_ago, wanted, Act, Desk, OnQuit, Seen},
    Ended, MailRestarts, Unmet,
};
use cerebellum_ability_service::for_tests::mail_commands::Automation;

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
        restarts(&f).connect(Arc::<Desk>::clone(&desk), f.planes.activity.clone());
        started_long_ago(restarts(&f));
        Self { f, fake, desk }
    }

    async fn allowed(fake: Fake, change: impl FnOnce(&mut Seen)) -> Self {
        let office = Self::new(fake, change);
        add(&office.f, Effect::Allow).await;
        office
    }

    /// What `mail_restart` noted in the module's activity log.
    async fn rows(&self) -> Vec<Value> {
        let export = self.f.planes.activity_lines_for_test();
        let rows = export.lines();
        rows.map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| row["what"] == "mail_restart")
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
    &f.planes.management.abilities.email_rules.restarts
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
    let rows = office.until_over().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["how"], "restarted");
    for private in ["example", "private", "account"] {
        assert!(!rows[0].to_string().contains(private), "{}", rows[0]);
    }
}

#[tokio::test]
async fn a_send_checks_automation_permission_again_after_restarting_mail_without_asking() {
    let (permission, _answer) = Automation::new(0);
    let mut fake = Fake::default();
    fake.automation = Some(Arc::clone(&permission));
    let office = Office::watched(fake, |_| {}, {
        let permission = Arc::clone(&permission);
        move |act| {
            if act == Act::Opened {
                permission.forget_answer();
            }
        }
    });
    add(&office.f, Effect::Allow).await;
    let reply = send(&office.f, SEND).await;
    assert_eq!(
        reply["outcome"], "automation_permission_required",
        "{reply}"
    );
    assert_eq!(office.fake.steps(), [Accounts]);
    assert_eq!(office.fake.run(), 1);
    assert_eq!(permission.asks.load(Ordering::SeqCst), 0);
    no_card_or_read(&office.f);
}

#[tokio::test]
async fn mail_command_c7_a_limit_at_the_last_question_vetoes_quit() {
    let mut fake = Fake::default();
    let mut f = rig_for(&fake, true);
    let store = f
        .planes
        .management
        .abilities
        .ability_grants
        .as_ref()
        .unwrap()
        .clone();
    let checks = AtomicUsize::new(0);
    fake.checks.read_grant = Some(Arc::new(move || {
        // The first check asks to join the restart. The next one answers
        // whether this call still wants Mail to quit.
        if checks.fetch_add(1, Ordering::SeqCst) == 1 {
            store
                .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
                .unwrap();
        }
    }));
    with_adapter(&mut f, fake.driver());
    let office = Office::in_fixture(f, fake, |_| {}, |_| {});
    add(&office.f, Effect::Allow).await;
    let reply = send(&office.f, SEND).await;
    assert_eq!(
        reply["outcome"],
        crate::ability_grants::GuardRefusal::MailLimited.code(),
        "{reply}"
    );
    assert_eq!(office.desk.asked_to_quit(), 0);
    assert!(!office.made());
}

#[tokio::test]
async fn mail_command_c7_a_limit_after_quit_cannot_stop_reopening() {
    let (hold, mut asked, go) = held_at_quit();
    let office = Office::watched(Fake::default(), |_| {}, hold);
    add(&office.f, Effect::Allow).await;
    let mut outgoing = begin(&office.f, CHANNEL, "send", "limited-on-quit").await;
    tokio::time::timeout(HANG_GUARD, asked.recv())
        .await
        .unwrap()
        .unwrap();
    office
        .f
        .store()
        .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
        .unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(
        reply["outcome"],
        crate::ability_grants::GuardRefusal::MailLimited.code(),
        "{reply}"
    );
    assert!(!office.made());
    go.send(()).unwrap();
    let rows = tokio::time::timeout(HANG_GUARD, office.until_over())
        .await
        .unwrap();
    assert_eq!(rows[0]["how"], "restarted");
    assert_eq!(office.desk.asked_to_quit(), 1);
    assert_eq!(office.desk.acts().last(), Some(&Act::Opened));
    assert!(!office.made());
}

#[tokio::test]
async fn mail_command_c7_one_limited_owner_does_not_veto_another_owners_restart() {
    let office = Office::allowed(Fake::default(), |_| {}).await;
    let f = &office.f;
    let release_quit_check = restarts(f).pause_restart_for_test();
    let mut limited = begin(f, CHANNEL, "send", "first-vote").await;
    tokio::time::timeout(HANG_GUARD, async {
        while restarts(f).waiting_to_vote_for_test() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // A second waiter models a permitted Send voting for the same restart.
    let permitted = tokio::spawn(wanted(restarts(f).restart(0)));
    f.store()
        .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
        .unwrap();
    let refused = receive(&mut limited).await.1;
    assert_eq!(
        refused["outcome"],
        crate::ability_grants::GuardRefusal::MailLimited.code(),
        "{refused}"
    );
    assert!(!office.made());
    release_quit_check.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(HANG_GUARD, permitted)
            .await
            .unwrap()
            .unwrap(),
        Ended::Restarted
    );
    assert_eq!(office.desk.asked_to_quit(), 1);
    assert!(!office.made());
}

#[tokio::test]
async fn a_copy_for_the_sender_is_told_beside_the_restart() {
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(|step| {
        matches!(step, ReadBack | FinalReadBack).then_some(Change::Added {
            cc: Some(&["From@example.net"]),
            bcc: Some(&[]),
        })
    }));
    let office = Office::allowed(fake, |_| {}).await;
    let reply = send(&office.f, SEND).await;
    assert_eq!(reply["result"]["copy_to_sender"], true, "{reply}");
    let copied = "Mail's settings add a copy for the sender, so one also went to From@example.net.";
    assert_eq!(reply["message"], format!("{copied} {FIRST}"));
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
    let rules = &office.f.planes.management.abilities.email_rules;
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
    let rules = &office.f.planes.management.abilities.email_rules;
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
                let removed =
                    crate::module_runtime::revokes::mail_test_feed::deliver(&f.planes, &rule);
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
        assert_eq!(office.until_over().await[0]["how"], "restarted");
        assert_eq!(office.desk.acts().last(), Some(&Act::Opened));
    }
}

#[tokio::test]
async fn a_permission_taken_back_before_the_restart_leaves_mail_open() {
    // The call is asked before it wants a restart, and again when nothing is left
    // to do but to ask Mail to quit. Then the permission is gone in the second
    // case, after Mail was asked for its windows twice.
    for (taken_back_at, looks) in [(0, 0), (1, 2)] {
        let mut fake = Fake::default();
        let mut f = rig_for(&fake, true);
        let store = Arc::clone(
            f.planes
                .management
                .abilities
                .ability_grants
                .as_ref()
                .unwrap(),
        );
        let reads = AtomicUsize::new(0);
        fake.checks.read_grant = Some(Arc::new(move || {
            if reads.fetch_add(1, Ordering::SeqCst) == taken_back_at {
                store.revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
            }
        }));
        with_adapter(&mut f, fake.driver());
        let office = Office::in_fixture(f, fake, |_| {}, |_| {});
        add(&office.f, Effect::Allow).await;
        let reply = send(&office.f, SEND).await;
        assert_eq!(reply["outcome"], "withdrawn", "{reply}");
        while restarts(&office.f).running().is_some() {
            tokio::task::yield_now().await;
        }
        // One look came before the call was told that Mail can be restarted.
        assert_eq!(office.desk.acts(), vec![Act::AskedContents; 1 + looks]);
        assert!(!office.made());
    }
}

/// Another device may have taken the rule back, and that isn't known yet.
#[tokio::test]
async fn a_rule_leaves_mail_open_while_revocations_are_applied() {
    let mut fake = Fake::default();
    let mut f = rig_for(&fake, true);
    let grants = Arc::clone(f.planes.management.agent_grants());
    fake.checks.read_grant = Some(Arc::new(move || grants.revoke_drain.begin()));
    with_adapter(&mut f, fake.driver());
    let office = Office::in_fixture(f, fake, |_| {}, |_| {});
    add(&office.f, Effect::Allow).await;
    let reply = send(&office.f, SEND).await;
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    assert_eq!(office.desk.asked_to_quit(), 0);
    assert!(!office.made());
}

/// Once the message has its text, the call holds no lock any more, but it still
/// saves, checks and sends the message in this Mail.
#[tokio::test]
async fn mail_stays_open_until_a_call_is_done_with_its_message() {
    for step in [ReadBack, SaveBeforeSend, Send] {
        let (fake, entering, release) = pause_at(step);
        let office = Office::allowed(fake, |_| {}).await;
        // This call may still make its email. Mail comes to its limit after it.
        office.fake.blocks(&[20]);
        let mut outgoing = begin(&office.f, CHANNEL, "send", "under-way").await;
        entered_step(&entering).await;
        assert!(office.fake.text_lock().try_lock().is_ok(), "{step:?}");
        let restarts = restarts(&office.f);
        assert_eq!(restarts.possible(), Err(Unmet::OthersUnderWay), "{step:?}");
        assert_eq!(restarts.restart(0).ended().await, Ended::NotAllowed);
        assert_eq!(office.desk.asked_to_quit(), 0, "{step:?}");
        release.send(()).unwrap();
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["result"]["status"], "sent", "{step:?}: {reply}");
        assert_eq!(restarts.possible(), Ok(()), "{step:?}");
    }
}

async fn entered_step(entering: &tokio::sync::Notify) {
    tokio::time::timeout(HANG_GUARD, entering.notified())
        .await
        .unwrap();
}

/// The restart comes after the answer, so the card has to end earlier by the
/// time of a restart.
#[tokio::test]
async fn a_card_at_the_limit_leaves_the_time_for_the_restart() {
    const CALL: Duration = Duration::from_secs(5 * 60);
    let without_restart = CALL - mail_restart::LONGEST;
    for (blocked, room) in [(48, true), (20, false)] {
        let mut fake = Fake::default();
        fake.time_for_a_call = Some(CALL);
        let office = Office::new(fake, |_| {});
        office.fake.blocks(&[blocked]);
        let (waiting, approval) = scripted_file(&office.f);
        let (_writer, mut outgoing) = start(&office.f, SEND).await;
        entered(waiting).await;
        let open_for = filed(&office.f)["expires_in_ms"].as_u64().unwrap();
        let open_for = Duration::from_millis(open_for);
        assert_eq!(open_for < without_restart, room, "{blocked}: {open_for:?}");
        drop(approval);
        receive(&mut outgoing).await;
    }
}

/// Two calls that begin before the restart and then find Mail closed.
#[tokio::test]
async fn a_mail_that_a_restart_closed_is_said_to_be_restarting() {
    for action in ["send", "create_draft"] {
        let (hold, asked, go) = held_at_quit();
        let asked = Mutex::new(asked);
        let another = Arc::new(std::sync::OnceLock::<Arc<MailRestarts>>::new());
        let restarted = Arc::clone(&another);
        let mut fake = Fake::default();
        fake.hook = Some(Arc::new(move |step| {
            assert_eq!(step, Accounts);
            let wait = restarted.get().unwrap().restart(0);
            tokio::spawn(wanted(wait));
            asked.lock().unwrap().blocking_recv().unwrap();
            Some(Change::NotRunning)
        }));
        let office = Office::watched(fake, |_| {}, hold);
        add(&office.f, Effect::Allow).await;
        assert!(another.set(Arc::clone(restarts(&office.f))).is_ok());
        // These calls can still make an email.
        office.fake.blocks(&[20]);
        let mut outgoing = begin(&office.f, CHANNEL, action, "meanwhile").await;
        assert_eq!(
            receive(&mut outgoing).await.1,
            json!({"outcome": "mail_restarting", "message": RESTARTING}),
            "{action}"
        );
        go.send(()).unwrap();
        assert_eq!(office.until_over().await[0]["how"], "restarted");
    }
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
    begin_at(f, channel, 7, action, key).await
}

async fn begin_at(
    f: &Fixture,
    channel: u16,
    corr: u64,
    action: &str,
    key: &str,
) -> mpsc::Receiver<Frame> {
    let (writer, outgoing) = mpsc::channel(8);
    let frame = raw(channel, corr, command(action, SEND, "", Some(key)));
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
    let mut second = begin_at(&office.f, CHANNEL, 8, "send", "second").await;
    let mut draft = begin_at(&office.f, CHANNEL, 9, "create_draft", "draft").await;
    go.send(()).unwrap();
    assert_sent_after_restart(&receive(&mut first).await.1);
    let second = receive(&mut second).await.1;
    assert_eq!(
        second["result"]["status"],
        "sent",
        "{second}; {:?}",
        office.fake.steps()
    );
    let draft = receive(&mut draft).await.1;
    assert_eq!(draft["result"]["status"], "created", "{draft}");
    assert_eq!(office.desk.asked_to_quit(), 1);
    let sends = office.fake.steps();
    assert_eq!(sends.iter().filter(|step| **step == Send).count(), 2);
    assert_eq!(office.until_over().await.len(), 1);
}

/// An automation waits about 25 s. The clock only moves while everything waits.
#[tokio::test(start_paused = true)]
async fn an_automation_gets_its_answer_in_time_and_mail_comes_back_after_it() {
    let (hold, mut asked, go) = held_at_quit();
    // The clock stands still while a thread of the runtime works.
    tokio::task::spawn_blocking(move || asked.blocking_recv());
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
    assert_eq!(office.until_over().await[0]["how"], "restarted");
    assert_eq!(office.desk.acts().last(), Some(&Act::Opened));
    let mut again = begin(&office.f, CHANNEL + 1, "send", "again-key").await;
    let reply = receive(&mut again).await.1;
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!(office.desk.asked_to_quit(), 1);
}

#[tokio::test]
async fn a_mail_that_did_not_quit_or_come_back_is_said_and_nothing_is_made() {
    let office = Office::allowed(Fake::default(), |seen| {
        seen.on_quit = OnQuit::Refuses(None);
        // Somebody comes back, so that the wait for Mail's end is over within the hour.
        seen.input_at = Some(Duration::from_secs(1));
    })
    .await;
    assert_eq!(send(&office.f, SEND).await, restart_needed());
    assert_eq!(office.until_over().await[0]["how"], "not_quit");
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
    assert_eq!(office.until_over().await[0]["how"], "reopened_late");
}

/// An email that Mail has just taken isn't in its outbox yet.
#[tokio::test]
async fn mail_is_left_open_for_fifteen_seconds_after_it_has_taken_an_email() {
    for (first, waits) in [
        (None, true),
        (Some(Change::Unconfirmed), true),
        (Some(Change::LostReply), true),
        // The time for an answer is over.
        (Some(Change::TimedOut), true),
        // These never reached Mail.
        (Some(Change::Permission), false),
        (Some(Change::NotRunning), false),
        (Some(Change::Build), false),
    ] {
        let mut fake = Fake::default();
        let sends = AtomicUsize::new(0);
        fake.hook = Some(Arc::new(move |step| {
            let is_first = step == Send && sends.fetch_add(1, Ordering::SeqCst) == 0;
            first.filter(|_| is_first)
        }));
        let office = Office::allowed(fake, |_| {}).await;
        office.fake.blocks(&[20]);
        let mut outgoing = begin(&office.f, CHANNEL, "send", "first").await;
        receive(&mut outgoing).await;
        assert_eq!(office.desk.asked_to_quit(), 0);

        office.fake.blocks(&[48]);
        let mut outgoing = begin(&office.f, CHANNEL, "send", "second").await;
        let reply = receive(&mut outgoing).await.1;
        assert_sent_after_restart(&reply);
        // The clock of the simulated computer began with the first email.
        assert_eq!(office.until_over().await[0]["how"], "restarted");
        let after = office.desk.quit_at().as_millis();
        let expected = if waits { 15_000..15_200 } else { 0..100 };
        assert!(expected.contains(&after), "{after} ms, {waits}");
    }
}

/// Seven seconds of an automation's time are over, and the rest isn't enough. So
/// for this call Mail can't be restarted now.
#[tokio::test(start_paused = true)]
async fn an_automation_with_too_little_time_does_not_wait_for_an_earlier_email() {
    let (looks, mut looked) = tokio::sync::mpsc::unbounded_channel();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let (gate, calls) = (Mutex::new(gate), AtomicUsize::new(0));
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(move |step| {
        // The first question of the second call.
        if step == Accounts && calls.fetch_add(1, Ordering::SeqCst) == 1 {
            looks.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
        }
        None
    }));
    let office = Office::allowed(fake, |_| {}).await;
    let flow = CHANNEL + 1;
    let capability = ABILITY_USE_CAPABILITY;
    let f = &office.f;
    f.bind(flow, "commands-flow", true, Some(AGENT), true, capability);
    office.fake.blocks(&[20]);
    assert_eq!(send(f, SEND).await["result"]["status"], "sent");
    office.fake.blocks(&[48]);
    let mut outgoing = begin(f, flow, "send", "flow-key").await;
    looked.recv().await.unwrap();
    tokio::time::advance(Duration::from_secs(7)).await;
    go.send(()).unwrap();
    assert_eq!(receive(&mut outgoing).await.1, restart_needed());
    assert_eq!(office.desk.asked_to_quit(), 0);
    assert!(restarts(f).running().is_none());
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
