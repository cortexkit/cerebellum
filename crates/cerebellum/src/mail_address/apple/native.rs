//! Sends the questions to the Mail that runs on this computer.

use std::time::{Duration, Instant};

use cerebellum_macos::apple_mail::{MailError, MailProcess, ReceivedField, ReceivedValue};

#[cfg(any(
    test,
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
use {
    super::super::assigned::accounts::{Account, AccountKind, Property},
    super::raw::AccountReadError,
    cerebellum_macos::apple_mail::{
        AccountKind as NativeKind, AccountProperty, AssignedAccountsError, EventWindow,
    },
};

use super::{
    super::{permission::MailPermission, State},
    raw::{EventError, Fact, Inbox, RawMail, Value},
};

use crate::email_rules::mail_threads::Threads;

pub(in crate::mail_address) struct Native;

/// For finding Mail outside a question with a deadline of its own.
const FIND_LIMIT: Duration = Duration::from_secs(2);

impl From<MailError> for EventError {
    fn from(error: MailError) -> Self {
        match error {
            MailError::NotRunning => Self::NotRunning,
            MailError::IdentityChanged => Self::Restarted,
            MailError::Expired | MailError::Transport(-1712) | MailError::Reply(-1712) => {
                Self::TimedOut
            }
            MailError::ObjectGone => Self::Gone,
            MailError::Transport(status) | MailError::Reply(status @ (-1743 | -1744)) => {
                Self::Os(status)
            }
            MailError::Reply(_) | MailError::BadReply => Self::Unreadable,
            // Nothing was sent, for a reason that has nothing to do with Mail.
            MailError::BuildFailed | MailError::IssueRefused | MailError::EventsClosed => {
                Self::Os(0)
            }
        }
    }
}

fn state(deadline: Instant) -> State {
    let status = MailProcess::running(deadline).and_then(|mail| mail.permission());
    permission_state(status)
}

fn permission_state(status: Result<i32, MailError>) -> State {
    match status {
        Ok(0) => State::Ready,
        Ok(-1743) => State::Refused,
        Ok(-1744) => State::NotAskedYet,
        // Mail quit in between.
        Ok(-600) | Err(MailError::NotRunning) => State::NotRunning,
        Ok(_) | Err(_) => State::Unknown,
    }
}

fn place(inbox: &Inbox) -> Result<i32, EventError> {
    inbox.place.try_into().map_err(|_| EventError::Gone)
}

#[cfg(any(
    test,
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
fn property<T, U>(value: AccountProperty<T>, convert: impl FnOnce(T) -> U) -> Property<U> {
    match value {
        AccountProperty::Value(value) => Property::Value(convert(value)),
        AccountProperty::Unreadable => Property::Unreadable,
    }
}

impl RawMail for Native {
    type Process = MailProcess;

    fn state(&self, deadline: Instant) -> State {
        state(deadline)
    }

    fn process(&self, deadline: Instant) -> Result<MailProcess, EventError> {
        Ok(MailProcess::running(deadline)?)
    }

    fn worker_threads(&self, mail: MailProcess, deadline: Instant) -> Option<Threads> {
        crate::mail_threads::read(&mail, deadline)
    }

    fn inboxes(&self, mail: MailProcess, limit: Duration) -> Result<Vec<Inbox>, EventError> {
        let accounts = mail.inbox_accounts(limit)?;
        // An inbox that belongs to no account has no id that would find it
        // again.
        let inboxes = (1..).zip(accounts).filter_map(|(place, account)| {
            Some(Inbox {
                account: account?,
                place,
            })
        });
        Ok(inboxes.collect())
    }

