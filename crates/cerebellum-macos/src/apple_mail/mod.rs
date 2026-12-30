//! Native, synchronous Apple Events for one running Mail process. These calls
//! belong on a blocking worker. The caller owns consent, the comparison of what
//! was read, the temporary signature and the decision to save or send.

mod assigned_accounts;
mod drafts;
mod inbox;
#[cfg(feature = "desk-probe")]
pub mod inbox_probe;
mod native;
#[cfg(feature = "desk-probe")]
pub mod reply_probe;
mod restart;
mod wire;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSString};

pub use crate::worker_threads::{WorkerThreads, LONGEST_READING};
pub use assigned_accounts::{
    AccountKind, AccountProperty, AssignedAccount, AssignedAccountInventory, AssignedAccountsError,
};
pub use inbox::{ReceivedField, ReceivedValue};
use native::{Code, Desc, Ticks, DIRECT};
pub use restart::{open_in_background, MailContents, CONTENTS_TIMEOUT};

const BUNDLE: &str = "com.apple.mail";
const REQUIREMENT: &str = "identifier \"com.apple.mail\" and anchor apple";

/// Maximum cumulative event time for one account reading, regardless of account count.
pub const ACCOUNTS_TIMEOUT: Duration = Duration::from_secs(2);
/// Maximum cumulative event time for one message read-back: seven reads, and one
/// more each for Cc and Bcc if the message has such recipients.
pub const READ_BACK_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for one read or write that has no limit of its own. Mail answers in
/// a few milliseconds, but slowly on a busy computer, and a call that stops
/// after Make leaves a draft behind.
pub const EVENT_TIMEOUT: Duration = Duration::from_secs(1);
/// Make took 0.5 to 1.3 s in a running Mail and 3.1 s in one just started. A
/// reply took up to 1.6 s in a running one.
pub const MAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// For the Save and Send that carry out what the person allowed. They stay
/// short, because a withdrawal of the permission waits for them.
pub const SAVE_TIMEOUT: Duration = Duration::from_millis(600);
pub const SEND_TIMEOUT: Duration = Duration::from_millis(600);

/// Transport and reply failures may follow an issued event. `ObjectGone` also
/// covers a handle closed by an earlier reply. For Save and Send,
/// the issue notification is the evidence that the final event was attempted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailError {
    NotRunning,
    IdentityChanged,
    Expired,
    BuildFailed,
    Transport(i32),
    Reply(i32),
    BadReply,
    ObjectGone,
    IssueRefused,
    /// This program never opened Mail events. No event was issued.
    EventsClosed,
}

/// Whether [`open_events_for_module`] has an effect in this build. It is false
/// when the build also contains tests, because Cargo then gives every target,
/// the module's own binary included, the `test-support` feature.
pub const MODULE_CAN_SEND: bool = cfg!(not(any(test, feature = "test-support")));

/// Let this process send Mail events. Only the module's production entry calls
/// this. Every process starts with them closed.
pub fn open_events_for_module() {
    if MODULE_CAN_SEND {
        native::open_events();
    }
}

/// Let this process send Mail events from an attended desk program: the draft
/// check or the probe that measures the inbox and replies. Both are Cargo
/// examples and so are built with the test features. Their callers have checked
/// that the person approved the run, and the measuring probe also that it runs
/// in a virtual machine.
#[cfg(feature = "desk-probe")]
pub fn open_events_for_attended_check() {
    native::open_events();
}

/// Event time available to an adapter operation. The caller supplies its
/// absolute cutoff and the remaining budget *after* reserving any time that a
/// later event needs.
/// Only time spent in the event send and reply wait is charged.
pub struct EventWindow {
    deadline: Instant,
    budget: Duration,
    spent: Duration,
}

impl EventWindow {
    pub fn new(deadline: Instant, remaining: Duration) -> Self {
        Self {
            deadline,
            budget: remaining,
            spent: Duration::ZERO,
        }
    }

    pub fn remaining(&self) -> Duration {
        self.budget.saturating_sub(self.spent)
    }

    pub fn spent(&self) -> Duration {
        self.spent
    }

    fn available(&self) -> Duration {
        self.remaining()
            .min(self.deadline.saturating_duration_since(Instant::now()))
    }
}

pub struct MailAccount {
    pub id: String,
    pub enabled: bool,
    pub addresses: Vec<String>,
}

