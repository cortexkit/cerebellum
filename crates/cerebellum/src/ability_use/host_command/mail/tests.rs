use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use cerebellum_ability::app_command::CommandArgs;

use super::*;
use crate::ability_use::host_command::TestAdapter;
#[cfg(mail_address_reviewed)]
use crate::ability_use::host_command::TestReplyAdapter;

use Step::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    Accounts,
    Make,
    /// Make the reply to a received mail.
    #[cfg(mail_address_reviewed)]
    MakeReply,
    /// List the drafts before a reply is made.
    #[cfg(mail_address_reviewed)]
    DraftsBefore,
    /// List them again after its Save.
    #[cfg(mail_address_reviewed)]
    DraftsAfter,
    #[cfg(mail_address_reviewed)]
    ReadDraft,
    /// Read whose a draft is.
    #[cfg(mail_address_reviewed)]
    ReadDraftHead,
    SetSender,
    SetSubject,
    AddTo,
    ListSignatures,
    MakeSignature,
    ReadSignature,
    /// Ask which signature Mail itself gave the message.
    NameBefore,
    /// Give the message the signature.
    SetSignature,
    /// Read the name of the message's signature.
    NameSignature,
    DeleteSignature,
    /// List the signatures again after a deletion.
    ListAgain,
    ReadBack,
    ReReadAccounts,
    /// The Save of a message that is about to be sent.
    SaveBeforeSend,
    FinalReadBack,
    /// Read the name of the message's signature after its deletion.
    FinalSignature,
    Save,
    Send,
    Id,
}

/// Put the text in. The call has listed the signatures before Make.
#[cfg(test)]
pub(crate) const TEXT: [Step; 7] = [
    MakeSignature,
    ReadSignature,
    NameBefore,
    SetSignature,
    NameSignature,
    DeleteSignature,
    ListAgain,
];

impl Step {
    /// Whether the event names the outgoing message.
    pub(crate) fn names_the_message(self) -> bool {
        #[cfg(mail_address_reviewed)]
        if matches!(
            self,
            MakeReply | DraftsBefore | DraftsAfter | ReadDraft | ReadDraftHead
        ) {
            return false;
        }
        !matches!(
            self,
            Accounts
                | Make
                | ReReadAccounts
                | ListSignatures
                | MakeSignature
                | ReadSignature
                | DeleteSignature
                | ListAgain
        )
    }
}

pub(crate) type Added = Option<&'static [&'static str]>;

#[derive(Clone, Copy)]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "Fault injection is used by the Mail unit tests")
)]
pub(crate) enum Change {
    Sender,
    AliasAdded,
    AliasMoved,
    DisableAccount,
    /// The disabled second account has the sender's address too.
    AddressInDisabledAccount,
    EnableSecondAccount,
    /// Something is in the message's content, which must stay empty.
    Content,
    ExtraTo,
    ReorderTo,
    /// Somebody else is in Cc.
    Cc,
    Bcc,
    /// These are in Cc and Bcc. `None` when Mail doesn't say who it is.
    Added {
        cc: Added,
        bcc: Added,
    },
    Attachment,
    /// The signature holds another text than the one that was set.
    OtherText,
    /// The signature's text comes back without the space that Mail adds.
    NoAddedSpace,
    /// The signature's text comes back with a second space.
    SecondSpace,
    /// The message has another signature.
    OtherSignature,
    /// The message has the temporary signature of another email.
    ForeignText,
    /// The message names no signature.
    NoSignature,
    /// Mail lists no signatures, because it hasn't loaded them yet.
    NotLoaded,
    Subject,
    /// Mail keeps the sender it chose itself, without an error.
    #[cfg(mail_address_reviewed)]
    KeepsSender,
    /// Mail saves the message without making a draft.
    #[cfg(mail_address_reviewed)]
    NoDraft,
    SenderDisplayName,
    LostReply,
    /// The native call gave up waiting for Mail.
    TimedOut,
    /// The same, and Mail makes the signature only after it has answered the next
    /// question for the names of all signatures.
    MadeLate,
    Unconfirmed,
    ObjectGone,
    Identity,
    Permission,
    Build,
    NotRunning,
    Panic,
    SpendBudget,
    Spend(Duration),
}

type Hook = Arc<dyn Fn(Step) -> Option<Change> + std::marker::Send + Sync>;
type Events = Vec<(Step, Option<usize>)>;

