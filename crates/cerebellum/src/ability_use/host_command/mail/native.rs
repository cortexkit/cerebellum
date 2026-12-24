use std::{
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use cerebellum_macos::apple_mail::{
    self, EventWindow, MailError as NativeError, MailProcess, OutgoingMessage,
};

use tokio::time::Instant;

#[cfg(mail_address_reviewed)]
use super::DraftHead;
use super::{Account, Adapter, MailError, ReadBack, Set, Threads, Window};

/// It can't be made without saying whether macOS may ask the person about Mail.
pub(super) struct Native {
    process: Option<MailProcess>,
    /// If the person hasn't let this program control Mail, macOS then refuses the
    /// events instead of asking the person.
    never_asks: bool,
}

impl Native {
    /// For events that no command needs.
    #[cfg(all(mail_reviewed, not(test)))]
    pub(super) fn never_asking() -> Self {
        Self::which_may_ask(false)
    }

    pub(super) fn which_may_ask(may_ask: bool) -> Self {
        Self {
            process: None,
            never_asks: !may_ask,
        }
    }

    fn process(&mut self, time: &Window) -> Result<MailProcess, MailError> {
        self.process_by(time.deadline)
    }

    /// The Mail that all events of this adapter go to, found the first time.
    fn process_by(&mut self, deadline: Instant) -> Result<MailProcess, MailError> {
        if let Some(process) = self.process {
            return Ok(process);
        }
        let mut process = MailProcess::running(deadline.into_std()).map_err(MailError::from)?;
        if self.never_asks {
            process = process.never_asking();
        }
        self.process = Some(process);
        Ok(process)
    }
}

/// errAETimeout: no reply arrived in time. Mail keeps the event. The same number
/// inside Mail's reply is an answer.
const TIMED_OUT: NativeError = NativeError::Transport(-1712);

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
            TIMED_OUT => Self::NotAnswered,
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
        #[cfg(feature = "desk-probe")]
        if let Err(error) = &result {
            self.detail = Some(format!("{error:?}"));
        }
        result.map_err(MailError::from)
    }
}

impl Adapter for Native {
    type Message = OutgoingMessage;
    const MAKE_TIMEOUT: Duration = apple_mail::MAKE_TIMEOUT;
    const EVENT_TIMEOUT: Duration = apple_mail::EVENT_TIMEOUT;
    const READ_BACK_TIMEOUT: Duration = apple_mail::READ_BACK_TIMEOUT;
    const ACCOUNTS_TIMEOUT: Duration = apple_mail::ACCOUNTS_TIMEOUT;
    const COMMIT_TIMEOUT: Duration = apple_mail::SEND_TIMEOUT;

    fn text_lock(&self) -> Arc<Mutex<()>> {
        // There is one Mail and one list of signatures for the whole process.
        static TEXT: LazyLock<Arc<Mutex<()>>> = LazyLock::new(Arc::default);
        Arc::clone(&TEXT)
    }

    fn worker_threads(&mut self, deadline: Instant) -> Option<Threads> {
        let process = self.process_by(deadline).ok()?;
        crate::mail_threads::read(&process, deadline.into_std())
    }

    fn rebind(&mut self) {
        self.process = None;
    }

    #[cfg(all(mail_reviewed, any(test, target_os = "macos")))]
    fn run(&self) -> Option<crate::mail_leftovers::Run> {
        self.process.map(|mail| crate::mail_leftovers::Run {
            pid: mail.pid(),
            started: mail.started(),
        })
    }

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

    #[cfg(mail_address_reviewed)]
    fn reply(&mut self, time: &mut Window, original: u64) -> Result<Self::Message, MailError> {
        // Mail's own numbers fit, so no mail has one that doesn't.
        let original = original.try_into().map_err(|_| MailError::BuildFailed)?;
        let process = self.process(time)?;
        time.native(|window| process.reply(window, original))
    }

    #[cfg(mail_address_reviewed)]
    fn drafts(&mut self, time: &mut Window) -> Result<Vec<i32>, MailError> {
        let process = self.process(time)?;
        time.native(|window| process.draft_numbers(window))
    }

    #[cfg(mail_address_reviewed)]
    fn draft_head(&mut self, time: &mut Window, number: i32) -> Result<DraftHead, MailError> {
        let process = self.process(time)?;
        let (subject, to) = time.native(|window| process.draft_head(window, number))?;
        Ok(DraftHead { subject, to })
    }

