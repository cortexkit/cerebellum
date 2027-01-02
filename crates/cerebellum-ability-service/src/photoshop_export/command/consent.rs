//! Wait for macOS's permission question before sending Photoshop any events.

use std::{
    future,
    sync::{Arc, Weak},
    time::Duration,
};

use cerebellum_permissions::computer_grants::CONSENT_PARK_LIMIT;
use tokio::{sync::oneshot, time::Instant};

use super::{deadline, withdrawn, Automation, Context, Photoshop, Question, Refusal, RequestError};
use super::{Why, EXPIRED, INTERNAL_ERROR};
use crate::{ability_grants::GuardRefusal, automation_question::Check};

pub(super) async fn prepare<P: Photoshop>(
    context: &Arc<Context>,
    time: Duration,
    question: &Arc<Question>,
    find: impl FnOnce(std::time::Instant) -> Result<P, RequestError> + Send + 'static,
) -> Result<(P, std::time::Instant), Refusal> {
    let park_cutoff = || {
        let park_until = Instant::now() + CONSENT_PARK_LIMIT;
        context
            .deadline
            .map_or(park_until, |call| call.min(park_until))
    };

    let mut work_end = deadline(context, time);
    let mut park_end = None;
    let check = loop {
        if let Ok(check) = question.check() {
            break check;
        }
        // Even a passive query can block while the question is open. Leave
        // permission and Photoshop alone until the other call has an answer.
        let end = *park_end.get_or_insert_with(park_cutoff);
        if !wait(
            context,
            Some(end),
            Why::AutomationRefused,
            question.wait_until_idle(end),
        )
        .await?
        {
            return Err(Why::AutomationRefused.into());
        }
        work_end = deadline(context, time);
    };

    let caller = Arc::downgrade(context);
    let read = read_on_thread(check, move || -> Result<_, Refusal> {
        check_caller(&caller)?;
        let app = find(work_end).map_err(|error| match error.why {
            Why::IdentityRefused | Why::Failed(_) if std::time::Instant::now() >= work_end => {
                Refusal::new(EXPIRED)
            }
            why => why.into(),
        })?;
        let state = app.automation(work_end).map_err(|error| error.why)?;
        Ok((app, state))
    })?;
    let (check, read) = wait(context, context.deadline, Why::Expired, read)
        .await?
        .map_err(|_| Refusal::new(INTERNAL_ERROR))?;
    let (app, state) = read?;
    if !matches!(state, Automation::Undecided) {
        return allowed(state).map(|()| (app, work_end));
    }
    let end = park_end.unwrap_or_else(park_cutoff);
    if Instant::now() >= end {
        return Err(Why::AutomationRefused.into());
    }

    // This thread may outlive the caller. It can only query permission, never
    // send a Photoshop event or save a picture.
    check.asking();
    let caller = Arc::downgrade(context);
    let answer = check
        .start(
            "photoshop-automation-question",
            move |_| -> Result<P, Refusal> {
                check_caller(&caller)?;
                if std::time::Instant::now() >= end.into_std() {
                    return Err(Why::AutomationRefused.into());
                }
                allowed(app.ask_automation().map_err(|error| error.why)?)?;
                Ok(app)
            },
        )
        .map_err(|_| Refusal::new(INTERNAL_ERROR))?;
    let app = wait(context, Some(end), Why::AutomationRefused, answer)
        .await?
        .map_err(|_| Refusal::new(INTERNAL_ERROR))??;
    Ok((app, deadline(context, time)))
}

fn check_caller(caller: &Weak<Context>) -> Result<(), Refusal> {
    caller
        .upgrade()
        .ok_or_else(|| Refusal::new(INTERNAL_ERROR))?
        .check_live()
        .map_err(Refusal::new)
}

fn allowed(state: Automation) -> Result<(), Refusal> {
    match state {
        Automation::Allowed => Ok(()),
        Automation::Refused | Automation::Undecided | Automation::TimedOut => {
            Err(Why::AutomationRefused.into())
        }
        Automation::Failed(n) => Err(Why::Failed(n).into()),
    }
}

fn read_on_thread<T: Send + 'static>(
    check: Check,
    read: impl FnOnce() -> T + Send + 'static,
) -> Result<oneshot::Receiver<(Check, T)>, Refusal> {
    let (answer, answered) = oneshot::channel();
    // Keep other callers from checking permission until this passive read ends,
    // even if its caller stops. The same check can then open the question.
    std::thread::Builder::new()
        .name("photoshop-automation-read".to_owned())
        .spawn(move || {
            let result = read();
            let _ = answer.send((check, result));
        })
        .map_err(|_| Refusal::new(INTERNAL_ERROR))?;
    Ok(answered)
}

async fn wait<T>(
    context: &Context,
    end: Option<Instant>,
    timed_out: Why,
    answer: impl future::Future<Output = T>,
) -> Result<T, Refusal> {
    let cancelled = async {
        match &context.cancel {
            Some(cancel) => cancel.cancelled().await,
            None => future::pending().await,
        }
    };
    let timeout = async {
        match end {
            Some(end) => tokio::time::sleep_until(end).await,
            None => future::pending().await,
        }
    };
    tokio::select! {
        biased;
        _ = context.terminal.watch_reply() => {
            Err(context.check_connected().err().map_or_else(withdrawn, Refusal::new))
        }
        () = cancelled => Err(Refusal::new("cancelled")),
        reason = context.guard.wait_for_refusal() => Err(match reason {
            GuardRefusal::Deadline => timed_out.into(),
            _ => withdrawn(),
        }),
        () = timeout => Err(timed_out.into()),
        answer = answer => Ok(answer),
    }
}
