//! What happens when the temporary signature can't be deleted at once, and when
//! Mail gives the message another one. The simulated Mail keeps a signature
//! whose deletion failed.

use super::{races::withdraw_mail_ability, *};
use crate::{
    email_rules::{Store, FILE as RULES},
    mail_leftovers::{Attempt, Leftovers, Remains, FILE},
};
use cortexkit_test_support::ScratchDir;
use std::{path::PathBuf, sync::atomic::AtomicBool};

const COMMANDS: [&str; 2] = ["create_draft", "send"];
/// The name of a signature that an earlier run of the module left.
const OLD: &str = "Alfonso temporary text 0f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516";
const NOTE: &str = r#"{"version":1}"#;

/// A module whose files are on disk, so that it can start again.
pub(super) struct Module {
    pub(super) f: Fixture,
    home: ScratchDir,
}

impl Module {
    async fn new(fake: &Fake) -> Self {
        let home = ScratchDir::new("mail-leftovers");
        let mut f = rig_for(fake, false);
        let rules = home.join("journal").join(RULES);
        let management = Arc::get_mut(&mut f.planes.management).unwrap();
        management.abilities.email_rules = Arc::new(Store::isolated_disk(rules));
        management
            .abilities
            .email_rules
            .leftovers
            .connect(fake.remover());
        add(&f, Effect::Allow).await;
        Self { f, home }
    }

    /// The next run of a module that ended while its text was in Mail.
    pub(super) async fn after_a_crash(fake: &Fake) -> Self {
        let ended = Self::new(fake).await;
        ended.crashed(fake);
        let mut f = rig_for(fake, false);
        let management = Arc::get_mut(&mut f.planes.management).unwrap();
        // The person's rules are on disk, too.
        management.abilities.email_rules =
            Arc::new(Store::isolated_disk(ended.journal().join(RULES)));
        management
            .abilities
            .email_rules
            .leftovers
            .connect(fake.remover());
        Self {
            f,
            home: ended.home,
        }
    }

    /// Leave what a crash leaves: the text in Mail and the note.
    fn crashed(&self, fake: &Fake) {
        fake.add_signature(OLD);
        std::fs::write(self.journal().join(FILE), NOTE).unwrap();
    }

    pub(super) fn leftovers(&self) -> &Arc<Leftovers> {
        &self.f.planes.management.abilities.email_rules.leftovers
    }

    /// What `ck health` says.
    fn health(&self) -> String {
        let planes = &self.f.planes;
        let crate::ModuleControlResponse::HealthCheck { status, detail, .. } =
            crate::control::health_report(&planes.health, &planes.routes, Some(planes))
        else {
            panic!("expected a health report");
        };
        let detail = detail.unwrap_or_default();
        if detail.contains("Mail's signatures") {
            assert_eq!(status, subc_protocol::session::HealthStatus::Degraded);
        }
        detail
    }

    /// Whether `ck health` says that a text may be left.
    pub(super) fn health_says_so(&self) -> bool {
        self.health().contains(
            "An email's text may be left in Mail's signatures as \"Alfonso temporary text\".",
        )
    }

    /// Whether it also says that the permission to remove it is missing.
    fn health_names_the_permission(&self) -> bool {
        self.health().contains(NOT_PERMITTED)
    }

    pub(super) fn journal(&self) -> PathBuf {
        self.home.join("journal")
    }

    pub(super) fn note(&self) -> Option<String> {
        std::fs::read_to_string(self.journal().join(FILE)).ok()
    }

    /// The leftovers of the next run of the module, which knows only the disk.
    fn start_again(&self, fake: &Fake) -> Arc<Leftovers> {
        let store = Store::isolated_disk(self.journal().join(RULES));
        store.leftovers.connect(fake.remover());
        Arc::clone(&store.leftovers)
    }

    pub(super) async fn call(&self, action: &str) -> Value {
        self.call_with_key(action, "leftovers").await
    }

    /// A call with the key of an earlier one only gets that one's reply again.
    async fn call_with_key(&self, action: &str, key: &str) -> Value {
        wire_call(&self.f, command(action, SEND, "", Some(key)))
            .await
            .1
    }

