//! What happens when the temporary signature can't be deleted at once, and when
//! Mail gives the message another one. The simulated Mail keeps a signature
//! whose deletion failed.

use super::{races::withdraw_mail_ability, *};
use crate::{
    email_rules::{Store, FILE as RULES},
    mail_leftovers::{Leftovers, FILE},
};
use cortexkit_test_support::ScratchDir;
use std::path::PathBuf;

const COMMANDS: [&str; 2] = ["create_draft", "send"];
/// The name of a signature that an earlier run of the module left.
const OLD: &str = "Alfonso temporary text 0f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516";
const NOTE: &str = r#"{"version":1}"#;

/// A module whose files are on disk, so that it can start again.
struct Module {
    f: Fixture,
    home: ScratchDir,
}

impl Module {
    async fn new(fake: &Fake) -> Self {
        let home = ScratchDir::new("mail-leftovers");
        let mut f = rig_for(fake, false);
        let rules = home.join("journal").join(RULES);
        let management = Arc::get_mut(&mut f.planes.management).unwrap();
        management.email_rules = Store::isolated_disk(rules);
        management.email_rules.leftovers.connect(fake.remover());
        add(&f, Effect::Allow).await;
        Self { f, home }
    }

    fn journal(&self) -> PathBuf {
        self.home.join("journal")
    }

    fn note(&self) -> Option<String> {
        std::fs::read_to_string(self.journal().join(FILE)).ok()
    }

    /// The leftovers of the next run of the module, which knows only the disk.
    fn start_again(&self, fake: &Fake) -> Arc<Leftovers> {
        let store = Store::isolated_disk(self.journal().join(RULES));
        store.leftovers.connect(fake.remover());
        Arc::clone(&store.leftovers)
    }

    async fn call(&self, action: &str) -> Value {
        wire_call(&self.f, command(action, SEND, "", Some("leftovers")))
            .await
            .1
    }

    /// Wait for a try that runs now. This takes milliseconds of the simulated
    /// time, so none of the later tries can be the one that did it.
    async fn cleaned_up_now(&self, fake: &Fake) {
        let started = Instant::now();
        while self.note().is_some() {
            assert!(started.elapsed() < Duration::from_secs(4), "no try ran");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(fake.signatures(), Vec::<String>::new());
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
        assert_eq!(module.note(), None);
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
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(module.note(), None);

    let fake = Fake::default();
    let module = Module::new(&fake).await;
    let reply = module.call("send").await;
    assert_done(&reply, "sent");
    assert_eq!(module.note(), None);
}

#[tokio::test(start_paused = true)]
async fn the_tries_after_a_call_stop_after_the_fourth() {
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
        fake.hook = Some(Arc::new(move |step| {
            if step == ListSignatures {
                seen.lock().unwrap().push(Instant::now());
            }
            fails.contains(&step).then_some(Change::NotRunning)
        }));
        let module = Module::new(&fake).await;
        let started = Instant::now();
        module.call("send").await;
        assert!(started.elapsed() < Duration::from_secs(1));
        tokio::time::sleep(Duration::from_secs(24 * 3_600)).await;
        // The first question is the call's own.
        let after: Vec<_> = tries.lock().unwrap()[1..]
            .iter()
            .map(|at| (*at - started).as_secs())
            .collect();
        assert_eq!(after, [5, 30, 120, 600], "{case}");
        assert!(module.note().is_some(), "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn when_macos_refuses_control_of_mail_the_tries_end_until_the_next_start() {
    let refused = Arc::new(std::sync::atomic::AtomicBool::new(true));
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
    tokio::time::sleep(Duration::from_secs(24 * 3_600)).await;
    assert_eq!(count(&fake, ListSignatures), 2, "the call and one try");
    refused.store(false, Ordering::SeqCst);
    withdraw_mail_ability(&module.f, AGENT, 60).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(count(&fake, ListSignatures), 2, "no try after the refusal");
    assert_eq!(fake.signatures().len(), 1);

    module.start_again(&fake).try_now();
    module.cleaned_up_now(&fake).await;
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
        let (delete, list) = (first_only(), first_only());
        fake.hook = Some(Arc::new(move |step| {
            if step == ListSignatures && !list() {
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
                let absent = crate::email_rules::DenialCheck::Absent;
                crate::permissions::revoke(&f.planes, &rule, None, absent)
                    .await
                    .unwrap();
            }
            _ => {
                let confirmed = crate::grant_revokes::mail_test_feed::revoke(&f.planes, &rule);
                assert_eq!(confirmed.await["outcome"], "revoked");
            }
        }
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        assert!(module.note().is_some(), "{way}");
        assert_eq!(fake.signatures().len(), 1, "{way}");
        release.send(()).unwrap();
        module.cleaned_up_now(&fake).await;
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
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(fake.signatures(), own);
    assert_eq!(module.note(), None);
    // And it asks Mail for nothing else.
    let tried = [ListSignatures, DeleteSignature, ListAgain];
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
    let leftovers = &module.f.planes.management.email_rules.leftovers;
    let other = leftovers.expect().unwrap();
    let reply = module.call("send").await;
    assert_done(&reply, "sent");
    assert_eq!(module.note().as_deref(), Some(NOTE));
    drop(other);
    leftovers.try_now();
    module.cleaned_up_now(&fake).await;
}
