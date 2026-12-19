//! Native, synchronous Apple Events for one running Mail process. These calls
//! belong on a blocking worker. The caller owns consent, message comparison,
//! cleanup and the decision to save or send.

mod native;
mod wire;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSString};

use native::{Code, Desc, Ticks, DIRECT};

const BUNDLE: &str = "com.apple.mail";
const REQUIREMENT: &str = "identifier \"com.apple.mail\" and anchor apple";

/// Maximum cumulative event time for one account reading, regardless of account count.
pub const ACCOUNTS_TIMEOUT: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_millis(250);
/// Maximum cumulative event time for one message read-back (seven reads).
pub const READ_BACK_TIMEOUT: Duration = Duration::from_millis(7 * READ_TIMEOUT.as_millis() as u64);
/// Timeout for one field, signature or recipient write.
pub const SET_TIMEOUT: Duration = Duration::from_millis(150);
pub const MAKE_TIMEOUT: Duration = Duration::from_millis(600);
pub const SAVE_TIMEOUT: Duration = Duration::from_millis(600);
pub const SEND_TIMEOUT: Duration = Duration::from_millis(600);
pub const DELETE_TIMEOUT: Duration = Duration::from_millis(600);

/// Transport and reply failures may follow an issued event. `ObjectGone` also
/// covers a handle closed by an earlier reply or delete. For Save and Send,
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
}

/// Event time available to an adapter operation. The caller supplies its
/// absolute cutoff and the remaining budget *after* reserving any cleanup time.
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
    pub cc_count: u32,
    pub bcc_count: u32,
    pub attachment_count: u32,
    pub subject: String,
    pub content: String,
}

/// A process generation, selected and authenticated without opening or activating Mail.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct MailProcess {
    pid: i32,
    started: u64,
}

/// A Make reply's root outgoing-message specifier by unique id. Only `make` can
/// produce this handle; a caller cannot construct a target from an arbitrary id.
pub struct OutgoingMessage {
    process: MailProcess,
    id: i32,
    gone: bool,
}

impl MailProcess {
    pub fn running(deadline: Instant) -> Result<Self, MailError> {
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
        let process = Self { pid, started };
        process.same_process()?;
        Ok(process)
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
        let reply = self.exchange(window, READ_TIMEOUT, false, event, || {})?;
        direct(&reply)
    }

    /// Issue a hidden Make, but only with its full timeout still available before
    /// the caller's cleanup window. A lost or invalid Make reply yields no handle.
    pub fn make(&self, window: &mut EventWindow) -> Result<OutgoingMessage, MailError> {
        let reply = self.exchange(window, MAKE_TIMEOUT, true, wire::make(self.pid), || {})?;
        let id = wire::made_message(&reply).ok_or(MailError::BadReply)?;
        Ok(OutgoingMessage {
            process: *self,
            id,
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

    pub fn set_content(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        content: &str,
    ) -> Result<(), MailError> {
        self.set_text(message, window, wire::CONTENT, content)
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
            SET_TIMEOUT,
            |id| wire::set_text(self.pid, id, field, value),
            || {},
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
            SET_TIMEOUT,
            |id| wire::add_to(self.pid, id, address),
            || {},
        )
        .map(drop)
    }

    pub fn clear_signature(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            SET_TIMEOUT,
            |id| wire::clear_signature(self.pid, id),
            || {},
        )
        .map(drop)
    }

    /// Fetch each field from Mail. The event API does not expose a snapshot of
    /// a compose object and its recipient or attachment collections in a single read.
    pub fn read_back(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<ReadBack, MailError> {
        let sender = self.message_text(message, window, wire::SENDER)?;
        let to_reply = self.message_exchange(
            message,
            window,
            READ_TIMEOUT,
            |id| {
                let recipients = wire::all(wire::message(id)?, wire::TO)?;
                wire::read(self.pid, wire::property(recipients, wire::ADDRESS)?)
            },
            || {},
        )?;
        let to = wire::text_list(&direct(&to_reply)?).ok_or(MailError::BadReply)?;
        let cc_count = self.element_count(message, window, wire::CC)?;
        let bcc_count = self.element_count(message, window, wire::BCC)?;
        let attachment_count = self.element_count(message, window, wire::ATTACHMENT)?;
        let subject = self.message_text(message, window, wire::SUBJECT)?;
        let content = self.message_text(message, window, wire::CONTENT)?;
        Ok(ReadBack {
            sender,
            to,
            cc_count,
            bcc_count,
            attachment_count,
            subject,
            content,
        })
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
            READ_TIMEOUT,
            |id| wire::read_text(self.pid, wire::property(wire::message(id)?, field)?),
            || {},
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
            READ_TIMEOUT,
            |id| wire::count(self.pid, wire::message(id)?, class),
            || {},
        )?;
        direct(&reply)?
            .as_i32()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(MailError::BadReply)
    }

    /// `on_issue` must be a nonblocking, infallible notification. It runs only
    /// at the last possible point, after identity, construction and time checks.
    pub fn save(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        on_issue: impl FnOnce(),
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            SAVE_TIMEOUT,
            |id| wire::command(self.pid, id, wire::SAVE),
            on_issue,
        )
        .map(drop)
    }

