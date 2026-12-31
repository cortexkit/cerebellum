//! Message construction and verification for one Mail invocation.
//!
//! Mail can't be made to forget an outgoing message: neither `delete` nor
//! closing it without saving works on macOS 27, and Mail saves it as a draft
//! within 30 seconds. So a command that gives up after Make removes nothing and
//! says that a draft may be left.

mod authority;
#[cfg(any(all(feature = "desk-probe", target_os = "macos"), all(test, unix)))]
pub mod desk;
mod kind;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
#[cfg_attr(
    not(all(mail_reviewed, not(test))),
    allow(dead_code, reason = "only a module with a Mail key restarts Mail")
)]
mod native_restart;
#[cfg(mail_address_reviewed)]
mod place;
#[cfg(all(mail_reviewed, any(test, target_os = "macos")))]
mod removal;
#[cfg(mail_address_reviewed)]
mod reply;
mod restart;
mod send;
#[cfg(any(app_commands_test_support, all(test, mail_reviewed)))]
pub(crate) mod tests;
mod text;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use cerebellum_ability::{
    app_command::{address_eq, address_parts, MailDraft},
    package::mail_address_texts::{DRAFT_MAY_BE_LEFT, NO_MORE_ANSWERS, NO_MORE_EMAILS},
};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::{
    email_rules::mail_threads::{Threads, BETWEEN_READINGS, RESTART_NEEDED},
    mail_handoffs::Token,
    mail_restart::UnderWay,
    mail_rule_save,
};

use super::{Context, Outcome};
pub(super) use authority::Bind;
pub(super) use authority::Commit;
#[cfg(all(test, any_app_commands_reviewed))]
pub(crate) use authority::TestChecks;
use kind::{Kind, NewEmail};
#[cfg(mail_address_reviewed)]
pub(crate) use reply::ReplyRequest;
pub(super) use restart::{add_restarted_first, AUTOMATION_TIME};
#[cfg(all(test, mail_reviewed))]
pub(crate) use send::sample_cards;
pub(super) use send::Services as SendServices;
pub(super) use text::Temporary;
use text::{hold, TextWait};

const ADAPTER_BUDGET: Duration = Duration::from_secs(31);
/// Event time for the sender, the subject and all recipients together, so that
/// 50 recipients can't add up to 50 times the limit of one event.
const FIELDS_TIMEOUT: Duration = Duration::from_secs(5);
// Leave time for the cutoff timer to wake and the blocking task to start.
const COMMIT_START_MARGIN: Duration = Duration::from_millis(400);
/// How long a Save or Send waits for another call that holds the permissions.
/// A call holds them while it reads or writes a small file.
const PERMISSIONS_WAIT: Duration = Duration::from_secs(1);

/// What the person asked for. It decides what a refusal says about the message
/// that is left behind.
#[derive(Clone, Copy)]
enum Command {
    CreateDraft,
    Send,
}

impl Command {
    fn left_behind(self) -> &'static str {
        match self {
            Self::CreateDraft => {
                "The draft wasn't finished. An incomplete one may be in Drafts in Apple Mail."
            }
            Self::Send => "No email was sent. A draft of it may be in Drafts in Apple Mail.",
        }
    }
}

pub(crate) fn residual_warning(sends: bool) -> &'static str {
    if sends {
        Command::Send
    } else {
        Command::CreateDraft
    }
    .left_behind()
}

const NOTE_NOT_WRITTEN: &str = "No draft was created and no email was sent in Apple Mail, because Alfonso couldn't save a file that it needs first. Try again. If that fails too, tell the person that the disk may be full.";
const NOT_CLEANED_UP: &str = "No draft was created and no email was sent in Apple Mail, because Alfonso couldn't make sure that Mail's list of signatures holds no text of an earlier email. Mail could have put that text into this email. Try again in a minute.";

/// Say that the text of the email may still be in the person's signatures under
/// the name `signature`, or without a name, that the text of an earlier one may.
/// `reply` belongs to a call that ended with `outcome`.
pub(super) fn add_text_may_remain(reply: &mut Value, outcome: &str, signature: Option<&str>) {
    let done = match outcome {
        "created" => "The draft was created. ",
        "sent" => "The email was sent. ",
        _ => "",
    };
    let message = reply["message"].as_str();
    let message = message.map(|message| format!("{message} "));
    let done = format!("{done}{}", message.unwrap_or_default());
    let left = match signature {
        Some(name) => format!("Its text may still be in Mail's list of signatures as “{name}”."),
        None => format!("The text of an earlier email may still be in Mail's list of signatures, under a name that begins with “{}”.", text::PREFIX.trim_end()),
    };
    reply["message"] = json!(format!("{done}{left} Alfonso removes it as soon as it can. Tell the person, who can also delete it in Mail's settings under Signatures."));
}