    /// Wait for a try that runs now. This takes milliseconds of the simulated
    /// time, so none of the later tries can be the one that did it. The note
    /// goes when Mail has named none for the second time. That takes twice as
    /// long when a call ends in between, because the tries begin again then.
    async fn cleaned_up_now(&self, fake: &Fake) {
        let started = Instant::now();
        while !fake.signatures().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(4), "no try ran");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        while self.note().is_some() {
            assert!(
                started.elapsed() < Duration::from_secs(11),
                "not asked again"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

/// Mail does `change` at `step` as long as `lasts` says so.
fn fake_while(
    step: Step,
    change: Change,
    lasts: impl Fn() -> bool + std::marker::Send + Sync + 'static,
) -> Fake {
    let mut fake = Fake::default();
    fake.hook = Some(Arc::new(move |actual| {
        (actual == step && lasts()).then_some(change)
    }));
    fake
}

fn first_only() -> impl Fn() -> bool + std::marker::Send + Sync {
    let asked = AtomicUsize::new(0);
    move || asked.fetch_add(1, Ordering::SeqCst) == 0
}

fn tail(name: &str) -> String {
    format!(
        "Its text may still be in Mail's list of signatures as “{name}”. Alfonso removes it as \
         soon as it can. Tell the person, who can also delete it in Mail's settings under \
         Signatures."
    )
}

const NOT_PERMITTED: &str = "An email's text may be left in Mail's signatures as \"Alfonso \
    temporary text\", and Alfonso isn't allowed to control Mail, so it can't remove it. Allow that \
    in System Settings → Privacy & Security → Automation, or delete the text in Mail's settings \
    under Signatures.";

/// What a reply says about the text of an earlier call.
const EARLIER: &str = "The text of an earlier email may still be in Mail's list of signatures, \
    under a name that begins with “Alfonso temporary text”. Alfonso removes it as soon as it can. \
    Tell the person, who can also delete it in Mail's settings under Signatures.";

/// The call did what was asked, and there is nothing else to say.
fn assert_done(reply: &Value, status: &str) {
    assert_eq!(reply["result"], json!({"status": status}), "{reply}");
    assert!(reply.get("message").is_none(), "{reply}");
}

fn count(fake: &Fake, step: Step) -> usize {
    fake.steps().iter().filter(|found| **found == step).count()
}

#[tokio::test(start_paused = true)]
async fn a_deletion_that_times_out_is_said_in_the_reply_and_made_up_for_later() {
    for (action, status, said) in [
        ("create_draft", "created", "The draft was created."),
        ("send", "sent", "The email was sent."),
    ] {
        let fake = fake_while(DeleteSignature, Change::TimedOut, first_only());
        fake.add_signature("Work");
        let module = Module::new(&fake).await;
        let reply = module.call(action).await;
        let ended = Instant::now();
        let [own, left] = &fake.signatures()[..] else {
            panic!("the failed deletion must leave one signature");
        };
        assert_eq!(own, "Work");
        let message = format!("{said} {}", tail(left));
        assert_eq!(reply["result"], json!({"status": status}));
        assert_eq!(reply["message"], message);
        // Nothing about the email, and not even the name.
        assert_eq!(module.note().as_deref(), Some(NOTE));
        let audited = audit(&module.f).await;
        assert!(!json!(audited).to_string().contains("temporary text"));

        tokio::time::sleep_until(ended + Duration::from_millis(4_900)).await;
        assert_eq!(fake.signatures().len(), 2);
        assert!(module.note().is_some());
        tokio::time::sleep_until(ended + Duration::from_millis(5_100)).await;
        assert_eq!(fake.signatures(), ["Work"]);
        assert!(module.note().is_some(), "Mail was only asked once");
        tokio::time::sleep_until(ended + Duration::from_millis(10_100)).await;
        assert_eq!(module.note(), None);
        assert!(!module.leftovers().watches());
        let events = fake.steps().len();
        tokio::time::sleep(Duration::from_secs(3_600)).await;
        assert_eq!(fake.steps().len(), events, "nothing is left to try");
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_and_an_uncertain_end_also_say_that_the_text_may_be_left() {
    for (step, change, action, before) in [
        (NameSignature, Change::OtherSignature, "send", NOT_SENT),
        (
            NameSignature,
            Change::OtherSignature,
            "create_draft",
            "The draft wasn't finished. An incomplete one may be in Drafts in Apple Mail.",
        ),
        (
            Send,
            Change::TimedOut,
            "send",
            "The email may have gone out from Apple Mail.",
        ),
        (
            Save,
            Change::TimedOut,
            "create_draft",
            "A draft may exist in Apple Mail.",
        ),
        // The worker ends without deleting anything.
        (SetSignature, Change::Panic, "send", NOT_SENT),
    ] {
        let mut fake = Fake::default();
        fake.hook = Some(Arc::new(move |actual| match actual {
            DeleteSignature => Some(Change::LostReply),
            _ => (actual == step).then_some(change),
        }));
        let module = Module::new(&fake).await;
        let reply = module.call(action).await;
        let [left] = &fake.signatures()[..] else {
            panic!("{action}, {step:?}: one signature must be left");
        };
        let message = format!("{before} {}", tail(left));
        assert_eq!(reply["message"], message, "{action}, {step:?}");
        assert!(module.note().is_some());
    }
}

/// Mail deleted it, but doesn't answer when asked for the names afterwards. So
/// the call can't know that it is gone.
#[tokio::test(start_paused = true)]
async fn only_what_mail_names_afterwards_says_that_the_text_is_gone() {
    let fake = fake_while(ListAgain, Change::TimedOut, first_only());
    let module = Module::new(&fake).await;
    let reply = module.call("send").await;
    assert_eq!(fake.signatures(), Vec::<String>::new());
    assert!(reply["message"]
        .as_str()
        .is_some_and(|said| said.starts_with("The email was sent. Its text may still")));
    assert!(module.note().is_some());
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(module.note(), None);

    let fake = Fake::default();
    let module = Module::new(&fake).await;
    let reply = module.call("send").await;
    assert_done(&reply, "sent");
    assert_eq!(module.note(), None);
}

/// Mail names no text of ours when the call asks, and makes the signature after
/// that. Without the note, nobody would look for it before the next email.
#[tokio::test(start_paused = true)]
async fn a_signature_that_mail_makes_after_the_call_has_asked_is_removed() {
    for action in COMMANDS {
        let fake = fake_while(MakeSignature, Change::MadeLate, first_only());
        fake.add_signature("Work");
        let module = Module::new(&fake).await;
        let reply = module.call(action).await;
        assert_eq!(reply["outcome"], "mail_failed", "{reply}");
        let [_, late] = &fake.signatures()[..] else {
            panic!("{action}: Mail made it late");
        };
        let said = reply["message"].as_str().unwrap();
        assert!(said.ends_with(&tail(late)), "{said}");
        assert_eq!(module.note().as_deref(), Some(NOTE), "{action}");
        // The first try comes after 5 s, and the second question 5 s later.
        tokio::time::sleep(Duration::from_millis(10_500)).await;
        assert_eq!(fake.signatures(), ["Work"]);
        assert_eq!(module.note(), None);
        assert!(!module.leftovers().watches());

        // One that Mail never makes: the note goes when Mail has named none twice.
        let fake = fake_while(MakeSignature, Change::ObjectGone, first_only());
        let module = Module::new(&fake).await;
        module.call(action).await;
        assert!(module.note().is_some(), "{action}");
        tokio::time::sleep(Duration::from_millis(5_500)).await;
        assert!(module.note().is_some(), "Mail was only asked once");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(module.note(), None);
    }
}

const LATE: &str = "Alfonso temporary text 1f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516";

/// A call whose signature Mail hasn't made yet when it names none.
fn late_call(leftovers: &Arc<Leftovers>, name: &str) {
    let running = leftovers.expect().unwrap();
    leftovers.making(name);
    leftovers.may_come_late(name);
    drop(running);
    leftovers.named_in_call(&[]);
}

/// The question waits for its turn while a call has Mail make another signature.
#[test]
fn a_none_from_before_a_call_that_the_question_waited_for_is_not_the_first_of_two() {
    let fake = Fake::default();
    let leftovers = Arc::new(Leftovers::default());
    let ask = fake.remover();
    late_call(&leftovers, OLD);
    let Attempt::NamedNone(first) = ask(&leftovers, None) else {
        panic!("Mail names none for the first time");
    };
    let (other, users) = (fake.other_call(), fake.lock_users());
    let asked = std::thread::scope(|scope| {
        let asking = scope.spawn(|| ask(&leftovers, Some(first)));
        let started = std::time::Instant::now();
        // It has its copy of Mail and of the lock.
        while fake.lock_users() < users + 2 {
            assert!(started.elapsed() < HANG_GUARD, "the question must wait");
            std::thread::sleep(Duration::from_millis(1));
        }
        late_call(&leftovers, LATE);
        drop(other);
        asking.join().unwrap()
    });
    assert!(matches!(asked, Attempt::NamedNone(_)), "{asked:?}");
    assert!(leftovers.may_exist(), "nobody would look for the text");
}

/// Mail makes the late signature after its first answer, and is opened again before
/// the second question. It then names none because it hasn't loaded its list.
#[tokio::test(start_paused = true)]
async fn a_none_from_another_run_of_mail_is_not_the_second_one() {
    let mut fake = Fake::default();
    let lists = AtomicUsize::new(0);
    fake.hook = Some(Arc::new(move |step| {
        let second = step == ListSignatures && lists.fetch_add(1, Ordering::SeqCst) == 1;
        second.then_some(Change::NotLoaded)
    }));
    let leftovers = Arc::new(Leftovers::default());
    let (mail, ask, asked) = (fake.clone(), fake.remover(), AtomicUsize::new(0));
    leftovers.connect(Arc::new(move |leftovers, named_none| {
        if asked.fetch_add(1, Ordering::SeqCst) == 1 {
            mail.add_signature(OLD);
            mail.close();
            mail.open_again();
        }
        ask(leftovers, named_none)
    }));
    late_call(&leftovers, OLD);
    leftovers.call_ended(Some(OLD));
    tokio::time::sleep(Duration::from_millis(10_500)).await;
    assert_eq!(count(&fake, ListSignatures), 2);
    assert!(leftovers.may_exist(), "nobody would look for the text");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(fake.signatures(), Vec::<String>::new());
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!leftovers.may_exist());
}

/// The watch has asked Mail once. Its second question waits for another call,
/// whose signature Mail makes late as well. The first "none" says nothing about
/// that signature.
#[tokio::test(start_paused = true)]
async fn a_late_signature_between_the_two_questions_of_the_watch_is_removed() {
    let fake = Fake::default();
    let leftovers = Arc::new(Leftovers::default());
    let (this, ask) = (Arc::downgrade(&leftovers), fake.remover());
    let asked = Arc::new(AtomicUsize::new(0));
    let questions = Arc::clone(&asked);
    leftovers.connect(Arc::new(move |leftovers, named_none| {
        if questions.fetch_add(1, Ordering::SeqCst) == 1 {
            late_call(&this.upgrade().unwrap(), LATE);
        }
        ask(leftovers, named_none)
    }));
    late_call(&leftovers, OLD);
    assert_eq!(leftovers.call_ended(Some(OLD)), Some(Remains::Own));
    assert!(leftovers.may_exist() && leftovers.watches());

    tokio::time::sleep(Duration::from_millis(10_500)).await;
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert!(leftovers.may_exist(), "nobody would look for the text");
    fake.add_signature(LATE);
    // The third question finds it. The next two, after 30 s, name none.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(fake.signatures(), Vec::<String>::new());
    assert!(leftovers.may_exist());
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!leftovers.may_exist() && !leftovers.watches());
    assert_eq!(asked.load(Ordering::SeqCst), 5);
}

#[tokio::test(start_paused = true)]
async fn the_tries_after_a_call_go_on_until_the_text_is_gone() {
    for (case, fails) in [
        ("Mail doesn't delete it", [DeleteSignature].as_slice()),
        (
            "Mail has quit",
            &[ListSignatures, DeleteSignature, ListAgain],
        ),
    ] {
        let tries = Arc::new(Mutex::new(Vec::new()));
        let mut fake = Fake::default();
        let seen = Arc::clone(&tries);
        let failing = Arc::new(AtomicBool::new(true));
        let still = Arc::clone(&failing);
        fake.hook = Some(Arc::new(move |step| {
            if step == ListSignatures {
                let mut seen = seen.lock().unwrap();
                seen.push(Instant::now());
                // Without an answer to this one, the call makes nothing.
                if seen.len() == 1 {
                    return None;
                }
            }
            (still.load(Ordering::SeqCst) && fails.contains(&step)).then_some(Change::NotRunning)
        }));
        let module = Module::new(&fake).await;
        let started = Instant::now();
        module.call("send").await;
        assert!(started.elapsed() < Duration::from_secs(1));
        tokio::time::sleep(Duration::from_secs(10 * 60 + 30)).await;
        // The first question is the call's own.
        let after: Vec<_> = tries.lock().unwrap()[1..]
            .iter()
            .map(|at| (*at - started).as_secs())
            .collect();
        assert_eq!(after, [5, 30, 120, 240, 360, 480, 600], "{case}");
        tokio::time::sleep(Duration::from_secs(24 * 3_600)).await;
        assert!(module.note().is_some(), "{case}");
        assert_eq!(fake.signatures().len(), 1, "{case}");
        failing.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(2 * 60 + 10)).await;
        assert_eq!(fake.signatures(), Vec::<String>::new(), "{case}");
        assert_eq!(module.note(), None, "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn when_macos_allows_control_of_mail_again_the_text_goes_without_a_restart() {
    let refused = Arc::new(AtomicBool::new(true));
    let still = Arc::clone(&refused);
    let mut fake = Fake::default();
    let calls = first_only();
    fake.hook = Some(Arc::new(move |step| match step {
        // The call itself may still control Mail.
        ListSignatures if !calls() && still.load(Ordering::SeqCst) => Some(Change::Permission),
        DeleteSignature if still.load(Ordering::SeqCst) => Some(Change::LostReply),
        _ => None,
    }));
    let module = Module::new(&fake).await;
    module.call("send").await;
    // Between two tries, so that only the withdrawal can be the reason for one.
    tokio::time::sleep(Duration::from_secs(24 * 3_600 + 60)).await;
    let asked = count(&fake, ListSignatures);
    withdraw_mail_ability(&module.f, AGENT, 60).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        count(&fake, ListSignatures),
        asked + 1,
        "a withdrawal tries"
    );
    assert_eq!(fake.signatures().len(), 1);
    assert!(module.note().is_some());
    assert!(module.health_names_the_permission());

    // A closed Mail wasn't asked, so nothing new is known about the permission.
    fake.closed.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(2 * 60 + 10)).await;
    assert!(module.health_names_the_permission());
    fake.closed.store(false, Ordering::SeqCst);

    refused.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(2 * 60 + 10)).await;
    assert_eq!(fake.signatures(), Vec::<String>::new());
    assert_eq!(module.note(), None);
    assert!(!module.health().contains("signatures"));
}

/// `ck doctor` removes the note after the person has said that no text is left.
/// Nobody tells the running module.
#[tokio::test(start_paused = true)]
async fn when_the_note_is_removed_the_warning_ends_within_one_round_without_the_permission() {
    let fake = fake_while(ListSignatures, Change::Permission, || true);
    let module = Module::after_a_crash(&fake).await;
    module.leftovers().try_now();
    tokio::time::sleep(Duration::from_secs(30 * 24 * 3_600)).await;
    assert!(module.health_names_the_permission());
    assert!(module.leftovers().watches());

    let asked = fake.steps().len();
    std::fs::remove_file(module.journal().join(FILE)).unwrap();
    tokio::time::sleep(Duration::from_secs(2 * 60 + 1)).await;
    assert!(!module.health().contains("signatures"));
    assert!(!module.leftovers().watches());
    assert_eq!(fake.steps().len(), asked, "Mail isn't asked for this");
    assert_eq!(module.note(), None);
}

#[tokio::test(start_paused = true)]
async fn the_next_start_removes_what_a_process_left_that_ended_in_between() {
    let ends = first_only();
    let fake = fake_while(ReadSignature, Change::Panic, ends);
    let module = Module::new(&fake).await;
    module.call("send").await;
    assert_eq!(fake.signatures().len(), 1);
    assert_eq!(module.note().as_deref(), Some(NOTE));
    // Nothing is known but the note.
    module.start_again(&fake).try_now();
    module.cleaned_up_now(&fake).await;

    // Without a note, a start asks Mail nothing.
    let events = fake.steps().len();
    module.start_again(&fake).try_now();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(fake.steps().len(), events);
}

#[tokio::test(start_paused = true)]
async fn a_note_that_cant_be_read_counts_as_one() {
    let fake = Fake::default();
    fake.add_signature(OLD);
    let module = Module::new(&fake).await;
    for unreadable in ["", "{", r#"{"version":99}"#] {
        let note = module.journal().join(FILE);
        std::fs::write(&note, unreadable).unwrap();
        module.start_again(&fake).try_now();
        module.cleaned_up_now(&fake).await;
        fake.add_signature(OLD);
    }
}

/// The try waits inside Mail while the reply to the withdrawal comes.
#[tokio::test]
async fn a_withdrawal_removes_the_text_and_is_answered_before_that() {
    for way in ["settings", "permissions", "feed"] {
        let mut fake = Fake::default();
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release, wait) = std::sync::mpsc::channel();
        let entering = Arc::clone(&entered);
        let wait = Mutex::new(wait);
        let (delete, lists) = (first_only(), AtomicUsize::new(0));
        fake.hook = Some(Arc::new(move |step| {
            // The first question is the call's own.
            if step == ListSignatures && lists.fetch_add(1, Ordering::SeqCst) == 1 {
                entering.notify_one();
                wait.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
            }
            (step == DeleteSignature && delete()).then_some(Change::LostReply)
        }));
        let module = Module::new(&fake).await;
        let f = &module.f;
        assert!(module.call("send").await["message"].is_string());
        let rule = f
            .planes
            .management
            .abilities
            .email_rules
            .list(Some(AGENT))
            .await
            .unwrap()
            .remove(0)
            .rule_id;
        match way {
            "settings" => {
                let reply = withdraw_mail_ability(f, AGENT, 60).await;
                assert_eq!(reply, json!({"result": {"state": "none"}}));
            }
            "permissions" => {
                crate::permissions::revoke_without_device_check(&f.planes, &rule, None)
                    .await
                    .unwrap();
            }
            _ => {
                let confirmed =
                    crate::module_runtime::revokes::mail_test_feed::revoke(&f.planes, &rule);
                assert_eq!(confirmed.await["outcome"], "revoked");
            }
        }
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        assert!(module.note().is_some(), "{way}");
        assert_eq!(fake.signatures().len(), 1, "{way}");
        // The time until Mail is asked again is simulated.
        tokio::time::pause();
        release.send(()).unwrap();
        module.cleaned_up_now(&fake).await;
        tokio::time::resume();
    }
}

