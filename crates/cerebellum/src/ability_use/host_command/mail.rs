//! Message construction, verification and delete-only cleanup for one Mail invocation.

mod authority;
#[cfg(any(all(feature = "desk-probe", target_os = "macos"), all(test, unix)))]
pub mod desk;
#[cfg(target_os = "macos")]
mod native;
mod send;
#[cfg(any(app_commands_test_support, all(test, any_app_commands_reviewed)))]
pub(crate) mod tests;

use std::time::Duration;

use cerebellum_ability::app_command::{address_eq, address_parts, MailDraft};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::mail_handoffs::Token;

use super::{Context, Outcome};
pub(super) use authority::Bind;
pub(super) use authority::Commit;
#[cfg(all(test, any_app_commands_reviewed))]
pub(crate) use authority::TestChecks;
pub(super) use send::Services as SendServices;

const ADAPTER_BUDGET: Duration = Duration::from_secs(20);
// Leave time for the cutoff timer to wake and the blocking delete task to start.
const DELETE_START_MARGIN: Duration = Duration::from_millis(400);

pub(crate) struct Refusal {
    pub(super) code: &'static str,
    pub(super) residual_message: bool,
    cause: Option<&'static str>,
    from: Option<String>,
}

impl Refusal {
    fn new(code: &'static str) -> Self {
        Self {
            code,
            residual_message: false,
            cause: None,
            from: None,
        }
    }

    fn possible_residual() -> Self {
        Self {
            residual_message: true,
            ..Self::new("mail_failed")
        }
    }

    pub(super) fn reply(&self) -> Value {
        let mut reply = json!({"outcome": self.code});
        if let Some(cause) = self.cause {
            reply["cause"] = json!(cause);
        }
        if let Some(from) = &self.from {
            reply["from"] = json!(from);
        }
        if matches!(self.code, "consent_unavailable" | "rules_unavailable") {
            reply["retryable"] = json!(true);
        }
        if self.residual_message {
            reply["residual_message"] = json!(true);
            reply["message"] = json!("An unsaved outgoing message may remain in Apple Mail.");
        } else if self.code == "mail_failed" {
            reply["message"] = json!("No draft was created and no email was sent in Apple Mail.");
        } else if self.code == "automation_permission_required" {
            reply["message"] = json!(crate::email_rules::AUTOMATION_PERMISSION_REMEDY);
        }
        reply
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MailError {
    NotRunning,
    IdentityChanged,
    Expired,
    BuildFailed,
    AutomationDenied,
    ObjectGone,
    Failed,
    IssueRefused(&'static str),
}

impl MailError {
    fn refusal(self) -> Refusal {
        Refusal::new(match self {
            Self::NotRunning => "mail_not_running",
            Self::IdentityChanged => "mail_identity_refused",
            Self::Expired => "expired",
            Self::AutomationDenied => "automation_permission_required",
            Self::BuildFailed | Self::ObjectGone | Self::Failed => "mail_failed",
            Self::IssueRefused(code) => code,
        })
    }

    fn make_may_have_issued(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::ObjectGone | Self::AutomationDenied
        )
    }

    fn cannot_delete(self) -> bool {
        matches!(
            self,
            Self::ObjectGone | Self::IdentityChanged | Self::NotRunning
        )
    }
}

struct Account {
    id: String,
    enabled: bool,
    addresses: Vec<String>,
}

struct Sender {
    account_id: String,
    address: String,
    inferred: bool,
}

fn enabled_accounts<'a>(
    accounts: &'a [Account],
    address: &'a str,
) -> impl Iterator<Item = &'a Account> {
    accounts.iter().filter(move |account| {
        account.enabled
            && account
                .addresses
                .iter()
                .any(|entry| address_eq(entry, address))
    })
}

// Mail cannot report its default sender without creating a message. The
// account list can supply a sender only when there is no choice of enabled
// account or configured address, including aliases.
fn sole_sender(accounts: &[Account]) -> Option<(&Account, &str)> {
    let mut enabled = accounts.iter().filter(|account| account.enabled);
    let account = enabled.next()?;
    let [address] = account.addresses.as_slice() else {
        return None;
    };
    if enabled.next().is_some() || address_parts(address).is_none() {
        return None;
    }
    Some((account, address))
}