/// Say that Mail put `sender` into Cc or Bcc by itself. `reply` belongs to a call
/// that ended with `outcome`. The mark is part of the result, because a program
/// that calls the ability by its own name gets nothing else of the reply.
pub(super) fn add_copy(reply: &mut Value, outcome: &str, sender: &str) {
    let what = match outcome {
        "created" => "the draft also names",
        _ => "one also went to",
    };
    reply["result"]["copy_to_sender"] = json!(true);
    reply["message"] = json!(format!(
        "Mail's settings add a copy for the sender, so {what} {sender}."
    ));
}

pub(crate) struct Refusal {
    pub(super) code: &'static str,
    retryable: bool,
    /// The command whose outgoing message Mail may keep as a draft.
    residual: Option<Command>,
    cause: Option<&'static str>,
    from: Option<String>,
    /// The note about the temporary signature couldn't be written, so the
    /// command made nothing in Mail.
    note_not_written: bool,
    reason: Option<&'static str>,
    /// What the Fonso is told, if this kind of email has its own words for it.
    told: Option<&'static str>,
}

impl Refusal {
    fn new(code: &'static str) -> Self {
        Self {
            code,
            retryable: false,
            residual: None,
            cause: None,
            from: None,
            note_not_written: false,
            reason: None,
            told: None,
        }
    }

    fn deadline() -> Self {
        Self::new(crate::ability_grants::GuardRefusal::Deadline.code())
    }

    /// For a worker that ended without saying whether it had issued Make.
    fn possible_residual(command: Command) -> Self {
        Self {
            residual: Some(command),
            ..Self::new("mail_failed")
        }
    }

    /// A message whose content or signature isn't the one that was set.
    fn mismatch(cause: &'static str) -> Self {
        Self {
            cause: Some(cause),
            ..Self::new("content_mismatch")
        }
    }

    /// Only a restart of Mail lets it make emails for programs again.
    fn restart_needed() -> Self {
        Self {
            told: Some(NO_MORE_EMAILS),
            ..Self::new(RESTART_NEEDED)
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
        if let Some(reason) = self.reason {
            reply["reason"] = json!(reason);
        }
        if self.residual.is_none()
            && (self.retryable || matches!(self.code, "consent_unavailable" | "rules_unavailable"))
        {
            reply["retryable"] = json!(true);
        }
        if self.code == "rule_not_saved" {
            reply["message"] = json!(mail_rule_save::NOT_SAVED);
            if self.cause == Some("automation_permission_required") {
                reply["message"] = json!(format!(
                    "{} {}",
                    mail_rule_save::NOT_SAVED,
                    crate::email_rules::AUTOMATION_PERMISSION_REMEDY
                ));
            }
        } else if self.code == "save_unconfirmed" {
            reply["message"] = json!(mail_rule_save::UNCONFIRMED);
        } else if let Some(command) = self.residual {
            reply["residual_message"] = json!(true);
            reply["message"] = match self.told {
                // Mail went silent after it began the message, so the text of
                // this refusal, that nothing was drafted, isn't true.
                _ if self.code == RESTART_NEEDED => {
                    json!(format!("{} {NO_MORE_ANSWERS}", command.left_behind()))
                }
                Some(told) => json!(format!("{told} {DRAFT_MAY_BE_LEFT}")),
                None => json!(command.left_behind()),
            };
        } else if let Some(told) = self.told {
            reply["message"] = json!(told);
        } else if self.note_not_written {
            reply["message"] = json!(NOTE_NOT_WRITTEN);
        } else if self.code == "mail_failed" {
            reply["message"] = json!("No draft was created and no email was sent in Apple Mail.");
        } else if self.code == "automation_permission_required" {
            reply["message"] = json!(crate::email_rules::AUTOMATION_PERMISSION_REMEDY);
        }
        reply
    }

    pub(super) fn disclosure_sentence(&self) -> Option<&'static str> {
        match self.code {
            "rule_not_saved" => Some(mail_rule_save::NOT_SAVED),
            "save_unconfirmed" => Some(mail_rule_save::UNCONFIRMED),
            "mail_failed" if self.residual.is_none() => {
                Some("No draft was created and no email was sent in Apple Mail.")
            }
            _ => None,
        }
    }