pub struct ReadBack {
    pub sender: String,
    pub to: Vec<String>,
    /// The addresses in Cc and Bcc, empty when there are none. `None` when there
    /// are some and Mail didn't give the address of each one.
    pub cc: Option<Vec<String>>,
    pub bcc: Option<Vec<String>>,
    pub attachment_count: u32,
    pub subject: String,
    /// None for a reply. Mail can show the quoted original there, so it proves
    /// nothing about the text, and it can be very long.
    pub content: Option<String>,
}

/// A process generation, selected and authenticated without opening or activating Mail.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct MailProcess {
    pid: i32,
    started: u64,
    may_ask: bool,
}

/// The root outgoing-message specifier by unique id that Mail answered with.
/// Only `make` and `reply` can produce this handle; a caller cannot construct a
/// target from an arbitrary id, such as that of a message the person is writing.
pub struct OutgoingMessage {
    process: MailProcess,
    id: i32,
    is_reply: bool,
    gone: bool,
}

impl MailProcess {
    pub fn running(deadline: Instant) -> Result<Self, MailError> {
        if !native::events_open() {
            return Err(MailError::EventsClosed);
        }
        if Instant::now() >= deadline {
            return Err(MailError::Expired);
        }
        let pid = running_pid()?.ok_or(MailError::NotRunning)?;
        let started =
            crate::process_start_time_micros(pid as u32).ok_or(MailError::IdentityChanged)?;
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(1));
        if timeout.is_zero() {
            return Err(MailError::Expired);
        }
        if !matches!(
            crate::code_satisfies_requirement(pid as u32, REQUIREMENT, timeout),
            Ok(crate::RequirementCheck::Satisfied)
        ) {
            return Err(MailError::IdentityChanged);
        }
        let process = Self {
            pid,
            started,
            may_ask: true,
        };
        process.same_process()?;
        Ok(process)
    }

    /// The same process for work that the person isn't waiting for. When macOS
    /// would have to ask them whether this program may control Mail, it refuses
    /// the event instead.
    pub fn never_asking(self) -> Self {
        Self {
            may_ask: false,
            ..self
        }
    }

    /// Reads the worker threads of this process, and of no other that is Mail
    /// now. This sends Mail nothing, so it also works while Mail answers nobody.
    /// Blocks while the kernel refuses, until `deadline` and for
    /// [`LONGEST_READING`] at most.
    pub fn worker_threads(&self, deadline: Instant) -> Option<WorkerThreads> {
        crate::worker_threads::worker_threads(self.pid as u32, self.started, deadline)
    }

    fn same_process(&self) -> Result<(), MailError> {
        if running_pid()? != Some(self.pid)
            || crate::process_start_time_micros(self.pid as u32) != Some(self.started)
        {
            return Err(MailError::IdentityChanged);
        }
        Ok(())
    }

    /// There is no message-free default-sender property in Mail's dictionary.
    /// Do not create a message to guess it or substitute the first account.
    pub fn default_sender(&self) -> Option<String> {
        None
    }

    /// Read only the id, enabled flag and configured addresses. After the id
    /// list, each property read uses the id, so a reordered account list cannot
    /// pair the address of one account with the id of another.
    pub fn accounts(&self, window: &mut EventWindow) -> Result<Vec<MailAccount>, MailError> {
        let mut scan = EventWindow::new(window.deadline, window.remaining().min(ACCOUNTS_TIMEOUT));
        let result = self.read_accounts(&mut scan);
        window.spent += scan.spent;
        result
    }

    fn read_accounts(&self, window: &mut EventWindow) -> Result<Vec<MailAccount>, MailError> {
        let ids = self.read_account_property(
            window,
            || wire::all(wire::root()?, wire::ACCOUNT),
            wire::ID,
        )?;
        let ids = wire::text_list(&ids).ok_or(MailError::BadReply)?;
        let mut seen = HashSet::new();
        if ids.iter().any(|id| id.is_empty() || !seen.insert(id)) {
            return Err(MailError::BadReply);
        }
        ids.into_iter()
            .map(|id| {
                let enabled = self
                    .read_account_property(window, || wire::account(&id), wire::ENABLED)?
                    .as_bool()
                    .ok_or(MailError::BadReply)?;
                let addresses =
                    self.read_account_property(window, || wire::account(&id), wire::ADDRESSES)?;
                let addresses = wire::text_list(&addresses).ok_or(MailError::BadReply)?;
                Ok(MailAccount {
                    id,
                    enabled,
                    addresses,
                })
            })
            .collect()
    }

    fn read_account_property(
        &self,
        window: &mut EventWindow,
        container: impl FnOnce() -> Result<Desc, i32>,
        field: Code,
    ) -> Result<Desc, MailError> {
        let event = (|| wire::read(self.pid, wire::property(container()?, field)?))();
        let reply = self.exchange(window, EVENT_TIMEOUT, false, event, || Ok(|| Ok(())))?;
        direct(&reply)
    }

    /// Issue a hidden Make, but only with its full timeout still available. A
    /// lost or invalid Make reply yields no handle, but Mail may have made the
    /// message, and it saves every open message as a draft within 30 seconds.
    pub fn make(&self, window: &mut EventWindow) -> Result<OutgoingMessage, MailError> {
        self.make_with(window, wire::make(self.pid), false)
    }

    /// Issue a Reply to the sender of the received mail with this number, with
    /// no window for it. Everything said at [`Self::make`] holds here too. Mail
    /// sets the recipient, a sender and a subject of its own.
    pub fn reply(
        &self,
        window: &mut EventWindow,
        original: i32,
    ) -> Result<OutgoingMessage, MailError> {
        self.make_with(window, inbox::reply_event(self.pid, original), true)
    }

    fn make_with(
        &self,
        window: &mut EventWindow,
        event: Result<Desc, i32>,
        is_reply: bool,
    ) -> Result<OutgoingMessage, MailError> {
        let reply = self.exchange(window, MAKE_TIMEOUT, true, event, || Ok(|| Ok(())))?;
        let id = wire::made_message(&reply).ok_or(MailError::BadReply)?;
        Ok(OutgoingMessage {
            process: *self,
            id,
            is_reply,
            gone: false,
        })
    }

    pub fn set_sender(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        sender: &str,
    ) -> Result<(), MailError> {
        self.set_text(message, window, wire::SENDER, sender)
    }

    pub fn set_subject(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        subject: &str,
    ) -> Result<(), MailError> {
        self.set_text(message, window, wire::SUBJECT, subject)
    }

    fn set_text(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        field: Code,
        value: &str,
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::set_text(self.pid, id, field, value),
            || Ok(|| Ok(())),
        )
        .map(drop)
    }

    pub fn add_to(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        address: &str,
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::add_to(self.pid, id, address),
            || Ok(|| Ok(())),
        )
        .map(drop)
    }

    /// The names of the person's signatures. Mail may list several with one name.
    pub fn signature_names(&self, window: &mut EventWindow) -> Result<Vec<String>, MailError> {
        let names = (|| {
            let every = wire::all(wire::root()?, wire::SIGNATURE)?;
            wire::read(self.pid, wire::property(every, wire::NAME)?)
        })();
        wire::texts_of_every(self.plain_exchange(window, names))
    }

    /// Add a signature to the person's list. The reply isn't used: a signature
    /// is only ever addressed by its name.
    pub fn make_signature(
        &self,
        window: &mut EventWindow,
        name: &str,
        content: &str,
    ) -> Result<(), MailError> {
        self.plain_exchange(window, wire::make_signature(self.pid, name, content))
            .map(drop)
    }

    pub fn signature_content(
        &self,
        window: &mut EventWindow,
        name: &str,
    ) -> Result<String, MailError> {
        let content = (|| {
            wire::read(
                self.pid,
                wire::property(wire::signature(name)?, wire::CONTENT)?,
            )
        })();
        let reply = self.plain_exchange(window, content)?;
        direct(&reply)?.as_text().ok_or(MailError::BadReply)
    }

    pub fn delete_signature(&self, window: &mut EventWindow, name: &str) -> Result<(), MailError> {
        self.plain_exchange(window, wire::delete_signature(self.pid, name))
            .map(drop)
    }

    /// Give the message this signature. Mail copies its text into the message,
    /// where it stays when the signature is deleted.
    pub fn set_message_signature(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        name: &str,
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::set_message_signature(self.pid, id, name),
            || Ok(|| Ok(())),
        )
        .map(drop)
    }

    /// The name of the message's signature, or `None` when it has none. Mail
    /// may answer the question about a signature that isn't there with an empty
    /// value, or say that it can't find the object. It says the same when the
    /// message is gone, so the message's id is asked for then.
    pub fn message_signature_name(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<Option<String>, MailError> {
        if message.gone {
            return Err(MailError::ObjectGone);
        }
        let mut reads = EventWindow::new(window.deadline, window.remaining().min(EVENT_TIMEOUT));
        let mut result = self.read_signature_name(message, &mut reads);
        if result == Err(MailError::ObjectGone) {
            message.gone = false;
            result = self.read_id(message, &mut reads).map(|_| None);
        }
        window.spent += reads.spent;
        result
    }

    fn read_signature_name(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<Option<String>, MailError> {
        let reply = self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| {
                let signature = wire::property(wire::message(id)?, wire::MESSAGE_SIGNATURE)?;
                wire::read(self.pid, wire::property(signature, wire::NAME)?)
            },
            || Ok(|| Ok(())),
        )?;
        wire::text_or_nothing(&direct(&reply)?).ok_or(MailError::BadReply)
    }

    /// One event that names no outgoing message.
    fn plain_exchange(
        &self,
        window: &mut EventWindow,
        event: Result<Desc, i32>,
    ) -> Result<Desc, MailError> {
        self.exchange(window, EVENT_TIMEOUT, false, event, || Ok(|| Ok(())))
    }

    /// Fetch each field from Mail. The event API does not expose a snapshot of
    /// a compose object and its recipient or attachment collections in a single read.
    pub fn read_back(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<ReadBack, MailError> {
        let mut reads =
            EventWindow::new(window.deadline, window.remaining().min(READ_BACK_TIMEOUT));
        let result = self.read_fields(message, &mut reads);
        window.spent += reads.spent;
        result
    }

    fn read_fields(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<ReadBack, MailError> {
        let sender = self.message_text(message, window, wire::SENDER)?;
        let to = self.recipient_addresses(message, window, wire::TO)?;
        let cc = self.added_addresses(message, window, wire::CC)?;
        let bcc = self.added_addresses(message, window, wire::BCC)?;
        let attachment_count = self.element_count(message, window, wire::ATTACHMENT)?;
        let subject = self.message_text(message, window, wire::SUBJECT)?;
        let content = if message.is_reply {
            None
        } else {
            Some(self.message_text(message, window, wire::CONTENT)?)
        };
        Ok(ReadBack {
            sender,
            to,
            cc,
            bcc,
            attachment_count,
            subject,
            content,
        })
    }

    fn recipient_addresses(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        class: Code,
    ) -> Result<Vec<String>, MailError> {
        let reply = self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::recipient_addresses(self.pid, id, class),
            || Ok(|| Ok(())),
        )?;
        wire::text_list(&direct(&reply)?).ok_or(MailError::BadReply)
    }

    /// The addresses of recipients that only Mail itself can have added. Almost
    /// no message has any, so the addresses are asked for only after a count that
    /// isn't 0.
    fn added_addresses(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        class: Code,
    ) -> Result<Option<Vec<String>>, MailError> {
        let count = self.element_count(message, window, class)?;
        if count == 0 {
            return Ok(Some(Vec::new()));
        }
        let addresses = self.recipient_addresses(message, window, class);
        if addresses == Err(MailError::ObjectGone) {
            // The recipient may be gone and not the message. The next question
            // about the message finds out.
            message.gone = false;
        }
        added(count, addresses)
    }

    fn message_text(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        field: Code,
    ) -> Result<String, MailError> {
        let reply = self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::read_text(self.pid, wire::property(wire::message(id)?, field)?),
            || Ok(|| Ok(())),
        )?;
        direct(&reply)?.as_text().ok_or(MailError::BadReply)
    }

    fn element_count(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        class: Code,
    ) -> Result<u32, MailError> {
        let reply = self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::count(self.pid, wire::message(id)?, class),
            || Ok(|| Ok(())),
        )?;
        direct(&reply)?
            .as_i32()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(MailError::BadReply)
    }

    /// Save a message that is about to be sent. Without this, Mail sometimes
    /// keeps a draft of the sent email. It isn't what the person allowed, so it
    /// has no issue notification.
    pub fn save_before_send(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::command(self.pid, id, wire::SAVE),
            || Ok(|| Ok(())),
        )
        .map(drop)
    }

    /// `on_issue` runs after identity, construction, and time checks. It may wait
    /// up to a second for the person's permissions, if `window` has that much time
    /// beside the [`SAVE_TIMEOUT`] of the event: the event's own time is fixed
    /// before. An error prevents the event from reaching Apple Event Manager.
    /// Its return value is dropped when the synchronous Apple Event returns;
    /// it must not hold any permission locks.
    pub fn save<T>(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        on_issue: impl FnOnce() -> Result<T, MailError>,
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            SAVE_TIMEOUT,
            |id| wire::command(self.pid, id, wire::SAVE),
            || Ok(on_issue),
        )
        .map(drop)
    }

    /// `Ok(true)` is Mail's explicit acceptance for sending, not delivery.
    /// `prepare` runs after identity, construction and time checks. As with Save,
    /// the issue callback that it returns may wait up to a second for the person's
    /// permissions and can return a handoff token, but must release all permission
    /// locks before returning.
    pub fn send<T, I: FnOnce() -> Result<T, MailError>>(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        prepare: impl FnOnce() -> Result<I, MailError>,
    ) -> Result<bool, MailError> {
        let reply = self.message_exchange(
            message,
            window,
            SEND_TIMEOUT,
            |id| wire::command(self.pid, id, wire::SEND),
            prepare,
        )?;
        Ok(wire::send_confirmed(&reply))
    }

    pub fn read_id(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<i32, MailError> {
        let reply = self.message_exchange(
            message,
            window,
            EVENT_TIMEOUT,
            |id| wire::read(self.pid, wire::property(wire::message(id)?, wire::ID)?),
            || Ok(|| Ok(())),
        )?;
        direct(&reply)?.as_i32().ok_or(MailError::BadReply)
    }

    fn message_exchange<T, I: FnOnce() -> Result<T, MailError>>(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        timeout: Duration,
        build: impl FnOnce(i32) -> Result<Desc, i32>,
        prepare: impl FnOnce() -> Result<I, MailError>,
    ) -> Result<Desc, MailError> {
        if message.process != *self {
            return Err(MailError::IdentityChanged);
        }
        if message.gone {
            return Err(MailError::ObjectGone);
        }
        let result = self.exchange(window, timeout, false, build(message.id), prepare);
        if matches!(result, Err(MailError::ObjectGone)) {
            message.gone = true;
        }
        result
    }

    fn exchange<T, I: FnOnce() -> Result<T, MailError>>(
        &self,
        window: &mut EventWindow,
        timeout: Duration,
        needs_full_timeout: bool,
        event: Result<Desc, i32>,
        prepare: impl FnOnce() -> Result<I, MailError>,
    ) -> Result<Desc, MailError> {
        let event = event.map_err(|_| MailError::BuildFailed)?;
        if window.available().is_zero() {
            return Err(MailError::Expired);
        }
        self.same_process()?;
        let started = Instant::now();
        let available = window
            .remaining()
            .min(window.deadline.saturating_duration_since(started));
        if needs_full_timeout && available <= timeout {
            return Err(MailError::Expired);
        }
        let ticks = Ticks::within(available.min(timeout)).ok_or(MailError::Expired)?;
        let reply = event.send(ticks, self.may_ask, prepare()?);
        window.spent += started.elapsed();
        let reply = reply?;
        wire::reply_status(&reply)?;
        Ok(reply)
    }
}