impl Sender {
    fn resolve(accounts: &[Account], from: Option<&str>) -> Result<Self, Refusal> {
        let (account, address) = if let Some(from) = from {
            let mut matching = enabled_accounts(accounts, from);
            let account = matching.next().ok_or_else(|| Refusal {
                from: Some(from.to_owned()),
                ..Refusal::new("sender_not_configured")
            })?;
            if matching.next().is_some() {
                return Err(Refusal::new("sender_unresolved"));
            }
            (account, from)
        } else {
            sole_sender(accounts).ok_or_else(|| Refusal::new("sender_unresolved"))?
        };
        Ok(Self {
            account_id: account.id.clone(),
            address: address.to_owned(),
            inferred: from.is_none(),
        })
    }

    fn check(&self, accounts: &[Account]) -> Result<(), Refusal> {
        let still_bound = if self.inferred {
            sole_sender(accounts).is_some_and(|(account, address)| {
                account.id == self.account_id && address_eq(address, &self.address)
            })
        } else {
            let mut matching = enabled_accounts(accounts, &self.address);
            matching
                .next()
                .is_some_and(|account| account.id == self.account_id)
                && matching.next().is_none()
        };
        if still_bound {
            Ok(())
        } else {
            Err(Refusal::new("sender_unresolved"))
        }
    }
}

struct ReadBack {
    sender: String,
    to: Vec<String>,
    cc_count: u32,
    bcc_count: u32,
    attachment_count: u32,
    subject: String,
    content: String,
}

impl ReadBack {
    fn compare(&self, sender: &Sender, draft: &MailDraft) -> Result<(), Refusal> {
        let cause = if !address_eq(read_back_address(&self.sender), &sender.address) {
            "sender"
        } else if self.to.len() != draft.to().len()
            || !self
                .to
                .iter()
                .zip(draft.to())
                .all(|(actual, wanted)| address_eq(actual, wanted))
        {
            "recipients"
        } else if self.cc_count != 0 || self.bcc_count != 0 {
            "cc_bcc"
        } else if self.subject != draft.subject() {
            "subject"
        } else if self.attachment_count != 0 || self.content != draft.body() {
            "content"
        } else {
            return Ok(());
        };
        Err(Refusal {
            cause: Some(cause),
            ..Refusal::new("content_mismatch")
        })
    }
}

fn read_back_address(sender: &str) -> &str {
    let Some((name, address)) = sender
        .strip_suffix('>')
        .and_then(|text| text.rsplit_once('<'))
    else {
        return sender;
    };
    if name.trim().is_empty() || name.contains(['<', '>']) {
        return sender;
    }
    address
}