    pub(super) fn residual_warning(&self) -> Option<&'static str> {
        self.residual.map(|command| command.left_behind())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MailError {
    NotRunning,
    IdentityChanged,
    Expired,
    BuildFailed,
    AutomationDenied,
    ObjectGone,
    /// No answer came in time.
    NotAnswered,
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
            Self::BuildFailed | Self::ObjectGone | Self::NotAnswered | Self::Failed => {
                "mail_failed"
            }
            Self::IssueRefused(code) => code,
        })
    }

    /// Whether Mail may have got the event all the same.
    fn may_have_issued(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::NotAnswered | Self::ObjectGone | Self::AutomationDenied
        )
    }

    /// Whether Mail may have got it. An event that macOS refused never reached Mail.
    fn may_have_arrived(self) -> bool {
        self.may_have_issued() && self != Self::AutomationDenied
    }
}

struct Account {
    id: String,
    enabled: bool,
    addresses: Vec<String>,
}

#[derive(Clone)]
struct Sender {
    account_id: String,
    address: String,
    inferred: bool,
    /// Whether the accounts read at the start allow a rule for this sender.
    can_have_rule: bool,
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
        let mut sender = Self {
            account_id: account.id.clone(),
            address: address.to_owned(),
            inferred: from.is_none(),
            can_have_rule: false,
        };
        sender.can_have_rule = sender.may_have_rule(accounts);
        Ok(sender)
    }

    /// Asked before the card's answer saves a rule.
    /// It is stricter than the one for a send: no other account may have the
    /// address, not even a disabled one.
    fn may_have_rule(&self, accounts: &[Account]) -> bool {
        let mut owners = accounts.iter().filter(|account| {
            let mut addresses = account.addresses.iter();
            addresses.any(|address| address_eq(&self.address, address))
        });
        let owner = owners.next();
        owner.is_some_and(|account| account.enabled && account.id == self.account_id)
            && owners.next().is_none()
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
    /// The addresses in Cc and Bcc. `None` when one of them can't be read.
    cc: Option<Vec<String>>,
    bcc: Option<Vec<String>>,
    attachment_count: u32,
    subject: String,
    /// None for a reply: Mail can show the quoted original there.
    content: Option<String>,
}

impl ReadBack {
    /// Whether Mail's settings added a copy for the sender. `None` when there is
    /// any other recipient in Cc or Bcc. Mail adds the sender at most once to
    /// each of them, so a second entry came from somewhere else.
    fn copy_to(&self, sender: &Sender) -> Option<bool> {
        let mut copied = false;
        for added in [&self.cc, &self.bcc] {
            match added.as_deref()? {
                [] => {}
                [address] if address_eq(address, &sender.address) => copied = true,
                _ => return None,
            }
        }
        Some(copied)
    }