#[derive(Clone, Default)]
pub(crate) struct Fake {
    events: Arc<Mutex<Events>>,
    /// The person has quit Mail, so it gets no event.
    pub(crate) closed: Arc<AtomicBool>,
    /// How often somebody looked for Mail while it was closed.
    looks: Arc<AtomicUsize>,
    /// The person's signatures in Mail, each with its name and text.
    signatures: Arc<Mutex<Vec<(String, String)>>>,
    /// One that Mail was asked to make and hasn't made yet.
    late: Arc<Mutex<Option<(String, String)>>>,
    /// What each message got as its text.
    texts: Arc<Mutex<Vec<String>>>,
    /// Mail gives every new message a signature by itself, here the last one in
    /// the list.
    pub(crate) chooses_signatures: bool,
    /// The text of each signature that Mail gave a new message by itself.
    chosen: Arc<Mutex<Vec<String>>>,
    text_lock: Arc<Mutex<()>>,
    /// Which run of Mail this is. An adapter that found an earlier one can't
    /// talk to it.
    run: Arc<AtomicUsize>,
    /// What the next readings of Mail's worker threads say. The last one stays.
    /// Without one, the number can't be read.
    threads: Arc<Mutex<VecDeque<Threads>>>,
    contexts: Arc<Mutex<Vec<Arc<dyn crate::ability::call::AbilityCall>>>>,
    ids: Arc<AtomicUsize>,
    single_address: bool,
    /// No other account has the sender's address, so a rule can be saved.
    sole_owner: bool,
    sender: Arc<Mutex<Option<String>>>,
    /// The number of each received mail that a reply was made to.
    #[cfg(mail_address_reviewed)]
    replied_to: Arc<Mutex<Vec<u64>>>,
    /// Mail's drafts, each with its number.
    #[cfg(mail_address_reviewed)]
    drafts: Arc<Mutex<Vec<(i32, Draft)>>>,
    #[cfg(mail_address_reviewed)]
    drafts_made: Arc<AtomicUsize>,
    /// The person turned off "Place signature above quoted text", so Mail puts
    /// the text of a reply below the original.
    #[cfg(mail_address_reviewed)]
    pub(crate) signature_below: bool,
    /// Another address that the enabled account lists, and who wrote the mail
    /// that is answered if it isn't [`WRITER`].
    #[cfg(mail_address_reviewed)]
    pub(crate) correspondents: Option<(&'static str, &'static str)>,
    pub(crate) hook: Option<Hook>,
    /// How long each call has from when it reaches Mail.
    #[cfg(test)]
    pub(crate) time_for_a_call: Option<Duration>,
    #[cfg(test)]
    pub(crate) checks: TestChecks,
    /// Runs once the handoff is registered, before the event is recorded.
    #[cfg(test)]
    pub(crate) before_event: Option<Hook>,
    #[cfg(test)]
    pub(crate) after_issue: Option<Hook>,
}

/// A message in Mail's drafts.
#[cfg(mail_address_reviewed)]
#[derive(Clone)]
pub(crate) struct Draft {
    pub(crate) subject: String,
    pub(crate) to: Vec<String>,
    /// What it shows.
    pub(crate) content: String,
}

#[cfg(test)]
pub(crate) struct OtherCall<'a> {
    _held: std::sync::MutexGuard<'a, ()>,
}

impl Fake {
    #[cfg(test)]
    pub(crate) fn single_address() -> Self {
        Self {
            single_address: true,
            ..Self::default()
        }
    }

    /// The person has a message open, which Mail gave the first number.
    #[cfg(all(test, mail_address_reviewed))]
    pub(crate) fn open_the_persons_message(&self) {
        self.ids.fetch_add(1, Ordering::SeqCst);
    }

    #[cfg(all(test, mail_address_reviewed))]
    pub(crate) fn replied_to(&self) -> Vec<u64> {
        self.replied_to.lock().unwrap().clone()
    }

    /// A draft of the person's, of another device or of ours.
    #[cfg(mail_address_reviewed)]
    pub(crate) fn add_draft(&self, draft: Draft) {
        let number = self.drafts_made.fetch_add(1, Ordering::SeqCst) + 1;
        let number = i32::try_from(number).unwrap();
        self.drafts.lock().unwrap().push((number, draft));
    }

    #[cfg(all(test, mail_address_reviewed))]
    pub(crate) fn remove_draft(&self, content: &str) {
        self.drafts
            .lock()
            .unwrap()
            .retain(|(_, other)| other.content != content);
    }

    /// Put `draft` in place of the one with this content, under the same number.
    #[cfg(all(test, mail_address_reviewed))]
    pub(crate) fn change_draft(&self, content: &str, draft: Draft) {
        let mut drafts = self.drafts.lock().unwrap();
        let found = drafts
            .iter_mut()
            .find(|(_, other)| other.content == content);
        found.unwrap().1 = draft;
    }