#[tokio::test(start_paused = true)]
async fn without_the_note_on_disk_nothing_is_made_in_mail() {
    use crate::private_content::directory_faults;

    for action in COMMANDS {
        let fake = Fake::default();
        let module = Module::new(&fake).await;
        let journal = module.journal();
        directory_faults::fail(&journal, std::io::ErrorKind::StorageFull);
        let reply = module.call(action).await;
        directory_faults::clear(&journal);
        assert_eq!(
            reply,
            json!({
                "outcome": "mail_failed",
                "message": "No draft was created and no email was sent in Apple Mail, because \
                    Alfonso couldn't save a file that it needs first. Try again. If that fails \
                    too, tell the person that the disk may be full.",
            })
        );
        assert_eq!(fake.steps(), [Accounts]);
        evidence(&fake, false, false);
    }
}

#[tokio::test(start_paused = true)]
async fn the_note_is_on_disk_before_mail_is_asked_to_make_anything() {
    let mut fake = Fake::default();
    let note: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let (path, seen) = (Arc::clone(&note), Arc::new(Mutex::new(Vec::new())));
    let record = Arc::clone(&seen);
    fake.hook = Some(Arc::new(move |step| {
        let path = path.lock().unwrap();
        let there = path.as_ref().is_some_and(|path| path.exists());
        record.lock().unwrap().push((step, there));
        None
    }));
    let module = Module::new(&fake).await;
    *note.lock().unwrap() = Some(module.journal().join(FILE));
    module.call("send").await;
    let seen = seen.lock().unwrap();
    let without: Vec<_> = seen
        .iter()
        .filter(|(_, there)| !there)
        .map(|(step, _)| *step)
        .collect();
    // It goes once Mail has named no temporary signature any more.
    let after = [
        ReadBack,
        ReReadAccounts,
        SaveBeforeSend,
        FinalReadBack,
        FinalSignature,
        Send,
    ];
    assert_eq!(without, [&[Accounts][..], &after].concat());
}

