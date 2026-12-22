use std::time::Duration;

use cerebellum_macos::apple_mail::{
    self, EventWindow, MailError as NativeError, MailProcess, OutgoingMessage,
};

use super::{Account, Adapter, MailError, ReadBack, Set, Window};

#[derive(Default)]
pub(super) struct Native(Option<MailProcess>);

impl Native {
    fn process(&mut self, time: &Window) -> Result<MailProcess, MailError> {
        if let Some(process) = self.0 {
            return Ok(process);
        }
        let process = MailProcess::running(time.deadline.into_std()).map_err(MailError::from)?;
        self.0 = Some(process);
        Ok(process)
    }
}

impl From<NativeError> for MailError {
    fn from(error: NativeError) -> Self {
        match error {
            NativeError::NotRunning => Self::NotRunning,
            NativeError::IdentityChanged => Self::IdentityChanged,
            NativeError::Expired => Self::Expired,
            NativeError::BuildFailed => Self::BuildFailed,
            // -1743 (errAEEventNotPermitted): macOS refused the event, because
            // the person turned Mail off for this program under Automation or
            // because it refused without asking. -1744
            // (errAEEventWouldRequireUserConsent): macOS would have to ask the
            // person first. The Automation switch may not exist yet.
            NativeError::Transport(-1743 | -1744) | NativeError::Reply(-1743 | -1744) => {
                Self::AutomationDenied
            }
            NativeError::ObjectGone => Self::ObjectGone,
            NativeError::Transport(_)
            | NativeError::Reply(_)
            | NativeError::BadReply
            | NativeError::IssueRefused
            | NativeError::EventsClosed => Self::Failed,
        }
    }
}

impl Window {
    fn native<T>(
        &mut self,
        read: impl FnOnce(&mut EventWindow) -> Result<T, NativeError>,
    ) -> Result<T, MailError> {
        let mut window = EventWindow::new(self.deadline.into_std(), self.budget);
        let result = read(&mut window);
        self.spent = window.spent();
        result.map_err(MailError::from)
    }
}

impl Adapter for Native {
    type Message = OutgoingMessage;
    const MAKE_TIMEOUT: Duration = apple_mail::MAKE_TIMEOUT;
    const DELETE_TIMEOUT: Duration = apple_mail::DELETE_TIMEOUT;
    const SET_TIMEOUT: Duration = apple_mail::SET_TIMEOUT;
    const READ_BACK_TIMEOUT: Duration = apple_mail::READ_BACK_TIMEOUT;
    const ACCOUNTS_TIMEOUT: Duration = apple_mail::ACCOUNTS_TIMEOUT;
    const SEND_TIMEOUT: Duration = apple_mail::SEND_TIMEOUT;

    fn accounts(&mut self, time: &mut Window) -> Result<Vec<Account>, MailError> {
        let process = self.process(time)?;
        Ok(time
            .native(|window| process.accounts(window))?
            .into_iter()
            .map(|account| Account {
                id: account.id,
                enabled: account.enabled,
                addresses: account.addresses,
            })
            .collect())
    }

    fn make(&mut self, time: &mut Window) -> Result<Self::Message, MailError> {
        let process = self.process(time)?;
        time.native(|window| process.make(window))
    }

    fn set(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        field: Set<'_>,
    ) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| match field {
            Set::Sender(sender) => process.set_sender(target, window, sender),
            Set::Subject(subject) => process.set_subject(target, window, subject),
            Set::Content(content) => process.set_content(target, window, content),
            Set::Recipient(address) => process.add_to(target, window, address),
            Set::SignatureNone => process.clear_signature(target, window),
        })
    }

    fn read_back(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<ReadBack, MailError> {
        let process = self.process(time)?;
        let result = time.native(|window| process.read_back(target, window))?;
        Ok(ReadBack {
            sender: result.sender,
            to: result.to,
            cc_count: result.cc_count,
            bcc_count: result.bcc_count,
            attachment_count: result.attachment_count,
            subject: result.subject,
            content: result.content,
        })
    }

    fn save(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        issue: impl FnOnce() -> Result<super::Token, MailError>,
    ) -> Result<(), MailError> {
        let process = self.process(time)?;
        let mut refused = None;
        let result = time.native(|window| {
            process.save(target, window, || record_refusal(issue(), &mut refused))
        });
        refused.map_or(result, Err)
    }

    fn send<I: FnOnce() -> Result<super::Token, MailError>>(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        prepare: impl FnOnce() -> Result<I, MailError>,
    ) -> Result<bool, MailError> {
        let process = self.process(time)?;
        let mut refused = None;
        let result = time.native(|window| {
            let refused = &mut refused;
            process.send(target, window, move || {
                let issue = record_refusal(prepare(), refused)?;
                Ok(move || record_refusal(issue(), refused))
            })
        });
        refused.map_or(result, Err)
    }

    fn id(&mut self, time: &mut Window, target: &mut Self::Message) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| process.read_id(target, window))
            .map(drop)
    }

    fn delete(&mut self, time: &mut Window, target: &mut Self::Message) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| process.delete(target, window))
    }
}

fn record_refusal<T>(
    result: Result<T, MailError>,
    refused: &mut Option<MailError>,
) -> Result<T, NativeError> {
    result.map_err(|error| {
        *refused = Some(error);
        NativeError::IssueRefused
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: () = assert!(
        !apple_mail::MODULE_CAN_SEND,
        "a test build must not be able to send Apple Mail an event"
    );

    #[test]
    fn the_real_adapter_refuses_before_its_first_event_in_a_test_build() {
        apple_mail::open_events_for_module();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        assert!(matches!(
            MailProcess::running(deadline.into_std()),
            Err(NativeError::EventsClosed)
        ));
        let mut window = Window {
            deadline,
            budget: Duration::from_secs(5),
            spent: Duration::ZERO,
        };
        let mut adapter = Native::default();
        assert!(matches!(
            adapter.accounts(&mut window),
            Err(MailError::Failed)
        ));
        assert!(matches!(adapter.make(&mut window), Err(MailError::Failed)));
        assert_eq!(window.spent, Duration::ZERO);
    }

    #[test]
    fn both_automation_refusals_become_the_permission_refusal() {
        for code in [-1743, -1744] {
            for error in [NativeError::Transport(code), NativeError::Reply(code)] {
                assert!(
                    MailError::from(error) == MailError::AutomationDenied,
                    "{error:?}"
                );
            }
        }
        for error in [NativeError::Transport(-600), NativeError::Reply(-1745)] {
            assert!(MailError::from(error) == MailError::Failed, "{error:?}");
        }
    }
}