    /// Whether this is the message that was asked for, and if so, whether the
    /// sender gets a copy of it.
    fn compare(&self, sender: &Sender, draft: &MailDraft) -> Result<bool, Refusal> {
        let copied = self.copy_to(sender);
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
        } else if copied.is_none() {
            "cc_bcc"
        } else if self.subject != draft.subject() {
            "subject"
        } else if self.attachment_count != 0
            || self
                .content
                .as_ref()
                .is_some_and(|content| !content.is_empty())
        {
            // The text is in the message's signature, which isn't part of its
            // content. Anything in the content came from somewhere else.
            "content"
        } else {
            return Ok(copied.unwrap_or_default());
        };
        Err(Refusal::mismatch(cause))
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

/// What tells whose draft a message in Mail's drafts is.
#[cfg(mail_address_reviewed)]
struct DraftHead {
    subject: String,
    to: Vec<String>,
}

enum Set<'a> {
    Sender(&'a str),
    Subject(&'a str),
    Recipient(&'a str),
}

trait Adapter: Send + 'static {
    type Message: Send;
    const MAKE_TIMEOUT: Duration;
    /// One event without a limit of its own.
    const EVENT_TIMEOUT: Duration;
    const READ_BACK_TIMEOUT: Duration;
    const ACCOUNTS_TIMEOUT: Duration;
    /// The Save or Send that carries out what the person allowed.
    const COMMIT_TIMEOUT: Duration;

    /// Held from before the save of a rule and the clean-up of old temporary signatures until this
    /// call's own is deleted and Mail was asked again, and while they are
    /// removed outside a call. Everything that uses the same Mail shares it.
    fn text_lock(&self) -> Arc<Mutex<()>>;
    /// Of the Mail process that this adapter talks to. This sends Mail nothing.
    /// `None` when it can't be read. `deadline` is for finding the process and
    /// for asking again when the kernel refuses.
    fn worker_threads(&mut self, deadline: Instant) -> Option<Threads>;
    /// Forget the Mail process that this adapter talks to and look for the one
    /// that runs now. Only for a Mail that was restarted before anything was
    /// made in it: every other change of the process has to stop the call.
    fn rebind(&mut self);
    /// The run of Mail that the events of this adapter go to. `None` before the
    /// first one.
    #[cfg(all(mail_reviewed, any(test, target_os = "macos")))]
    fn run(&self) -> Option<crate::mail_leftovers::Run>;
    fn accounts(&mut self, time: &mut Window) -> Result<Vec<Account>, MailError>;
    fn make(&mut self, time: &mut Window) -> Result<Self::Message, MailError>;
    /// Make the reply to the received mail that Mail gave this number. Mail sets
    /// its recipient, and a sender and a subject of its own.
    #[cfg(mail_address_reviewed)]
    fn reply(&mut self, time: &mut Window, original: u64) -> Result<Self::Message, MailError>;
    /// Mail's number of every message in the drafts of all accounts.
    #[cfg(mail_address_reviewed)]
    fn drafts(&mut self, time: &mut Window) -> Result<Vec<i32>, MailError>;
    #[cfg(mail_address_reviewed)]
    fn draft_head(&mut self, time: &mut Window, number: i32) -> Result<DraftHead, MailError>;
    /// The text that the draft with this number shows, with the original email
    /// that Mail quotes in a reply.
    #[cfg(mail_address_reviewed)]
    fn draft_text(&mut self, time: &mut Window, number: i32) -> Result<String, MailError>;
    fn set(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        field: Set<'_>,
    ) -> Result<(), MailError>;
    fn signature_names(&mut self, time: &mut Window) -> Result<Vec<String>, MailError>;
    fn make_signature(
        &mut self,
        time: &mut Window,
        name: &str,
        text: &str,
    ) -> Result<(), MailError>;
    fn signature_text(&mut self, time: &mut Window, name: &str) -> Result<String, MailError>;
    fn delete_signature(&mut self, time: &mut Window, name: &str) -> Result<(), MailError>;
    fn set_message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        name: &str,
    ) -> Result<(), MailError>;
    /// The name of the message's signature, or `None` when it has none.
    fn message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<Option<String>, MailError>;
    fn read_back(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<ReadBack, MailError>;
    /// Save a message that is about to be sent.
    fn save_before_send(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<(), MailError>;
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

    /// The refusal for an event that failed with `error`.
    fn refusal(&mut self, deadline: Instant, error: MailError) -> Refusal {
        self.restart_needed(deadline, error)
            .unwrap_or_else(|| error.refusal())
    }

    /// A refusal only if Mail is silent because it answers no program any more.
    fn restart_needed(&mut self, deadline: Instant, error: MailError) -> Option<Refusal> {
        let silent = error == MailError::NotAnswered
            && self.worker_threads(deadline).is_some_and(Threads::used_up);
        silent.then(Refusal::restart_needed)
    }
}

struct Window {
    deadline: Instant,
    budget: Duration,
    spent: Duration,
    /// The adapter's own words for the last failure, which the attended
    /// programs report.
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    detail: Option<String>,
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
        run: impl FnOnce(&mut Window) -> Result<T, MailError>,
    ) -> Result<T, MailError> {
        let mut everything = self.remaining;
        self.event_in(&mut everything, Duration::ZERO, run)
    }

    /// One event of a group that shares the event time `left`. `reserve` is
    /// kept for a later event.
    fn event_in<T>(
        &mut self,
        left: &mut Duration,
        reserve: Duration,
        run: impl FnOnce(&mut Window) -> Result<T, MailError>,
    ) -> Result<T, MailError> {
        let budget = self.available(reserve).min(left.saturating_sub(reserve));
        if budget.is_zero() {
            return Err(MailError::Expired);
        }
        let mut window = Window {
            deadline: self.cutoff(reserve),
            budget,
            spent: Duration::ZERO,
            #[cfg(all(feature = "desk-probe", target_os = "macos"))]
            detail: None,
        };
        let result = run(&mut window);
        self.remaining = self.remaining.saturating_sub(window.spent);
        *left = left.saturating_sub(window.spent);
        result
    }
}

struct Work<A: Adapter, K = NewEmail> {
    kind: K,
    adapter: A,
    budget: Budget,
    draft: MailDraft,
    command: Command,
    /// Whether Mail may have got the event that makes the message.
    make_issued: bool,
    message: Option<A::Message>,
    temporary: Arc<Temporary>,
    /// How many runs of Mail had ended when this looked for Mail.
    runs_seen: u64,
    /// Mail was at its limit before the person was asked, and could be restarted.
    restart_expected: bool,
    /// While this exists Mail isn't restarted.
    under_way: Option<UnderWay>,
    /// Whether the message had a copy for the sender when it was read back last.
    copied: bool,
}

impl<A: Adapter> Work<A> {
    fn new(
        adapter: A,
        draft: MailDraft,
        command: Command,
        deadline: Instant,
        temporary: Arc<Temporary>,
    ) -> Self {
        Self::of_kind(NewEmail, adapter, draft, command, deadline, temporary)
    }
}

impl<A: Adapter, K: Kind> Work<A, K> {
    /// The event time for one command.
    const BUDGET: Duration = ADAPTER_BUDGET.saturating_add(K::OWN_EVENTS_TIMEOUT);

    fn of_kind(
        kind: K,
        adapter: A,
        draft: MailDraft,
        command: Command,
        deadline: Instant,
        temporary: Arc<Temporary>,
    ) -> Self {
        Self {
            kind,
            adapter,
            budget: Budget {
                deadline,
                remaining: Self::BUDGET,
            },
            draft,
            command,
            make_issued: false,
            message: None,
            temporary,
            runs_seen: 0,
            restart_expected: false,
            under_way: None,
            copied: false,
        }
    }

    fn resolve_sender(&mut self, context: &Context) -> Result<Sender, Refusal> {
        context.check_pre_make()?;
        self.runs_seen = context.restarts.ended_runs();
        if let Err(refusal) = self.check_can_make() {
            if !self.may_restart(context, &refusal) {
                return Err(refusal);
            }
        }
        context.check_question(self.make_cutoff(), false)?;
        let accounts = self
            .budget
            .event(|time| self.adapter.accounts(time))
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?;
        Sender::resolve(&accounts, self.draft.from())
    }

    /// Refuse while Mail can't make many more messages for programs.
    ///
    /// Asked before the person is asked about an email, and again by the call
    /// that has its turn to make one, because a card can be open for half an
    /// hour and other programs make messages, too. A message that is refused
    /// here would bring Mail nearer to answering no program at all.
    fn check_can_make(&mut self) -> Result<(), Refusal> {
        if !self.nearly_used_up() {
            return Ok(());
        }
        if self.budget.available(Duration::ZERO) <= BETWEEN_READINGS {
            return Err(Refusal::new("expired"));
        }
        // This runs on a thread for blocking work. The wait counts as event time,
        // which the reserves for the events after it rely on.
        std::thread::sleep(BETWEEN_READINGS);
        self.budget.remaining = self.budget.remaining.saturating_sub(BETWEEN_READINGS);
        if self.nearly_used_up() {
            Err(Refusal::restart_needed())
        } else {
            Ok(())
        }
    }

    fn nearly_used_up(&mut self) -> bool {
        self.adapter
            .worker_threads(self.budget.deadline)
            .is_some_and(Threads::nearly_used_up)
    }

    /// `before_make` runs once no other call or try uses Mail's signatures. Only
    /// after it has succeeded is anything written in Mail. It has to ask
    /// [`Self::check_can_make`], and before it saves anything itself.
    fn construct(
        &mut self,
        context: &Context,
        sender: &Sender,
        wait: &TextWait,
        before_make: impl FnOnce(&mut Self) -> Result<(), Refusal>,
    ) -> Result<Vec<Account>, Refusal> {
        let before_make = |work: &mut Self| {
            work.under_way = Some(context.restarts.under_way());
            work.follow_restart(context, sender)?;
            before_make(work)
        };
        let made = self.make_and_set(Some(context), wait, sender, before_make);
        if !self.make_issued {
            self.under_way = None;
        }
        made?;
        context.check_question(self.commit_cutoff(), false)?;
        self.read_back(sender)?;
        context.check_question(self.commit_cutoff(), false)?;
        self.reread_accounts()
    }

    /// Mail may give a new message any signature of the list by itself, and the
    /// text of a signature stays in the message when the signature is deleted.
    /// So one call at a time goes from the clean-up of old temporary signatures
    /// to the deletion of its own, and it makes the message only when the list
    /// holds no text of another email.
    fn make_and_set(
        &mut self,
        // The separately built desk probe already owns its test messages.
        // Ability requests always supply their admitted Context.
        context: Option<&Context>,
        wait: &TextWait,
        sender: &Sender,
        before_make: impl FnOnce(&mut Self) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let make_cutoff = self.make_cutoff();
        // A slow first answer must not take Mail's text lock away from another call.
        if let Some(context) = context {
            tokio::runtime::Handle::current().block_on(context.prepare_mail(
                make_cutoff,
                true,
                false,
            ))?;
        }
        let lock = self.adapter.text_lock();
        let check_running = || context.map_or(Ok(()), Context::check_pre_make);
        let _held = hold(&lock, make_cutoff, &|| {
            check_running()?;
            context.map_or(Ok(()), |context| context.check_question(make_cutoff, false))
        })?;
        let check_before_make = || {
            check_running()?;
            context.map_or(Ok(()), |context| wait.check(context, make_cutoff))
        };
        check_before_make()?;
        if context.is_some_and(|context| !context.activity.take_over()) {
            return Err(Refusal::new("cancelled"));
        }
        before_make(self)?;
        // Before the message is made, because Mail can't be made to forget it.
        let expected = self.temporary.leftovers.expect().map_err(|_| Refusal {
            note_not_written: true,
            ..Refusal::new("mail_failed")
        })?;
        // The disk may have been slow.
        check_before_make()?;
        self.check_time_for_make()?;
        self.delete_leftovers(&check_before_make)?;
        self.kind
            .before_make(&mut self.adapter, &mut self.budget, &check_before_make)?;
        check_before_make()?;
        self.check_time_for_make()?;
        let reserved = context
            .map(|context| context.reserve_make(make_cutoff))
            .transpose()?
            .flatten();
        let made = self
            .budget
            .event(|time| self.kind.make(&mut self.adapter, time));
        if let Some(context) = context {
            context.native_returned(reserved);
        }
        self.make_issued = made
            .as_ref()
            .err()
            .is_none_or(|error| error.may_have_arrived());
        if !self.make_issued {
            if let Some(context) = context {
                context.terminal.mail_make_did_not_reach();
            }
        }
        self.message =
            Some(made.map_err(|error| self.adapter.refusal(self.budget.deadline, error))?);
        let recipients = K::ADDS_RECIPIENTS.then(|| self.draft.to());
        let fields = [
            Set::Sender(&sender.address),
            Set::Subject(self.draft.subject()),
        ]
        .into_iter()
        .chain(
            recipients
                .into_iter()
                .flatten()
                .map(|address| Set::Recipient(address)),
        );
        let mut left = FIELDS_TIMEOUT;
        let cutoff = self.commit_cutoff();
        let check_before_write = || context.map_or(Ok(()), |context| wait.check(context, cutoff));
        for field in fields {
            check_before_write()?;
            let target = self.message.as_mut().expect("constructed message");
            self.budget
                .event_in(&mut left, Duration::ZERO, |time| {
                    self.adapter.set(time, target, field)
                })
                .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?;
        }
        // After the sender, because Mail may put in the signature of the
        // sender's account when the sender changes.
        self.put_text(expected, &check_before_write, &|| {
            context.map_or(Ok(()), |context| context.check_local_before(cutoff))
        })
    }

    /// When this ends, too little time is left for making the message.
    fn make_cutoff(&self) -> Instant {
        self.budget.cutoff(Self::COMMIT_RESERVE + A::MAKE_TIMEOUT)
    }

    /// A Make that is stopped early would leave a draft for nothing.
    fn check_time_for_make(&self) -> Result<(), Refusal> {
        if self.budget.available(Self::COMMIT_RESERVE) > A::MAKE_TIMEOUT {
            Ok(())
        } else {
            Err(Refusal::new("expired"))
        }
    }

    fn reread_accounts(&mut self) -> Result<Vec<Account>, Refusal> {
        self.budget
            .event(|time| self.adapter.accounts(time))
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))
    }

