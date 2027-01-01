//! Sends the questions to the Mail that runs on this computer.

use std::time::{Duration, Instant};

use cerebellum_macos::apple_mail::{MailError, MailProcess, ReceivedField, ReceivedValue};

#[cfg(any(
    any(test, ability_fixtures),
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
    super::State,
    raw::{EventError, Fact, Inbox, RawMail, Value},
};

use crate::email_rules::mail_threads::Threads;

#[derive(Default)]
pub(in crate::mail_address) struct Native {
    attended: bool,
}

#[cfg(all(feature = "desk-probe", not(test)))]
impl Native {
    /// For a check beside which a person sits and which names the Mail it means.
    pub(in crate::mail_address) fn attended() -> Self {
        Self { attended: true }
    }
}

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
    any(test, ability_fixtures),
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

    fn process(&self, deadline: Instant) -> Result<MailProcess, EventError> {
        // No test may look at the running Mail of the person at this computer,
        // neither this crate's nor another's that is built with the fixtures.
        if cfg!(any(test, ability_fixtures)) && !self.attended {
            return Err(EventError::NotRunning);
        }
        Ok(MailProcess::running(deadline)?)
    }

    fn worker_threads(&self, mail: MailProcess, deadline: Instant) -> Option<Threads> {
        crate::mail_threads::read(&mail, deadline)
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
            Fact::CcAddresses => ReceivedField::CcAddresses,
            Fact::Sender => ReceivedField::Sender,
            Fact::Subject => ReceivedField::Subject,
            Fact::Size => ReceivedField::Size,
            Fact::Source => ReceivedField::Source,
            Fact::Content => ReceivedField::Content,
            Fact::Headers => ReceivedField::Headers,
        };
        let number = number.try_into().map_err(|_| EventError::Gone)?;
        Ok(match mail.received(place(inbox)?, number, field, limit)? {
            ReceivedValue::Flag(flag) => Value::Flag(flag),
            ReceivedValue::Number(number) => Value::Number(number),
            ReceivedValue::Text(text) => Value::Text(text),
            ReceivedValue::Texts(texts) => Value::Texts(texts),
        })
    }

    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_permission(&self, mail: MailProcess) -> State {
        #[cfg(mail_source_reviewed)]
        let _check = {
            use super::super::automation::{Busy, QUESTION};
            match QUESTION.check() {
                Ok(check) => check,
                Err(Busy::Asking) => return State::Asking,
                Err(Busy::Checking) => return State::Unknown,
            }
        };
        permission_state(mail.permission())
    }

    #[cfg(any(
        any(test, ability_fixtures),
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
        any(test, ability_fixtures),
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
        any(test, ability_fixtures),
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
        any(test, ability_fixtures),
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
        let deadline = Instant::now() + Duration::from_secs(2);
        assert!(matches!(
            Native::default().process(deadline),
            Err(EventError::NotRunning)
        ));
    }
}