    #[cfg(test)]
    pub(crate) fn sole_owner() -> Self {
        Self {
            sole_owner: true,
            ..Self::default()
        }
    }

    /// Leave the sender's account with its one address.
    #[cfg(test)]
    pub(crate) fn only_address(&mut self) {
        self.single_address = true;
    }

    #[cfg(test)]
    pub(crate) fn sender(&self) -> Option<String> {
        self.sender.lock().unwrap().clone()
    }

    /// How many of Mail's worker threads are blocked at each reading from now on.
    #[cfg(test)]
    pub(crate) fn blocks(&self, readings: &[u32]) {
        let threads = readings
            .iter()
            .map(|&blocked| Threads { blocked, state: 0 });
        *self.threads.lock().unwrap() = threads.collect();
    }

    /// The readings that nobody has made yet. The last one always stays.
    #[cfg(test)]
    pub(crate) fn readings_left(&self) -> usize {
        self.threads.lock().unwrap().len()
    }

    /// Mail ends, by itself or because the module or the person closes it.
    #[cfg(test)]
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.run.fetch_add(1, Ordering::SeqCst);
    }

    /// Mail is opened again. No program has made a message in it yet.
    #[cfg(test)]
    pub(crate) fn open_again(&self) {
        self.blocks(&[0]);
        self.closed.store(false, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn run(&self) -> usize {
        self.run.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn text_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.text_lock)
    }

    #[cfg(all(test, app_commands_reviewed, mail_reviewed))]
    pub(crate) fn share_text_lock_with(&mut self, other: &Self) {
        self.text_lock = other.text_lock();
    }

    pub(crate) fn driver(&self) -> TestAdapter {
        self.driver_with(|_| {})
    }

    pub(crate) fn driver_with(
        &self,
        setup: impl Fn(&mut Context) + std::marker::Send + Sync + 'static,
    ) -> TestAdapter {
        let fake = self.clone();
        Arc::new(move |mut context, args| {
            let driver = fake.drive(&mut context);
            setup(&mut context);
            match args {
                CommandArgs::MailCreateDraft(draft) => {
                    Box::pin(create_draft(context, draft, driver))
                }
                CommandArgs::MailSend(draft) => Box::pin(send::run(context, draft, driver)),
                CommandArgs::PhotoshopDocuments | CommandArgs::PhotoshopExport(_) => {
                    panic!("the Mail fixture received a Photoshop command")
                }
            }
        })
    }

    #[cfg(mail_address_reviewed)]
    pub(crate) fn reply_driver(&self) -> TestReplyAdapter {
        let fake = self.clone();
        Arc::new(move |mut context, request| {
            let driver = fake.drive(&mut context);
            Box::pin(send::run(context, request, driver))
        })
    }

    fn drive(&self, context: &mut Context) -> Driver {
        self.contexts
            .lock()
            .unwrap()
            .push(Arc::clone(&context.terminal));
        #[cfg(test)]
        {
            context.test_checks = self.checks.clone();
            if let Some(time) = self.time_for_a_call {
                context.deadline = Some(Instant::now() + time);
            }
        }
        Driver::new(self)
    }

    /// Removes temporary signatures outside a call, as the module does.
    #[cfg(all(test, mail_reviewed))]
    pub(crate) fn remover(&self) -> crate::mail_leftovers::Remover {
        let fake = self.clone();
        Arc::new(move |leftovers, named_none| {
            removal::remove_leftovers(&mut Driver::new(&fake), leftovers, named_none)
        })
    }

    #[cfg(test)]
    pub(crate) fn looks(&self) -> usize {
        self.looks.load(Ordering::SeqCst)
    }

    /// How many have the lock for the text or wait for it. This number is only
    /// good for comparing: each copy of this Mail counts as well.
    #[cfg(test)]
    pub(crate) fn lock_users(&self) -> usize {
        Arc::strong_count(&self.text_lock)
    }

    pub(crate) fn events(&self) -> Vec<(Step, Option<usize>)> {
        self.events.lock().unwrap().clone()
    }

    pub(crate) fn steps(&self) -> Vec<Step> {
        self.events().into_iter().map(|(step, _)| step).collect()
    }

    #[cfg(test)]
    pub(crate) fn add_signature(&self, name: &str) {
        let signature = (name.to_owned(), "a signature's text".to_owned());
        self.signatures.lock().unwrap().push(signature);
    }

    #[cfg(test)]
    pub(crate) fn signatures(&self) -> Vec<String> {
        let signatures = self.signatures.lock().unwrap();
        signatures.iter().map(|(name, _)| name.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn clear_signatures(&self) {
        self.signatures.lock().unwrap().clear();
    }

    #[cfg(test)]
    pub(crate) fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }

    #[cfg(test)]
    pub(crate) fn chosen(&self) -> Vec<String> {
        self.chosen.lock().unwrap().clone()
    }

    /// Another call has the text's lock for as long as this lives.
    #[cfg(test)]
    pub(crate) fn other_call(&self) -> OtherCall<'_> {
        OtherCall {
            _held: self.text_lock.lock().unwrap(),
        }
    }

    #[cfg(test)]
    pub(crate) fn terminal(&self) -> Arc<dyn crate::ability::call::AbilityCall> {
        Arc::clone(&self.contexts.lock().unwrap()[0])
    }
}