#[tokio::test(start_paused = true)]
async fn a_try_never_deletes_a_signature_of_the_person() {
    let own = [
        "Work".to_owned(),
        "Alfonso temporary text".to_owned(),
        "Alfonso temporary text notes".to_owned(),
        format!("{OLD} 2"),
        format!("My {OLD}"),
        OLD.replace("Alfonso", "alfonso"),
        OLD.replace('-', ""),
        OLD.replace("0f1e", "0g1e"),
    ];
    let fake = fake_while(DeleteSignature, Change::LostReply, first_only());
    for name in &own {
        fake.add_signature(name);
    }
    let module = Module::new(&fake).await;
    module.call("send").await;
    assert_eq!(fake.signatures().len(), own.len() + 1);
    let events = fake.steps().len();
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(fake.signatures(), own);
    assert_eq!(module.note(), None);
    // And it asks Mail for nothing else.
    let tried = [ListSignatures, DeleteSignature, ListAgain, ListSignatures];
    assert_eq!(fake.steps()[events..], tried);
}

#[tokio::test(start_paused = true)]
async fn another_signature_after_the_deletion_is_neither_sent_nor_saved() {
    for action in COMMANDS {
        for (change, outcome) in [
            (Change::OtherSignature, "content_mismatch"),
            (Change::LostReply, "mail_failed"),
            (Change::Spend(Duration::MAX), "expired"),
        ] {
            let fake = fake_at(FinalSignature, change);
            let module = Module::new(&fake).await;
            let reply = module.call(action).await;
            assert_eq!(reply["outcome"], outcome, "{action}: {reply}");
            assert_eq!(reply["residual_message"], true);
            if outcome == "content_mismatch" {
                assert_eq!(reply["cause"], "content");
            }
            assert!(fake.steps().ends_with(&[FinalReadBack, FinalSignature]));
            evidence(&fake, true, false);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn no_signature_or_still_the_deleted_one_is_what_was_approved() {
    for action in COMMANDS {
        // Without a change, the simulated Mail goes on naming the deleted one.
        for change in [None, Some(Change::NoSignature)] {
            let mut fake = Fake::default();
            fake.hook = Some(Arc::new(move |step| {
                change.filter(|_| step == FinalSignature)
            }));
            let module = Module::new(&fake).await;
            let reply = module.call(action).await;
            let status = if action == "send" { "sent" } else { "created" };
            assert_done(&reply, status);
        }
    }
}

/// If the end of one call removed the note, a second call that has written it
/// but not made its signature yet would go on without one.
#[tokio::test(start_paused = true)]
async fn the_note_stays_while_another_call_may_still_make_a_signature() {
    let fake = Fake::default();
    let module = Module::new(&fake).await;
    let leftovers = &module.f.planes.management.abilities.email_rules.leftovers;
    let other = leftovers.expect().unwrap();
    let reply = module.call("send").await;
    assert_done(&reply, "sent");
    assert_eq!(module.note().as_deref(), Some(NOTE));
    drop(other);
    leftovers.try_now();
    module.cleaned_up_now(&fake).await;
}

/// A module that starts at login finds no Mail yet.
#[tokio::test(start_paused = true)]
async fn a_text_left_by_a_crash_goes_when_the_person_opens_mail_later() {
    let fake = Fake::default();
    fake.closed.store(true, Ordering::SeqCst);
    let module = Module::after_a_crash(&fake).await;
    module.leftovers().try_now();
    tokio::time::sleep(Duration::from_secs(3_600)).await;
    assert_eq!(fake.steps(), [], "a closed Mail gets nothing");
    // One look every two minutes, and three more at the start.
    assert!((30..=33).contains(&fake.looks()), "{}", fake.looks());
    assert!(module.note().is_some());
    assert!(module.health_says_so());

    fake.closed.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(2 * 60)).await;
    assert_eq!(fake.signatures(), Vec::<String>::new());
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(module.note(), None);
    assert!(!module.health_says_so());
    let asked = [ListSignatures, DeleteSignature, ListAgain, ListSignatures];
    assert_eq!(fake.steps(), asked);
    assert!(!module.leftovers().watches());
}

#[tokio::test(start_paused = true)]
async fn a_text_goes_when_mail_quits_in_a_call_and_comes_back_after_an_hour() {
    let mut fake = Fake::default();
    let (closed, first) = (Arc::clone(&fake.closed), first_only());
    fake.hook = Some(Arc::new(move |step| {
        (step == DeleteSignature && first()).then(|| {
            closed.store(true, Ordering::SeqCst);
            Change::NotRunning
        })
    }));
    let module = Module::new(&fake).await;
    assert!(!module.health_says_so());
    let reply = module.call("send").await;
    let left = fake.signatures().remove(0);
    let message = format!("{NOT_SENT} {}", tail(&left));
    assert_eq!(reply["message"], message);
    assert!(module.health_says_so());

    let events = fake.steps().len();
    tokio::time::sleep(Duration::from_secs(3_600)).await;
    assert_eq!(fake.steps().len(), events);
    assert_eq!(fake.signatures(), [left]);
    fake.closed.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(2 * 60 + 10)).await;
    assert_eq!(fake.signatures(), Vec::<String>::new());
    assert_eq!(module.note(), None);
    assert!(!module.health_says_so());
}

#[tokio::test(start_paused = true)]
async fn a_mail_that_names_none_before_it_has_loaded_its_signatures_is_asked_again() {
    let fake = fake_while(ListSignatures, Change::NotLoaded, first_only());
    let module = Module::after_a_crash(&fake).await;
    module.leftovers().try_now();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(fake.steps(), [ListSignatures]);
    assert!(module.note().is_some());
    assert_eq!(fake.signatures(), [OLD]);
    module.cleaned_up_now(&fake).await;
    let second = [ListSignatures, DeleteSignature, ListAgain];
    let asked = [&[ListSignatures][..], &second, &[ListSignatures]].concat();
    assert_eq!(fake.steps(), asked);
}

#[tokio::test(start_paused = true)]
async fn without_a_note_there_is_no_timer() {
    let fake = Fake::default();
    let module = Module::new(&fake).await;
    module.leftovers().try_now();
    assert!(!module.leftovers().watches());
    assert_done(&module.call("send").await, "sent");
    assert_eq!(module.note(), None);
    assert!(!module.leftovers().watches());
    assert!(!module.health_says_so());
    let events = fake.steps().len();
    fake.closed.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(24 * 3_600)).await;
    assert_eq!((fake.steps().len(), fake.looks()), (events, 0));

    // With a note there is one, also after a call that removes the text: Mail
    // has named none only once then.
    module.crashed(&fake);
    module.leftovers().try_now();
    assert!(module.leftovers().watches());
    fake.closed.store(false, Ordering::SeqCst);
    assert_done(&module.call_with_key("send", "second").await, "sent");
    assert_eq!(fake.signatures(), Vec::<String>::new());
    assert!(module.note().is_some());
    assert!(module.leftovers().watches());
    tokio::time::sleep(Duration::from_millis(10_100)).await;
    assert_eq!(module.note(), None);
    assert!(!module.leftovers().watches());
}

