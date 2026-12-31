//! Ask for macOS Automation permission separately from Mail's short events.

use std::time::Duration;

use tokio::{runtime::Handle, time::Instant};

use crate::mail_address::automation::{Busy, Question};

use super::{Adapter, Context, Kind, MailError, Refusal, Work};

pub(super) type Ask = Box<dyn FnOnce() + Send>;

fn waiting_for_allow() -> Refusal {
    Refusal {
        told: Some("Choose Allow in macOS's window, then try again."),
        ..MailError::AutomationDenied.refusal()
    }
}

impl<A: Adapter, K: Kind> Work<A, K> {
    pub(super) fn check_automation(
        &mut self,
        context: &Context,
        mut may_ask: bool,
    ) -> Result<(), Refusal> {
        let Some(question) = self.adapter.automation_question() else {
            return Ok(());
        };
        let answer_by = self.make_cutoff();
        loop {
            context.check_pre_make()?;
            match question.check() {
                Ok(check) => {
                    let Some(ask) = self
                        .adapter
                        .automation_permission(self.budget.deadline)
                        .map_err(MailError::refusal)?
                    else {
                        return Ok(());
                    };
                    if !may_ask || Instant::now() >= answer_by {
                        return Err(MailError::AutomationDenied.refusal());
                    }
                    context.check_pre_make()?;
                    context.check_question(answer_by, false)?;
                    check.asking();
                    drop(
                        check
                            .start("mail-automation-question", move |_| ask())
                            .map_err(|_| MailError::Failed.refusal())?,
                    );
                    may_ask = false;
                }
                Err(Busy::Asking) if !may_ask => return Err(waiting_for_allow()),
                Err(Busy::Asking) => may_ask = false,
                Err(Busy::Checking) => {}
            }
            // Read the answer for this process rather than using another call's
            // result. Even if macOS gives no answer, don't ask twice.
            wait_for_answer(context, &question, answer_by)?;
        }
    }
}

fn wait_for_answer(context: &Context, question: &Question, end: Instant) -> Result<(), Refusal> {
    Handle::current().block_on(async {
        loop {
            context.check_pre_make()?;
            if Instant::now() >= end {
                return Err(if question.is_asking() {
                    waiting_for_allow()
                } else {
                    MailError::AutomationDenied.refusal()
                });
            }
            // Not every stop is a grant change: a route can disappear while
            // the question is open, too.
            let check_again = (Instant::now() + Duration::from_millis(20)).min(end);
            if question.wait_until_idle(check_again).await && Instant::now() < end {
                return context.check_pre_make();
            }
        }
    })
}