#[cfg(test)]
fn draft_work(fake: &Fake, deadline: Instant) -> Work<Driver> {
    let CommandArgs::MailCreateDraft(draft) = cerebellum_ability::app_command::decode(
        cerebellum_ability::app_command::AppCommand::MailCreateDraft,
        br#"{"to":["test@example.com"],"subject":"Draft","body":"Body"}"#,
    )
    .unwrap() else {
        panic!("expected a draft");
    };
    let temporary = Arc::new(Temporary::new(Arc::default()));
    let driver = Driver::new(fake);
    Work::new(driver, draft, Command::CreateDraft, deadline, temporary)
}

#[test]
fn a_second_look_at_mails_threads_is_paid_from_the_budget() {
    let deadline = || Instant::now() + Duration::from_secs(60);
    for (readings, waits, refused) in [
        (&[47][..], 0, None),
        (&[48, 47], 1, None),
        (&[48, 48], 1, Some(RESTART_NEEDED)),
    ] {
        let fake = Fake::default();
        fake.blocks(readings);
        let mut work = draft_work(&fake, deadline());
        let started = std::time::Instant::now();
        let refusal = work.check_can_make().err().map(|refusal| refusal.code);
        assert_eq!(refusal, refused, "{readings:?}");
        let waited = BETWEEN_READINGS * waits;
        assert_eq!(work.budget.remaining, ADAPTER_BUDGET - waited);
        assert!(started.elapsed() >= waited);
    }

    // A call without time for the wait doesn't begin it.
    let fake = Fake::default();
    fake.blocks(&[48, 48]);
    let mut work = draft_work(&fake, deadline());
    work.budget.remaining = BETWEEN_READINGS;
    let refusal = work.check_can_make().err().map(|refusal| refusal.code);
    assert_eq!(refusal, Some("expired"));
    assert_eq!(fake.readings_left(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_checks_before_the_commit_leave_its_event_the_whole_time() {
    let now = Instant::now();
    let deadline = now + Duration::from_secs(2);
    let mut work = draft_work(&Fake::default(), deadline);
    let reserve = Driver::COMMIT_TIMEOUT + Duration::from_millis(400);
    assert_eq!(work.commit_cutoff(), deadline - reserve);

    work.budget.remaining = reserve - Duration::from_millis(1);
    assert_eq!(work.commit_cutoff(), now);
}

#[tokio::test(start_paused = true)]
async fn the_wait_for_the_permissions_leaves_the_last_event_the_whole_time() {
    let event = Driver::COMMIT_TIMEOUT;
    let ms = Duration::from_millis;
    for (left, wait) in [
        (event + ms(5_000), ms(1_000)),
        (event + ms(400), ms(400)),
        (event, ms(0)),
        (event / 2, ms(0)),
    ] {
        let mut work = draft_work(&Fake::default(), Instant::now() + left);
        let longest = work
            .budget
            .event(|time| Ok(Work::<Driver, NewEmail>::permissions_wait(time)));
        assert_eq!(longest, Ok(wait), "{left:?}");
    }
}

/// The questions about a reply's draft come on top of what every email has, so
/// neither the Send nor anything before it has less time.
#[cfg(all(test, mail_address_reviewed))]
#[test]
fn the_check_of_a_replys_draft_takes_no_time_from_anything_else() {
    use super::{reply::Reply, send::reserve};

    let spare = |budget: Duration, reserve| budget.checked_sub(reserve).unwrap();
    let email = spare(ADAPTER_BUDGET, reserve::<Driver, NewEmail>(0));
    let budget = Work::<Driver, Reply>::BUDGET;
    assert_eq!(budget, Duration::from_secs(42));
    assert_eq!(spare(budget, reserve::<Driver, Reply>(0)), email);
}

#[cfg(test)]
pub(crate) fn check_single_mark() -> TestAdapter {
    Arc::new(|context, _| {
        Box::pin(async move {
            let context = Arc::new(context);
            let cutoff = context.deadline.unwrap();
            assert!(context
                .commit
                .mark(&context, cutoff, || Ok(()))
                .await
                .is_ok());
            let Err(refusal) = context
                .commit
                .mark(&context, cutoff, || panic!("second claim"))
                .await
            else {
                panic!("the same invocation obtained two commit marks");
            };
            assert!(!context.terminal.witness().committed());
            Outcome::MailRefused(refusal)
        })
    })
}

#[cfg(test)]
pub(crate) fn cancel_only_invocation_after_mark(fake: &Fake) -> TestAdapter {
    fake.driver_with(|context| {
        let guard = Arc::clone(&context.guard);
        context.test_checks.after_mark = Some(Arc::new(move || guard.end("cancelled")));
    })
}

struct Driver {
    fake: Fake,
    /// The run of Mail that it found with its first event.
    run: std::sync::OnceLock<usize>,
    passes: usize,
    accounts: usize,
    lists: usize,
    names: usize,
    #[cfg(mail_address_reviewed)]
    listed_drafts: bool,
}

/// What Mail quotes in the draft of a reply.
#[cfg(mail_address_reviewed)]
pub(crate) const QUOTE: &str = "On Monday, Wera Writer wrote:\n\nPrivate question";

/// Who wrote the received mail that a reply in a test answers.
#[cfg(mail_address_reviewed)]
pub(crate) const WRITER: &str = "writer@example.com";

/// The temporary signature of an email of another call.
pub(crate) const OTHER_CALLS_SIGNATURE: &str =
    "Alfonso temporary text 1a2b3c4d-5e6f-4708-9a1b-2c3d4e5f6071";

struct Message {
    id: usize,
    signature: Option<String>,
    /// The text of the signature that it got.
    #[cfg(mail_address_reviewed)]
    text: String,
    data: super::ReadBack,
}

impl Driver {
    fn new(fake: &Fake) -> Self {
        Self {
            fake: fake.clone(),
            run: Default::default(),
            passes: 0,
            accounts: 0,
            lists: 0,
            names: 0,
            #[cfg(mail_address_reviewed)]
            listed_drafts: false,
        }
    }

    fn event(
        &self,
        step: Step,
        time: &mut Window,
        target: Option<usize>,
    ) -> Result<Option<Change>, MailError> {
        if time.deadline <= Instant::now() || time.budget.is_zero() {
            return Err(MailError::Expired);
        }
        if self.fake.closed.load(Ordering::SeqCst) {
            self.fake.looks.fetch_add(1, Ordering::SeqCst);
            return Err(MailError::NotRunning);
        }
        let run = self.fake.run.load(Ordering::SeqCst);
        if *self.run.get_or_init(|| run) != run {
            return Err(MailError::IdentityChanged);
        }
        self.fake.events.lock().unwrap().push((step, target));
        let change = self.fake.hook.as_ref().and_then(|hook| hook(step));
        time.spent = match change {
            Some(Change::SpendBudget) => time.budget,
            Some(Change::Spend(spent)) => spent.min(time.budget),
            _ => Duration::from_millis(5).min(time.budget),
        };
        Ok(change)
    }
}

impl Driver {
    #[cfg(mail_address_reviewed)]
    fn draft(&self, number: i32) -> Result<Draft, MailError> {
        let drafts = self.fake.drafts.lock().unwrap();
        let found = drafts.iter().find(|(other, _)| *other == number);
        found
            .map(|(_, draft)| draft.clone())
            .ok_or(MailError::ObjectGone)
    }

    fn chosen_signature(&self) -> Option<String> {
        if !self.fake.chooses_signatures {
            return None;
        }
        let signatures = self.fake.signatures.lock().unwrap();
        let (name, text) = signatures.last()?;
        self.fake.chosen.lock().unwrap().push(text.clone());
        Some(name.clone())
    }

    fn stored_text(&self, name: &str) -> Result<String, MailError> {
        let signatures = self.fake.signatures.lock().unwrap();
        let found = signatures.iter().find(|(other, _)| other == name);
        found
            .map(|(_, text)| text.clone())
            .ok_or(MailError::ObjectGone)
    }
}

fn owned(addresses: &[&str]) -> Vec<String> {
    addresses.iter().map(|&address| address.into()).collect()
}

fn failure(change: Option<Change>) -> Result<(), MailError> {
    match change {
        Some(Change::LostReply) => Err(MailError::Failed),
        Some(Change::TimedOut | Change::MadeLate) => Err(MailError::NotAnswered),
        Some(Change::ObjectGone) => Err(MailError::ObjectGone),
        Some(Change::Identity) => Err(MailError::IdentityChanged),
        Some(Change::Permission) => Err(MailError::AutomationDenied),
        Some(Change::Build) => Err(MailError::BuildFailed),
        Some(Change::NotRunning) => Err(MailError::NotRunning),
        Some(Change::Panic) => panic!("planted blocking worker panic"),
        _ => Ok(()),
    }
}

/// Whether Mail carried the event out. It does so even when its answer was
/// lost or came too late.
fn done(change: Option<Change>) -> bool {
    matches!(change, Some(Change::LostReply | Change::TimedOut)) || failure(change).is_ok()
}

fn end(handoff: super::Token, change: Option<Change>) {
    if matches!(change, Some(Change::TimedOut)) {
        handoff.timed_out();
    }
}

impl Adapter for Driver {
    type Message = Message;
    const MAKE_TIMEOUT: Duration = Duration::from_millis(600);
    const EVENT_TIMEOUT: Duration = Duration::from_secs(1);
    const READ_BACK_TIMEOUT: Duration = Duration::from_secs(3);
    const ACCOUNTS_TIMEOUT: Duration = Duration::from_secs(2);
    const COMMIT_TIMEOUT: Duration = Duration::from_millis(600);

    fn text_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.fake.text_lock)
    }

    fn worker_threads(&mut self, _: Instant) -> Option<Threads> {
        let mut threads = self.fake.threads.lock().unwrap();
        if threads.len() > 1 {
            threads.pop_front()
        } else {
            threads.front().copied()
        }
    }

    fn rebind(&mut self) {
        self.run = Default::default();
    }

    #[cfg(all(mail_reviewed, any(test, target_os = "macos")))]
    fn run(&self) -> Option<crate::mail_leftovers::Run> {
        self.run.get().map(|run| crate::mail_leftovers::Run {
            // Another run can have the same process id.
            pid: 1,
            started: *run as u64,
        })
    }

    fn accounts(&mut self, time: &mut Window) -> Result<Vec<Account>, MailError> {
        let step = if self.accounts == 0 {
            Accounts
        } else {
            ReReadAccounts
        };
        self.accounts += 1;
        let change = self.event(step, time, None)?;
        failure(change)?;
        let moved = matches!(change, Some(Change::AliasMoved));
        let mut addresses = vec![if moved {
            "other@example.net"
        } else {
            "From@EXAMPLE.net"
        }
        .into()];
        if !self.fake.single_address || matches!(change, Some(Change::AliasAdded)) {
            addresses.push("private-mail-alias@example.net".into());
        }
        if !self.fake.single_address {
            addresses.push("Display <ineligible@example.net>".into());
        }
        #[cfg(mail_address_reviewed)]
        if let Some((own, _)) = self.fake.correspondents {
            addresses.push(own.into());
        }
        let enabled_second = matches!(change, Some(Change::EnableSecondAccount));
        Ok(vec![
            Account {
                id: "private-account-id".into(),
                enabled: !matches!(change, Some(Change::DisableAccount)),
                addresses,
            },
            Account {
                id: "second-account-id".into(),
                enabled: moved || enabled_second,
                addresses: vec![if enabled_second
                    || (self.fake.sole_owner
                        && !matches!(change, Some(Change::AddressInDisabledAccount)))
                {
                    "second@example.net"
                } else {
                    "From@example.net"
                }
                .into()],
            },
        ])
    }

    fn make(&mut self, time: &mut Window) -> Result<Message, MailError> {
        failure(self.event(Make, time, None)?)?;
        Ok(Message {
            id: self.fake.ids.fetch_add(1, Ordering::SeqCst),
            signature: self.chosen_signature(),
            #[cfg(mail_address_reviewed)]
            text: String::new(),
            data: super::ReadBack {
                sender: String::new(),
                to: Vec::new(),
                cc: Some(Vec::new()),
                bcc: Some(Vec::new()),
                attachment_count: 0,
                subject: String::new(),
                content: Some(String::new()),
            },
        })
    }

    #[cfg(mail_address_reviewed)]
    fn reply(&mut self, time: &mut Window, original: u64) -> Result<Message, MailError> {
        failure(self.event(MakeReply, time, None)?)?;
        self.fake.replied_to.lock().unwrap().push(original);
        let writer = self.fake.correspondents.map(|(_, writer)| writer);
        Ok(Message {
            id: self.fake.ids.fetch_add(1, Ordering::SeqCst),
            signature: self.chosen_signature(),
            text: String::new(),
            data: super::ReadBack {
                sender: "chosen-by-mail@example.net".into(),
                to: vec![writer.unwrap_or(WRITER).into()],
                cc: Some(Vec::new()),
                bcc: Some(Vec::new()),
                attachment_count: 0,
                subject: "AW: chosen by Mail".into(),
                content: None,
            },
        })
    }

    #[cfg(mail_address_reviewed)]
    fn drafts(&mut self, time: &mut Window) -> Result<Vec<i32>, MailError> {
        let again = std::mem::replace(&mut self.listed_drafts, true);
        let step = if again { DraftsAfter } else { DraftsBefore };
        failure(self.event(step, time, None)?)?;
        let drafts = self.fake.drafts.lock().unwrap();
        Ok(drafts.iter().map(|(number, _)| *number).collect())
    }

    #[cfg(mail_address_reviewed)]
    fn draft_text(&mut self, time: &mut Window, number: i32) -> Result<String, MailError> {
        failure(self.event(ReadDraft, time, None)?)?;
        Ok(self.draft(number)?.content)
    }

    #[cfg(mail_address_reviewed)]
    fn draft_head(&mut self, time: &mut Window, number: i32) -> Result<DraftHead, MailError> {
        failure(self.event(ReadDraftHead, time, None)?)?;
        let Draft { subject, to, .. } = self.draft(number)?;
        Ok(DraftHead { subject, to })
    }

    fn set(
        &mut self,
        time: &mut Window,
        target: &mut Message,
        field: Set<'_>,
    ) -> Result<(), MailError> {
        let step = match field {
            Set::Sender(value) => {
                let change = self.event(SetSender, time, Some(target.id))?;
                *self.fake.sender.lock().unwrap() = Some(value.into());
                #[cfg(mail_address_reviewed)]
                if matches!(change, Some(Change::KeepsSender)) {
                    return Ok(());
                }
                target.data.sender = value.into();
                return failure(change);
            }
            Set::Subject(value) => {
                target.data.subject = value.into();
                SetSubject
            }
            Set::Recipient(value) => {
                target.data.to.push(value.into());
                AddTo
            }
        };
        failure(self.event(step, time, Some(target.id))?)
    }

    fn signature_names(&mut self, time: &mut Window) -> Result<Vec<String>, MailError> {
        let step = if self.lists == 0 {
            ListSignatures
        } else {
            ListAgain
        };
        self.lists += 1;
        let change = self.event(step, time, None)?;
        failure(change)?;
        if matches!(change, Some(Change::NotLoaded)) {
            return Ok(Vec::new());
        }
        let mut signatures = self.fake.signatures.lock().unwrap();
        let names = signatures.iter().map(|(name, _)| name.clone()).collect();
        signatures.extend(self.fake.late.lock().unwrap().take());
        Ok(names)
    }

    fn make_signature(
        &mut self,
        time: &mut Window,
        name: &str,
        text: &str,
    ) -> Result<(), MailError> {
        let change = self.event(MakeSignature, time, None)?;
        let signature = (name.to_owned(), text.to_owned());
        if matches!(change, Some(Change::MadeLate)) {
            *self.fake.late.lock().unwrap() = Some(signature);
        } else if done(change) {
            self.fake.signatures.lock().unwrap().push(signature);
        }
        failure(change)
    }

    fn signature_text(&mut self, time: &mut Window, name: &str) -> Result<String, MailError> {
        let change = self.event(ReadSignature, time, None)?;
        failure(change)?;
        let mut text = self.stored_text(name)?;
        if !text.ends_with('\n') && !matches!(change, Some(Change::NoAddedSpace)) {
            text.push(' ');
        }
        match change {
            Some(Change::OtherText) => text = text.replace('\n', " "),
            Some(Change::SecondSpace) => text.push(' '),
            _ => {}
        }
        Ok(text)
    }

    fn delete_signature(&mut self, time: &mut Window, name: &str) -> Result<(), MailError> {
        failure(self.event(DeleteSignature, time, None)?)?;
        let mut signatures = self.fake.signatures.lock().unwrap();
        let before = signatures.len();
        signatures.retain(|(other, _)| other != name);
        if signatures.len() == before {
            return Err(MailError::ObjectGone);
        }
        Ok(())
    }

    fn set_message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Message,
        name: &str,
    ) -> Result<(), MailError> {
        let change = self.event(SetSignature, time, Some(target.id))?;
        if done(change) {
            let text = self.stored_text(name)?;
            #[cfg(mail_address_reviewed)]
            target.text.clone_from(&text);
            self.fake.texts.lock().unwrap().push(text);
            target.signature = Some(name.into());
        }
        failure(change)
    }

    fn message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Message,
    ) -> Result<Option<String>, MailError> {
        let step = match self.names {
            0 => NameBefore,
            1 => NameSignature,
            _ => FinalSignature,
        };
        self.names += 1;
        let change = self.event(step, time, Some(target.id))?;
        failure(change)?;
        Ok(match change {
            Some(Change::OtherSignature) => Some("Work".into()),
            Some(Change::ForeignText) => Some(OTHER_CALLS_SIGNATURE.into()),
            Some(Change::NoSignature) => None,
            _ => target.signature.clone(),
        })
    }

    fn save_before_send(
        &mut self,
        time: &mut Window,
        target: &mut Message,
    ) -> Result<(), MailError> {
        let change = self.event(SaveBeforeSend, time, Some(target.id))?;
        #[cfg(mail_address_reviewed)]
        if done(change) && !matches!(change, Some(Change::NoDraft)) {
            // Mail shows the spaces and blank lines of a signature in its own way.
            let text = target.text.replace(' ', "\u{a0}").replace('\n', "\r\n");
            let reply = target.data.content.is_none();
            let content = match (reply, self.fake.signature_below) {
                (false, _) => text,
                (true, false) => format!("{text}\n{QUOTE}"),
                (true, true) => format!("{QUOTE}\n{text}"),
            };
            self.fake.add_draft(Draft {
                subject: target.data.subject.clone(),
                to: target.data.to.clone(),
                content,
            });
        }
        failure(change)
    }

    fn read_back(
        &mut self,
        time: &mut Window,
        target: &mut Message,
    ) -> Result<super::ReadBack, MailError> {
        let step = if self.passes == 0 {
            ReadBack
        } else {
            FinalReadBack
        };
        self.passes += 1;
        let change = self.event(step, time, Some(target.id))?;
        failure(change)?;
        let data = &target.data;
        let mut read = super::ReadBack {
            sender: data.sender.clone(),
            to: data.to.clone(),
            cc: Some(Vec::new()),
            bcc: Some(Vec::new()),
            attachment_count: 0,
            subject: data.subject.clone(),
            content: data.content.clone(),
        };
        match change {
            Some(Change::Sender) => read.sender = "someone@example.net".into(),
            Some(Change::Content) => read.content = Some("x".into()),
            Some(Change::ExtraTo) => read.to.push("extra@example.net".into()),
            Some(Change::ReorderTo) => read.to.reverse(),
            Some(Change::Cc) => read.cc = Some(owned(&["extra@example.net"])),
            Some(Change::Bcc) => read.bcc = Some(owned(&["extra@example.net"])),
            Some(Change::Added { cc, bcc }) => {
                read.cc = cc.map(owned);
                read.bcc = bcc.map(owned);
            }
            Some(Change::Attachment) => read.attachment_count = 1,
            Some(Change::Subject) => read.subject.push('!'),
            Some(Change::SenderDisplayName) => read.sender = "Name <From@EXAMPLE.NET>".into(),
            _ => {}
        }
        Ok(read)
    }

    fn save(
        &mut self,
        time: &mut Window,
        target: &mut Message,
        issue: impl FnOnce() -> Result<super::Token, MailError>,
    ) -> Result<(), MailError> {
        if time.deadline <= Instant::now() || time.budget.is_zero() {
            return Err(MailError::Expired);
        }
        let change = self.fake.hook.as_ref().and_then(|hook| hook(Save));
        if matches!(change, Some(Change::Identity | Change::Build)) {
            return failure(change);
        }
        let handoff = issue()?;
        #[cfg(test)]
        if let Some(hook) = &self.fake.before_event {
            hook(Save);
        }
        self.fake
            .events
            .lock()
            .unwrap()
            .push((Save, Some(target.id)));
        #[cfg(test)]
        if let Some(hook) = &self.fake.after_issue {
            hook(Save);
        }
        end(handoff, change);
        failure(change)
    }

    fn id(&mut self, time: &mut Window, target: &mut Message) -> Result<(), MailError> {
        failure(self.event(Id, time, Some(target.id))?)
    }

    fn send<I: FnOnce() -> Result<super::Token, MailError>>(
        &mut self,
        time: &mut Window,
        target: &mut Message,
        prepare: impl FnOnce() -> Result<I, MailError>,
    ) -> Result<bool, MailError> {
        if time.deadline <= Instant::now() || time.budget.is_zero() {
            return Err(MailError::Expired);
        }
        let change = self.fake.hook.as_ref().and_then(|hook| hook(Send));
        if matches!(change, Some(Change::Identity | Change::Build)) {
            return failure(change).map(|()| false);
        }
        let handoff = prepare()?()?;
        #[cfg(test)]
        if let Some(hook) = &self.fake.before_event {
            hook(Send);
        }
        self.fake
            .events
            .lock()
            .unwrap()
            .push((Send, Some(target.id)));
        #[cfg(test)]
        if let Some(hook) = &self.fake.after_issue {
            hook(Send);
        }
        end(handoff, change);
        failure(change)?;
        Ok(!matches!(change, Some(Change::Unconfirmed)))
    }
}