    fn read_back(&mut self, sender: &Sender) -> Result<(), Refusal> {
        let target = self.message.as_mut().expect("constructed message");
        self.copied = self
            .budget
            .event(|time| self.adapter.read_back(time, target))
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))?
            .compare(sender, &self.draft)?;
        Ok(())
    }

    /// `done`, and that the sender has a copy if the last look at the message
    /// showed one.
    fn with_copy(&self, done: Outcome, sender: &Sender) -> Outcome {
        if self.copied {
            Outcome::Copied {
                outcome: Box::new(done),
                sender: sender.address.clone(),
            }
        } else {
            done
        }
    }

    /// The last look at the message before the committed Save or Send. The
    /// signature comes last, because Mail may change it by itself.
    ///
    /// Only the desk check, which owns its test messages, has no `context`.
    fn check_before_commit(
        &mut self,
        context: Option<&Context>,
        sender: &Sender,
    ) -> Result<(), Refusal> {
        let allowed =
            |cutoff| context.map_or(Ok(()), |context| context.check_question(cutoff, true));
        allowed(self.commit_cutoff())?;
        self.read_back(sender)?;
        allowed(self.commit_cutoff())?;
        self.check_signature()
    }

    /// End the command without its effect. After Make, Mail keeps the message
    /// as a draft, so the refusal says so.
    fn give_up(&self, refusal: Refusal) -> Outcome {
        Outcome::MailRefused(Refusal {
            residual: self.make_issued.then_some(self.command),
            ..refusal
        })
    }

    fn save(
        mut self,
        context: &Context,
        sender: &Sender,
        mark: authority::AuthorizedCommit,
    ) -> Outcome {
        if let Err(refusal) = self.check_before_commit(Some(context), sender) {
            return self.give_up(refusal);
        }
        let issue = match tokio::runtime::Handle::current()
            .block_on(mark.prepare_issue(self.commit_cutoff()))
        {
            Ok(issue) => issue,
            Err(refusal) => return self.give_up(refusal),
        };
        let mut begun = None;
        let mut reserved = None;
        let mut refused = None;
        let target = self.message.as_mut().expect("constructed message");
        let result = self.budget.event(|time| {
            let deadline = time.deadline;
            let wait = Self::permissions_wait(time);
            self.adapter.save(time, target, || {
                let (handoff, action, reservation) = issue
                    .issue(deadline, wait, None, || Ok(()))
                    .map_err(|why| {
                    let code = why.code;
                    refused = Some(why);
                    MailError::IssueRefused(code)
                })?;
                begun = Some(action);
                reserved = reservation;
                Ok(handoff)
            })
        });
        let Some(begun) = begun else {
            return self.give_up(
                refused.unwrap_or_else(|| result.err().unwrap_or(MailError::Failed).refusal()),
            );
        };
        // Once issued, even a failed Save may have taken effect.
        let outcome = if result.is_err()
            || self
                .budget
                .event(|time| self.adapter.id(time, target))
                .is_err()
        {
            Outcome::DraftUncertain
        } else {
            self.with_copy(Outcome::Created, sender)
        };
        context.native_returned(reserved);
        begun.end(cerebellum_core::activity::Code::new(outcome.code()));
        outcome
    }

    const COMMIT_RESERVE: Duration = A::COMMIT_TIMEOUT.saturating_add(COMMIT_START_MARGIN);

    /// How long the committed Save or Send may wait for the permissions and still
    /// have the whole time of its event.
    fn permissions_wait(time: &Window) -> Duration {
        let spare = time.budget.saturating_sub(A::COMMIT_TIMEOUT);
        spare.min(PERMISSIONS_WAIT)
    }

    /// When the checks before the committed Save or Send must have ended, so
    /// that the event still gets its whole time.
    fn commit_cutoff(&self) -> Instant {
        if self.budget.remaining <= Self::COMMIT_RESERVE {
            Instant::now()
        } else {
            self.budget.cutoff(Self::COMMIT_RESERVE)
        }
    }
}