    #[cfg(mail_address_reviewed)]
    fn draft_text(&mut self, time: &mut Window, number: i32) -> Result<String, MailError> {
        let process = self.process(time)?;
        time.native(|window| process.draft_content(window, number))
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
            Set::Recipient(address) => process.add_to(target, window, address),
        })
    }

    fn signature_names(&mut self, time: &mut Window) -> Result<Vec<String>, MailError> {
        let process = self.process(time)?;
        time.native(|window| process.signature_names(window))
    }

    fn make_signature(
        &mut self,
        time: &mut Window,
        name: &str,
        text: &str,
    ) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| process.make_signature(window, name, text))
    }

    fn signature_text(&mut self, time: &mut Window, name: &str) -> Result<String, MailError> {
        let process = self.process(time)?;
        time.native(|window| process.signature_content(window, name))
    }

    fn delete_signature(&mut self, time: &mut Window, name: &str) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| process.delete_signature(window, name))
    }

    fn set_message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        name: &str,
    ) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| process.set_message_signature(target, window, name))
    }

    fn message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<Option<String>, MailError> {
        let process = self.process(time)?;
        time.native(|window| process.message_signature_name(target, window))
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

    fn save_before_send(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| process.save_before_send(target, window))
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
            end_with_result(|handoff| {
                process.save(target, window, || {
                    *handoff = Some(record_refusal(issue(), &mut refused)?);
                    Ok(())
                })
            })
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
            end_with_result(|handoff| {
                process.send(target, window, move || {
                    let issue = record_refusal(prepare(), refused)?;
                    Ok(move || {
                        *handoff = Some(record_refusal(issue(), refused)?);
                        Ok(())
                    })
                })
            })
        });
        refused.map_or(result, Err)
    }

    fn id(&mut self, time: &mut Window, target: &mut Self::Message) -> Result<(), MailError> {
        let process = self.process(time)?;
        time.native(|window| process.read_id(target, window))
            .map(drop)
    }
}

/// Keep the handoff of a Save or Send until its native call has returned, and
/// end it with that call's own result. Only the call's transport status says
/// that it timed out. A timeout reported inside Mail's reply is an answer.
fn end_with_result<T>(
    call: impl FnOnce(&mut Option<super::Token>) -> Result<T, NativeError>,
) -> Result<T, NativeError> {
    let mut handoff = None;
    let result = call(&mut handoff);
    if let (Some(handoff), Err(TIMED_OUT)) = (handoff, &result) {
        handoff.timed_out();
    }
    result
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
            #[cfg(feature = "desk-probe")]
            detail: None,
        };
        let mut adapter = Native::which_may_ask(true);
        assert!(matches!(
            adapter.accounts(&mut window),
            Err(MailError::Failed)
        ));
        assert!(matches!(adapter.make(&mut window), Err(MailError::Failed)));
        assert_eq!(window.spent, Duration::ZERO);
        assert_eq!(adapter.worker_threads(deadline), None);
    }

    #[test]
    fn an_adapter_that_may_not_ask_never_does() {
        assert!(Native::which_may_ask(false).never_asks);
        assert!(!Native::which_may_ask(true).never_asks);
        let mut quiet = Native::which_may_ask(false);
        // It looks for Mail again after a restart of Mail.
        quiet.rebind();
        assert!(quiet.never_asks);
    }

    #[test]
    fn only_a_missing_reply_counts_as_silence() {
        for (error, expected) in [
            (NativeError::Transport(-1712), MailError::NotAnswered),
            (NativeError::Reply(-1712), MailError::Failed),
            (NativeError::BadReply, MailError::Failed),
        ] {
            assert!(MailError::from(error) == expected, "{error:?}");
        }
    }

    #[tokio::test]
    async fn only_a_native_timeout_leaves_a_waiting_withdrawal_unconfirmed_once() {
        use crate::mail_handoffs::{Registry, Settlement, Signal};

        for (result, expected) in [
            (Err(NativeError::Transport(-1712)), Settlement::Unsettled),
            (Err(NativeError::Reply(-1712)), Settlement::Settled),
            (Err(NativeError::Transport(-600)), Settlement::Settled),
            (Err(NativeError::ObjectGone), Settlement::Settled),
            (Ok(()), Settlement::Settled),
        ] {
            let registry = Registry::default();
            let mut waiting = None;
            let returned = end_with_result(|handoff| {
                *handoff = Some(registry.register("agent", Signal::default(), None));
                waiting = Some(registry.for_agent("agent"));
                result
            });
            assert_eq!(returned, result);
            assert_eq!(waiting.unwrap().wait().await, expected, "{result:?}");
            assert_eq!(
                registry.for_agent("agent").wait().await,
                Settlement::Settled,
                "{result:?}"
            );
        }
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