    /// `Ok(true)` is Mail's explicit acceptance for sending, not delivery.
    /// `on_issue` has the same contract as for `save`.
    pub fn send(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        on_issue: impl FnOnce(),
    ) -> Result<bool, MailError> {
        let reply = self.message_exchange(
            message,
            window,
            SEND_TIMEOUT,
            |id| wire::command(self.pid, id, wire::SEND),
            on_issue,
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
            READ_TIMEOUT,
            |id| wire::read(self.pid, wire::property(wire::message(id)?, wire::ID)?),
            || {},
        )?;
        direct(&reply)?.as_i32().ok_or(MailError::BadReply)
    }

    pub fn delete(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
    ) -> Result<(), MailError> {
        self.message_exchange(
            message,
            window,
            DELETE_TIMEOUT,
            |id| wire::command(self.pid, id, wire::DELETE),
            || {},
        )?;
        message.gone = true;
        Ok(())
    }

    fn message_exchange(
        &self,
        message: &mut OutgoingMessage,
        window: &mut EventWindow,
        timeout: Duration,
        build: impl FnOnce(i32) -> Result<Desc, i32>,
        on_issue: impl FnOnce(),
    ) -> Result<Desc, MailError> {
        if message.process != *self {
            return Err(MailError::IdentityChanged);
        }
        if message.gone {
            return Err(MailError::ObjectGone);
        }
        let result = self.exchange(window, timeout, false, build(message.id), on_issue);
        if matches!(result, Err(MailError::ObjectGone)) {
            message.gone = true;
        }
        result
    }

    fn exchange(
        &self,
        window: &mut EventWindow,
        timeout: Duration,
        needs_full_timeout: bool,
        event: Result<Desc, i32>,
        on_issue: impl FnOnce(),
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
        let reply = event.send(ticks, on_issue);
        window.spent += started.elapsed();
        let reply = reply.map_err(|status| {
            if status == -1728 {
                MailError::ObjectGone
            } else {
                MailError::Transport(status)
            }
        })?;
        wire::reply_status(&reply)?;
        Ok(reply)
    }
}

fn direct(reply: &Desc) -> Result<Desc, MailError> {
    reply.get(DIRECT).map_err(|_| MailError::BadReply)
}

/// What one Apple Event to another app returned, for the attended Automation
/// permission measurement (`examples/ae_permission_probe.rs`).
#[cfg(feature = "desk-probe")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionProbe {
    /// AESendMessage's status: 0, or an error such as -1743 (not permitted).
    pub status: i32,
    /// Whether a reply event came back.
    pub replied: bool,
}

/// Ask the running TextEdit for its name, the one read-only event the
/// Automation measurement sends. It uses the same send mode as every Mail
/// event, so macOS treats it as it would treat the module. `None` when
/// TextEdit is not running exactly once or the event cannot be built.
#[cfg(feature = "desk-probe")]
pub fn probe_text_edit_name() -> Option<PermissionProbe> {
    // Room for the person to read and answer the permission prompt.
    const TIMEOUT: Duration = Duration::from_secs(120);
    let pid = running_pid_of("com.apple.TextEdit").ok()??;
    let name = wire::property(wire::root().ok()?, native::code(b"pnam")).ok()?;
    let event = wire::read(pid, name).ok()?;
    let ticks = Ticks::within(TIMEOUT)?;
    Some(match event.send(ticks, || {}) {
        Ok(reply) => PermissionProbe {
            status: 0,
            replied: reply.kind() == native::code(b"aevt"),
        },
        Err(status) => PermissionProbe {
            status,
            replied: false,
        },
    })
}

fn running_pid() -> Result<Option<i32>, MailError> {
    running_pid_of(BUNDLE)
}

fn running_pid_of(bundle: &str) -> Result<Option<i32>, MailError> {
    autoreleasepool(|_| {
        let class = AnyClass::get(c"NSRunningApplication").ok_or(MailError::IdentityChanged)?;
        let bundle = NSString::from_str(bundle);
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