/// What Mail said about the addresses of `count` recipients. `None` when it
/// answered, but not with one address for each of them.
fn added(
    count: u32,
    addresses: Result<Vec<String>, MailError>,
) -> Result<Option<Vec<String>>, MailError> {
    match addresses {
        Ok(addresses) => Ok(Some(addresses).filter(|all| all.len() == count as usize)),
        // macOS refused the question (errAEEventNotPermitted and
        // errAEEventWouldRequireUserConsent), so this says nothing about Cc.
        Err(error @ MailError::Reply(-1743 | -1744)) => Err(error),
        Err(MailError::Reply(_) | MailError::BadReply | MailError::ObjectGone) => Ok(None),
        Err(error) => Err(error),
    }
}

fn direct(reply: &Desc) -> Result<Desc, MailError> {
    reply.get(DIRECT).map_err(|_| MailError::BadReply)
}

fn running_pid() -> Result<Option<i32>, MailError> {
    autoreleasepool(|_| {
        let class = AnyClass::get(c"NSRunningApplication").ok_or(MailError::IdentityChanged)?;
        let bundle = NSString::from_str(BUNDLE);
        // SAFETY: documented class query for running processes only. The class,
        // string, and retained result live through the following reads.
        let apps: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![class, runningApplicationsWithBundleIdentifier: &*bundle] };
        let count: usize = unsafe { msg_send![&*apps, count] };
        match count {
            0 => Ok(None),
            1 => {
                // SAFETY: the retained immutable array has exactly one NSRunningApplication.
                let app: Retained<AnyObject> = unsafe { msg_send![&*apps, objectAtIndex: 0usize] };
                let pid: i32 = unsafe { msg_send![&*app, processIdentifier] };
                if pid > 0 {
                    Ok(Some(pid))
                } else {
                    Err(MailError::IdentityChanged)
                }
            }
            _ => Err(MailError::IdentityChanged),
        }
    })
}

#[cfg(test)]
mod tests;