async fn create_draft<A: Adapter>(context: Context, draft: MailDraft, adapter: A) -> Outcome {
    let Some(deadline) = context.deadline else {
        return Outcome::Refused("internal_error");
    };
    let context = Arc::new(context);
    let restarts = Arc::clone(&context.restarts);
    let created = match restart::wait_for_running::<A, NewEmail>(&context, deadline).await {
        Ok(()) => create_when_ready(context, deadline, draft, adapter).await,
        Err(refusal) => Outcome::MailRefused(refusal),
    };
    restart::at_the_end(created, &restarts)
}

async fn create_when_ready(
    context: Arc<Context>,
    deadline: Instant,
    draft: MailDraft,
    adapter: impl Adapter,
) -> Outcome {
    let prepare_context = Arc::clone(&context);
    let temporary = Arc::clone(&context.temporary);
    let work = Work::new(adapter, draft, Command::CreateDraft, deadline, temporary);
    let (work, sender_and_accounts) = match tokio::task::spawn_blocking(move || {
        let mut work = work;
        let prepared = work.resolve_sender(&prepare_context).and_then(|sender| {
            let accounts = work.construct(
                &prepare_context,
                &sender,
                &TextWait::default(),
                Work::check_can_make,
            )?;
            Ok((sender, accounts))
        });
        (work, prepared)
    })
    .await
    {
        Ok(joined) => joined,
        // The blocking worker owned the message. A JoinError cannot establish
        // that Make was never issued.
        Err(_) => {
            return Outcome::MailRefused(Refusal::possible_residual(Command::CreateDraft));
        }
    };
    let save = async {
        let (sender, accounts) = sender_and_accounts?;
        let cutoff = work.commit_cutoff();
        let mark = context
            .commit
            .mark(&context, cutoff, || sender.check(&accounts))
            .await?;
        let authorized = mark.recheck_grants(&context, cutoff).await?;
        Ok((sender, authorized))
    }
    .await;
    let (sender, mark) = match save {
        Ok(authorized) => authorized,
        Err(refusal) => return work.give_up(refusal),
    };
    // Keep ownership of the one message while the arbiter can detach its route.
    // The context also keeps the agent's call counted as running until the
    // native work ends, even if the call has already answered `uncertain`.
    let worker_context = Arc::clone(&context);
    let worker = tokio::task::spawn_blocking(move || work.save(&worker_context, &sender, mark));
    let result = tokio::select! {
        biased;
        _ = context.handoff.unknown() => return Outcome::DraftUncertain,
        result = worker => result,
    };
    match result {
        _ if context.handoff.is_unknown() => Outcome::DraftUncertain,
        Ok(outcome) => outcome,
        Err(_) if context.terminal.witness().committed() => Outcome::DraftUncertain,
        Err(_) => Outcome::MailRefused(Refusal::possible_residual(Command::CreateDraft)),
    }
}