    fn numbers(
        &self,
        mail: MailProcess,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<u64>, EventError> {
        let numbers = mail.inbox_numbers(place(inbox)?, limit)?;
        let numbers = numbers.into_iter().map(|number| u64::try_from(number).ok());
        numbers.collect::<Option<_>>().ok_or(EventError::Unreadable)
    }

    fn dates(
        &self,
        mail: MailProcess,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<Option<i64>>, EventError> {
        Ok(mail.inbox_dates(place(inbox)?, limit)?)
    }

    fn fact(
        &self,
        mail: MailProcess,
        inbox: &Inbox,
        number: u64,
        fact: Fact,
        limit: Duration,
    ) -> Result<Value, EventError> {
        let field = match fact {
            Fact::MessageId => ReceivedField::MessageId,
            Fact::Junk => ReceivedField::Junk,
            Fact::ToAddresses => ReceivedField::ToAddresses,
            Fact::ToNames => ReceivedField::ToNames,
            Fact::CcAddresses => ReceivedField::CcAddresses,
            Fact::CcNames => ReceivedField::CcNames,
            Fact::Sender => ReceivedField::Sender,
            Fact::Subject => ReceivedField::Subject,
            Fact::Read => ReceivedField::Read,
            Fact::AttachmentNames => ReceivedField::AttachmentNames,
            Fact::Size => ReceivedField::Size,
            Fact::Source => ReceivedField::Source,
            Fact::Content => ReceivedField::Content,
            Fact::Headers => ReceivedField::Headers,
            Fact::WasRepliedTo => ReceivedField::WasRepliedTo,
        };
        let number = number.try_into().map_err(|_| EventError::Gone)?;
        Ok(match mail.received(place(inbox)?, number, field, limit)? {
            ReceivedValue::Flag(flag) => Value::Flag(flag),
            ReceivedValue::Number(number) => Value::Number(number),
            ReceivedValue::Text(text) => Value::Text(text),
            ReceivedValue::Texts(texts) => Value::Texts(texts),
        })
    }

    fn server(
        &self,
        mail: MailProcess,
        account: &str,
        limit: Duration,
    ) -> Result<Option<String>, EventError> {
        Ok(mail.account_server(account, limit)?)
    }

    fn quotes_original(&self, mail: MailProcess, limit: Duration) -> Result<bool, EventError> {
        Ok(mail.quotes_original(limit)?)
    }

    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_permission(&self, mail: MailProcess) -> State {
        permission_state(mail.permission())
    }

    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_accounts(
        &self,
        mail: MailProcess,
        deadline: Instant,
    ) -> Result<Vec<Account>, AccountReadError> {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut window = EventWindow::new(deadline, left);
        let inventory = mail
            .assigned_accounts(&mut window)
            .map_err(|error| AccountReadError {
                error: match error {
                    AssignedAccountsError::Deadline => EventError::TimedOut,
                    AssignedAccountsError::Permission => EventError::Os(-1743),
                    AssignedAccountsError::NotRunning => EventError::NotRunning,
                    AssignedAccountsError::IdentityChanged => EventError::Restarted,
                    AssignedAccountsError::InvalidIds
                    | AssignedAccountsError::IdsChanged
                    | AssignedAccountsError::Failed => EventError::Unreadable,
                },
                charged: left.saturating_sub(window.remaining()),
            })?;
        Ok(inventory
            .accounts
            .into_iter()
            .map(|account| Account {
                id: account.id,
                name: property(account.name, std::convert::identity),
                enabled: property(account.enabled, std::convert::identity),
                addresses: property(account.addresses, |addresses| {
                    addresses.into_iter().map(Some).collect()
                }),
                incoming_server: property(account.incoming_server, std::convert::identity),
                kind: property(account.kind, |kind| match kind {
                    NativeKind::Imap => AccountKind::Imap,
                    NativeKind::Pop => AccountKind::Pop,
                    NativeKind::ICloud => AccountKind::ICloud,
                    NativeKind::Smtp => AccountKind::Smtp,
                    NativeKind::Unknown => AccountKind::Unknown,
                    NativeKind::Other => AccountKind::Other,
                }),
            })
            .collect())
    }

    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_inboxes(
        &self,
        mail: MailProcess,
        limit: Duration,
    ) -> Result<Vec<Option<String>>, EventError> {
        Ok(mail.inbox_accounts(limit)?)
    }

    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_numbers(
        &self,
        mail: MailProcess,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<u64>, EventError> {
        mail.inbox_numbers_strict(place(inbox)?, limit)?
            .into_iter()
            .map(|number| u64::try_from(number).map_err(|_| EventError::Unreadable))
            .collect()
    }

    #[cfg(any(
        test,
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_dates(
        &self,
        mail: MailProcess,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<Option<i64>>, EventError> {
        Ok(mail.inbox_dates_strict(place(inbox)?, limit)?)
    }
}

impl MailPermission for Native {
    fn state(&self) -> State {
        state(Instant::now() + FIND_LIMIT)
    }

    fn ask(&self) {
        if let Ok(mail) = MailProcess::running(Instant::now() + FIND_LIMIT) {
            // Only the person's answer matters, and macOS keeps it.
            let _ = mail.ask_permission();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_of_the_real_mail_become_the_fixed_ones() {
        for (error, expected) in [
            (MailError::NotRunning, EventError::NotRunning),
            (MailError::IdentityChanged, EventError::Restarted),
            (MailError::Expired, EventError::TimedOut),
            (MailError::Transport(-1712), EventError::TimedOut),
            (MailError::Reply(-1712), EventError::TimedOut),
            (MailError::ObjectGone, EventError::Gone),
            (MailError::BadReply, EventError::Unreadable),
            (MailError::Reply(-10_000), EventError::Unreadable),
            (MailError::Transport(-609), EventError::Os(-609)),
            (MailError::Transport(-1743), EventError::Os(-1743)),
            (MailError::Reply(-1744), EventError::Os(-1744)),
        ] {
            assert_eq!(EventError::from(error), expected, "{error:?}");
        }
    }

    #[test]
    fn a_test_build_reaches_neither_mail_nor_the_macos_question() {
        cerebellum_macos::apple_mail::open_events_for_module();
        let deadline = Instant::now() + FIND_LIMIT;
        assert!(matches!(
            RawMail::process(&Native, deadline),
            Err(EventError::Os(0))
        ));
        assert_eq!(MailPermission::state(&Native), State::Unknown);
        // This returns at once, because it stops in front of the question.
        Native.ask();
    }
}