enum Set<'a> {
    Sender(&'a str),
    Subject(&'a str),
    Content(&'a str),
    Recipient(&'a str),
    SignatureNone,
}

trait Adapter: Send + 'static {
    type Message: Send;
    const MAKE_TIMEOUT: Duration;
    const DELETE_TIMEOUT: Duration;
    const SET_TIMEOUT: Duration;
    const READ_BACK_TIMEOUT: Duration;
    const ACCOUNTS_TIMEOUT: Duration;
    const SEND_TIMEOUT: Duration;

    fn accounts(&mut self, time: &mut Window) -> Result<Vec<Account>, MailError>;
    fn make(&mut self, time: &mut Window) -> Result<Self::Message, MailError>;
    fn set(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        field: Set<'_>,
    ) -> Result<(), MailError>;
    fn read_back(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<ReadBack, MailError>;
    fn save(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        issue: impl FnOnce() -> Result<Token, MailError>,
    ) -> Result<(), MailError>;
    fn send<I: FnOnce() -> Result<Token, MailError>>(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        prepare: impl FnOnce() -> Result<I, MailError>,
    ) -> Result<bool, MailError>;
    fn id(&mut self, time: &mut Window, target: &mut Self::Message) -> Result<(), MailError>;
    fn delete(&mut self, time: &mut Window, target: &mut Self::Message) -> Result<(), MailError>;
}

struct Window {
    deadline: Instant,
    budget: Duration,
    spent: Duration,
}

struct Budget {
    deadline: Instant,
    remaining: Duration,
}

impl Budget {
    fn cutoff(&self, reserve: Duration) -> Instant {
        self.deadline - reserve
    }

    fn available(&self, reserve: Duration) -> Duration {
        self.remaining.saturating_sub(reserve).min(
            self.cutoff(reserve)
                .saturating_duration_since(Instant::now()),
        )
    }

    fn event<T>(
        &mut self,
        reserve: Duration,
        read: impl FnOnce(&mut Window) -> Result<T, MailError>,
    ) -> Result<T, MailError> {
        if self.available(reserve).is_zero() {
            return Err(MailError::Expired);
        }
        let mut window = Window {
            deadline: self.cutoff(reserve),
            budget: self.remaining - reserve,
            spent: Duration::ZERO,
        };
        let result = read(&mut window);
        self.remaining = self.remaining.saturating_sub(window.spent);
        result
    }
}

struct Work<A: Adapter> {
    adapter: A,
    budget: Budget,
    draft: MailDraft,
    message: Option<A::Message>,
}

impl<A: Adapter> Work<A> {
    fn new(adapter: A, draft: MailDraft, deadline: Instant) -> Self {
        Self {
            adapter,
            budget: Budget {
                deadline,
                remaining: ADAPTER_BUDGET,
            },
            draft,
            message: None,
        }
    }

    fn resolve_sender(&mut self, context: &Context) -> Result<Sender, Refusal> {
        context.check_pre_make()?;
        let accounts = self
            .budget
            .event(Duration::ZERO, |time| self.adapter.accounts(time))
            .map_err(MailError::refusal)?;
        Sender::resolve(&accounts, self.draft.from())
    }

    fn construct(&mut self, context: &Context, sender: &Sender) -> Result<Vec<Account>, Refusal> {
        context.check_pre_make()?;
        self.make_and_set(sender, || context.check_before_write())?;
        context.check_running()?;
        self.read_back(sender)?;
        context.check_running()?;
        self.reread_accounts()
    }

    fn make_and_set(
        &mut self,
        sender: &Sender,
        check_before_write: impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        check_before_write()?;
        if self
            .budget
            .available(A::DELETE_TIMEOUT + DELETE_START_MARGIN)
            <= A::MAKE_TIMEOUT
        {
            return Err(Refusal::new("expired"));
        }
        self.message = Some(
            self.budget
                .event(A::DELETE_TIMEOUT + DELETE_START_MARGIN, |time| {
                    self.adapter.make(time)
                })
                .map_err(|error| Refusal {
                    residual_message: error.make_may_have_issued(),
                    ..error.refusal()
                })?,
        );
        let fields = [
            Set::Sender(&sender.address),
            Set::Subject(self.draft.subject()),
            Set::Content(self.draft.body()),
        ]
        .into_iter()
        .chain(
            self.draft
                .to()
                .iter()
                .map(|address| Set::Recipient(address)),
        )
        .chain([Set::SignatureNone]);
        for field in fields {
            check_before_write()?;
            let target = self.message.as_mut().expect("constructed message");
            self.budget
                .event(A::DELETE_TIMEOUT + DELETE_START_MARGIN, |time| {
                    self.adapter.set(time, target, field)
                })
                .map_err(|error| Self::message_error(&mut self.message, error))?;
        }
        Ok(())
    }

    fn reread_accounts(&mut self) -> Result<Vec<Account>, Refusal> {
        self.budget
            .event(A::DELETE_TIMEOUT + DELETE_START_MARGIN, |time| {
                self.adapter.accounts(time)
            })
            .map_err(|error| {
                // An account disappearing does not invalidate the outgoing
                // message specifier. It still needs delete-only cleanup.
                if error == MailError::ObjectGone {
                    error.refusal()
                } else {
                    Self::message_error(&mut self.message, error)
                }
            })
    }

    fn read_back(&mut self, sender: &Sender) -> Result<(), Refusal> {
        let target = self.message.as_mut().expect("constructed message");
        let read = self
            .budget
            .event(A::DELETE_TIMEOUT + DELETE_START_MARGIN, |time| {
                self.adapter.read_back(time, target)
            })
            .map_err(|error| Self::message_error(&mut self.message, error))?;
        read.compare(sender, &self.draft)
    }

    fn message_error(message: &mut Option<A::Message>, error: MailError) -> Refusal {
        let mut refusal = error.refusal();
        if error.cannot_delete() {
            refusal.residual_message = message.take().is_some();
        }
        refusal
    }

    fn cleanup(mut self, mut refusal: Refusal) -> Outcome {
        if let Some(mut target) = self.message.take() {
            refusal.residual_message = self
                .budget
                .event(Duration::ZERO, |time| {
                    self.adapter.delete(time, &mut target)
                })
                .is_err();
        }
        Outcome::MailRefused(refusal)
    }

    fn save(mut self, sender: &Sender, mark: authority::AuthorizedCommit) -> Outcome {
        if let Err(refusal) = self.read_back(sender) {
            return self.cleanup(refusal);
        }
        let issue = match tokio::runtime::Handle::current()
            .block_on(mark.prepare_issue(self.cutoff_for_cleanup()))
        {
            Ok(issue) => issue,
            Err(refusal) => return self.cleanup(refusal),
        };
        let mut issued = false;
        let target = self.message.as_mut().expect("constructed message");
        let result = self.budget.event(A::DELETE_TIMEOUT, |time| {
            let deadline = time.deadline;
            self.adapter.save(time, target, || {
                let handoff = issue
                    .issue(deadline, None)
                    .map_err(|why| MailError::IssueRefused(why.code))?;
                issued = true;
                Ok(handoff)
            })
        });
        if !issued {
            let refusal =
                Self::message_error(&mut self.message, result.err().unwrap_or(MailError::Failed));
            return self.cleanup(refusal);
        }
        // Once issued, even a failed Save may have taken effect. Never delete.
        if result.is_err()
            || self
                .budget
                .event(Duration::ZERO, |time| self.adapter.id(time, target))
                .is_err()
        {
            Outcome::DraftUncertain
        } else {
            Outcome::Created
        }
    }
}

async fn create_draft(context: Context, draft: MailDraft, adapter: impl Adapter) -> Outcome {
    use std::sync::Arc;

    let Some(deadline) = context.deadline else {
        return Outcome::Refused("internal_error");
    };
    let context = Arc::new(context);
    let prepare_context = Arc::clone(&context);
    let work = Work::new(adapter, draft, deadline);
    let (work, sender_and_accounts) = match tokio::task::spawn_blocking(move || {
        let mut work = work;
        let prepared = work.resolve_sender(&prepare_context).and_then(|sender| {
            let accounts = work.construct(&prepare_context, &sender)?;
            Ok((sender, accounts))
        });
        (work, prepared)
    })
    .await
    {
        Ok(joined) => joined,
        // The blocking worker owned the message. A JoinError cannot establish
        // that Make was never issued or that delete-only cleanup ran.
        Err(_) => return Outcome::MailRefused(Refusal::possible_residual()),
    };
    let save = async {
        let (sender, accounts) = sender_and_accounts?;
        let cutoff = work.cutoff_for_cleanup();
        let mark = context
            .commit
            .mark(&context, cutoff, || sender.check(&accounts))
            .await?;
        let authorized = mark.recheck_grants(&context, cutoff).await?;
        Ok((sender, authorized))
    }
    .await;
    // Keep ownership of the one message while the arbiter can detach its route.
    // The context also keeps the agent's call counted as running until the
    // native work ends, even if the call has already answered `uncertain`.
    let worker_context = Arc::clone(&context);
    let worker = tokio::task::spawn_blocking(move || {
        let _context = worker_context;
        match save {
            Ok((sender, mark)) => work.save(&sender, mark),
            Err(refusal) => work.cleanup(refusal),
        }
    });
    let result = tokio::select! {
        biased;
        _ = context.handoff.unknown() => return Outcome::DraftUncertain,
        result = worker => result,
    };
    match result {
        _ if context.handoff.is_unknown() => Outcome::DraftUncertain,
        Ok(outcome) => outcome,
        Err(_) if context.terminal.witness.committed() => Outcome::DraftUncertain,
        Err(_) => Outcome::MailRefused(Refusal::possible_residual()),
    }
}

#[cfg(target_os = "macos")]
pub(super) async fn native_draft(context: Context, draft: MailDraft) -> Outcome {
    create_draft(context, draft, native::Native::default()).await
}

#[cfg(target_os = "macos")]
pub(super) async fn native_send(context: Context, draft: MailDraft) -> Outcome {
    send::run(context, draft, native::Native::default()).await
}

impl<A: Adapter> Work<A> {
    fn cutoff_for_cleanup(&self) -> Instant {
        let reserve = A::DELETE_TIMEOUT + DELETE_START_MARGIN;
        if self.budget.remaining <= reserve {
            Instant::now()
        } else {
            self.budget.cutoff(reserve)
        }
    }
}

#[cfg(test)]
mod remedy_tests {
    use super::*;

    #[test]
    fn an_automation_refusal_tells_the_person_where_to_allow_mail() {
        let reply = MailError::AutomationDenied.refusal().reply();
        assert_eq!(reply["outcome"], "automation_permission_required");
        let message = reply["message"].as_str().expect("a remedy message");
        assert_eq!(message, "Alfonso needs permission to control Mail. If macOS asks, choose Allow. Otherwise, check System Settings → Privacy & Security → Automation. If Mail is listed under Browser and Computer Use or ck-cerebellum, turn it on.");
    }
}