impl Context {
    /// Whether macOS may ask the person if this program may control Mail. Nobody
    /// waits for the call of an automation, and maybe nobody is there. The refusal
    /// that it gets instead says where the person can allow it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "only macOS asks"))]
    pub(crate) fn macos_may_ask(&self) -> bool {
        self.automation_end.is_none()
    }

    #[cfg(target_os = "macos")]
    fn native(&self) -> native::Native {
        native::Native::which_may_ask(self.macos_may_ask())
    }
}

#[cfg(target_os = "macos")]
pub(super) async fn native_draft(context: Context, draft: MailDraft) -> Outcome {
    let mail = context.native();
    create_draft(context, draft, mail).await
}

#[cfg(target_os = "macos")]
pub(super) async fn native_send(context: Context, draft: MailDraft) -> Outcome {
    let mail = context.native();
    send::run(context, draft, mail).await
}

#[cfg(all(target_os = "macos", mail_address_reviewed))]
pub(super) async fn native_reply(context: Context, request: ReplyRequest) -> Outcome {
    let mail = context.native();
    send::run(context, request, mail).await
}

/// Remove what an earlier run of the module left in Mail's list of signatures,
/// and have it done after calls and withdrawals from now on. As long as
/// something may be left, this goes on until Mail is open and names none.
#[cfg(all(target_os = "macos", mail_reviewed, not(test)))]
pub(crate) fn remove_leftovers_at_start(leftovers: &Arc<crate::mail_leftovers::Leftovers>) {
    leftovers.connect(Arc::new(|leftovers, named_none| {
        // Nobody asked for this try, so macOS must not ask the person anything.
        let mut mail = native::Native::never_asking();
        removal::remove_leftovers(&mut mail, leftovers, named_none)
    }));
    leftovers.try_now();
}

/// Let the Mail commands restart Mail from now on, and open it if an earlier run
/// of the module closed it and stopped before it was open again.
#[cfg(all(target_os = "macos", mail_reviewed, not(test)))]
pub(crate) fn connect_restarts(
    restarts: &Arc<crate::mail_restart::MailRestarts>,
    activity: &cerebellum_core::activity::ActivityLog,
) {
    restarts.connect(
        Arc::new(native_restart::NativeMail::default()),
        activity.clone(),
    );
    restarts.resume();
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
