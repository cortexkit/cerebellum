use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use cerebellum_ability::app_command::CommandArgs;

use super::*;
use crate::ability_use::host_command::TestAdapter;

use Step::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    Accounts,
    Make,
    SetSender,
    SetSubject,
    SetContent,
    AddTo,
    Signature,
    ReadBack,
    ReReadAccounts,
    FinalReadBack,
    Save,
    Send,
    Id,
    Delete,
}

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
    EnableSecondAccount,
    AppendSignature,
    ExtraTo,
    ReorderTo,
    Cc,
    Bcc,
    Attachment,
    Newlines,
    Subject,
    SenderDisplayName,
    LostReply,
    /// The native call gave up waiting for Mail.
    TimedOut,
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
    delete_time_remaining: Arc<Mutex<Option<Duration>>>,
    delete_budget: Arc<Mutex<Option<Duration>>>,
    contexts: Arc<Mutex<Vec<Arc<crate::TerminalArbiter>>>>,
    ids: Arc<AtomicUsize>,
    single_address: bool,
    sender: Arc<Mutex<Option<String>>>,
    pub(crate) hook: Option<Hook>,
    #[cfg(test)]
    pub(crate) checks: TestChecks,
    /// Runs once the handoff is registered, before the event is recorded.
    #[cfg(test)]
    pub(crate) before_event: Option<Hook>,
    #[cfg(test)]
    pub(crate) after_issue: Option<Hook>,
}

impl Fake {
    #[cfg(test)]
    pub(crate) fn single_address() -> Self {
        Self {
            single_address: true,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn sender(&self) -> Option<String> {
        self.sender.lock().unwrap().clone()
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
            fake.contexts
                .lock()
                .unwrap()
                .push(Arc::clone(&context.terminal));
            #[cfg(test)]
            {
                context.test_checks = fake.checks.clone();
            }
            setup(&mut context);
            let driver = Driver {
                fake: fake.clone(),
                passes: 0,
                accounts: 0,
            };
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

    pub(crate) fn events(&self) -> Vec<(Step, Option<usize>)> {
        self.events.lock().unwrap().clone()
    }

    pub(crate) fn steps(&self) -> Vec<Step> {
        self.events().into_iter().map(|(step, _)| step).collect()
    }

    #[cfg(test)]
    pub(crate) fn delete_time_remaining(&self) -> Option<Duration> {
        *self.delete_time_remaining.lock().unwrap()
    }

    #[cfg(test)]
    pub(crate) fn delete_budget(&self) -> Option<Duration> {
        *self.delete_budget.lock().unwrap()
    }

    #[cfg(test)]
    pub(crate) fn terminal(&self) -> Arc<crate::TerminalArbiter> {
        Arc::clone(&self.contexts.lock().unwrap()[0])
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_cutoff_reserves_delete_time_and_start_margin() {
    let CommandArgs::MailCreateDraft(draft) = cerebellum_ability::app_command::decode(
        cerebellum_ability::app_command::AppCommand::MailCreateDraft,
        br#"{"to":["test@example.com"],"subject":"Draft","body":"Body"}"#,
    )
    .unwrap() else {
        panic!("expected a draft");
    };
    let now = Instant::now();
    let deadline = now + Duration::from_secs(2);
    let mut work = Work::new(
        Driver {
            fake: Fake::default(),
            passes: 0,
            accounts: 0,
        },
        draft,
        deadline,
    );
    let reserve = Driver::DELETE_TIMEOUT + Duration::from_millis(400);
    assert_eq!(work.cutoff_for_cleanup(), deadline - reserve);

    work.budget.remaining = reserve - Duration::from_millis(1);
    assert_eq!(work.cutoff_for_cleanup(), now);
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
            assert!(!context.terminal.witness.committed());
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
    passes: usize,
    accounts: usize,
}

struct Message {
    id: usize,
    data: super::ReadBack,
}

impl Driver {
    fn event(
        &self,
        step: Step,
        time: &mut Window,
        target: Option<usize>,
    ) -> Result<Option<Change>, MailError> {
        if time.deadline <= Instant::now() || time.budget.is_zero() {
            return Err(MailError::Expired);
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

fn failure(change: Option<Change>) -> Result<(), MailError> {
    match change {
        Some(Change::LostReply | Change::TimedOut) => Err(MailError::Failed),
        Some(Change::ObjectGone) => Err(MailError::ObjectGone),
        Some(Change::Identity) => Err(MailError::IdentityChanged),
        Some(Change::Permission) => Err(MailError::AutomationDenied),
        Some(Change::Build) => Err(MailError::BuildFailed),
        Some(Change::NotRunning) => Err(MailError::NotRunning),
        Some(Change::Panic) => panic!("planted blocking worker panic"),
        _ => Ok(()),
    }
}

fn end(handoff: super::Token, change: Option<Change>) {
    if matches!(change, Some(Change::TimedOut)) {
        handoff.timed_out();
    }
}

impl Adapter for Driver {
    type Message = Message;
    const MAKE_TIMEOUT: Duration = Duration::from_millis(600);
    const DELETE_TIMEOUT: Duration = Duration::from_millis(600);
    const SET_TIMEOUT: Duration = Duration::from_millis(150);
    const READ_BACK_TIMEOUT: Duration = Duration::from_millis(1_500);
    const ACCOUNTS_TIMEOUT: Duration = Duration::from_millis(2_000);
    const SEND_TIMEOUT: Duration = Duration::from_millis(600);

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
                addresses: vec![if enabled_second {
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
            data: super::ReadBack {
                sender: String::new(),
                to: Vec::new(),
                cc_count: 0,
                bcc_count: 0,
                attachment_count: 0,
                subject: String::new(),
                content: String::new(),
            },
        })
    }

    fn set(
        &mut self,
        time: &mut Window,
        target: &mut Message,
        field: Set<'_>,
    ) -> Result<(), MailError> {
        let step = match field {
            Set::Sender(value) => {
                *self.fake.sender.lock().unwrap() = Some(value.into());
                target.data.sender = value.into();
                SetSender
            }
            Set::Subject(value) => {
                target.data.subject = value.into();
                SetSubject
            }
            Set::Content(value) => {
                target.data.content = value.into();
                SetContent
            }
            Set::Recipient(value) => {
                target.data.to.push(value.into());
                AddTo
            }
            Set::SignatureNone => Signature,
        };
        failure(self.event(step, time, Some(target.id))?)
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
            cc_count: 0,
            bcc_count: 0,
            attachment_count: 0,
            subject: data.subject.clone(),
            content: data.content.clone(),
        };
        match change {
            Some(Change::Sender) => read.sender = "someone@example.net".into(),
            Some(Change::AppendSignature) => read.content.push_str("\nSignature"),
            Some(Change::ExtraTo) => read.to.push("extra@example.net".into()),
            Some(Change::ReorderTo) => read.to.reverse(),
            Some(Change::Cc) => read.cc_count = 1,
            Some(Change::Bcc) => read.bcc_count = 1,
            Some(Change::Attachment) => read.attachment_count = 1,
            Some(Change::Newlines) => read.content = read.content.replace('\n', "\r"),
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

    fn delete(&mut self, time: &mut Window, target: &mut Message) -> Result<(), MailError> {
        *self.fake.delete_time_remaining.lock().unwrap() =
            Some(time.deadline.saturating_duration_since(Instant::now()));
        *self.fake.delete_budget.lock().unwrap() = Some(time.budget);
        failure(self.event(Delete, time, Some(target.id))?)
    }
}