/// The call has its text in Mail when the person withdraws the permission.
/// Meanwhile an older text comes back, as from another device of the person.
#[tokio::test(start_paused = true)]
async fn a_try_waits_for_a_running_call_and_removes_an_older_text_after_it() {
    let (fake, entered, release) = pause_at(ReadSignature);
    let module = Module::after_a_crash(&fake).await;
    let withdrawal = async {
        entered.notified().await;
        fake.add_signature(OLD);
        let (events, users) = (fake.steps().len(), fake.lock_users());
        let reply = withdraw_mail_ability(&module.f, AGENT, 60).await;
        assert_eq!(reply, json!({"result": {"state": "none"}}));
        // The try is there: it has its copy of Mail and of the lock.
        // Time stands still here, so count the turns instead of waiting for ever.
        for _ in 0..100_000 {
            if fake.lock_users() >= users + 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(fake.lock_users() >= users + 2, "no try waits for the lock");
        assert_eq!(fake.steps().len(), events, "the try waits");
        assert_eq!(fake.signatures().len(), 2);
        release.send(()).unwrap();
    };
    let (reply, ()) = tokio::join!(module.call("send"), withdrawal);
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    module.cleaned_up_now(&fake).await;
    assert!(!module.leftovers().watches());
    let steps = fake.steps();
    let call = steps
        .iter()
        .position(|step| *step == ReadSignature)
        .unwrap();
    assert_eq!(
        steps[call..][..3],
        [ReadSignature, DeleteSignature, ListAgain]
    );
}

#[tokio::test(start_paused = true)]
async fn the_next_reply_says_that_an_earlier_text_may_be_left_but_only_while_it_is() {
    let fake = Fake::default();
    let module = Module::after_a_crash(&fake).await;
    fake.closed.store(true, Ordering::SeqCst);
    let reply = module.call_with_key("send", "closed").await;
    assert_eq!(
        reply,
        json!({"outcome": "mail_not_running", "message": EARLIER})
    );
    assert!(module.health_says_so());

    // This call removes the old text before it makes its own. The note goes when
    // Mail has named none twice more.
    fake.closed.store(false, Ordering::SeqCst);
    assert_done(&module.call_with_key("send", "open").await, "sent");
    assert_eq!(fake.signatures(), Vec::<String>::new());
    tokio::time::sleep(Duration::from_millis(10_100)).await;
    assert!(!module.health_says_so());
    fake.closed.store(true, Ordering::SeqCst);
    let reply = module.call_with_key("send", "again").await;
    assert_eq!(reply, json!({"outcome": "mail_not_running"}));
}

#[tokio::test(start_paused = true)]
async fn a_text_that_another_call_is_using_isnt_called_a_leftover() {
    let leftovers = Arc::new(Leftovers::default());
    let running = leftovers.expect().unwrap();
    leftovers.making("Alfonso temporary text of the running call");
    assert_eq!(leftovers.call_ended(None), None);
    assert!(!leftovers.left_behind());
    drop(running);
}
