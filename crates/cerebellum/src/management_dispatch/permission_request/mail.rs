//! The module asks macOS for its own access to Mail, not for a helper's access.

use std::{sync::Arc, thread, time::Duration};

use tokio::{sync::oneshot, time::Instant};

use super::{reading, tasks::stopped, Reading, Row, State};
#[cfg(not(test))]
use crate::mail_address::automation::QUESTION;
use crate::{
    mail_address::automation::{Busy, Check, Question},
    Planes, TerminalArbiter,
};

const ROW: Row = Row::MailAutomation;
const CHECK_LIMIT: Duration = Duration::from_secs(1);

#[cfg(not(test))]
use cerebellum_macos::apple_mail::MailProcess as Process;

#[cfg(not(test))]
struct Backend;

#[cfg(not(test))]
impl Backend {
    fn find(&self, end: Instant) -> Option<Process> {
        Process::running(end.into_std()).ok()
    }

    fn read(&self, mail: &Process) -> State {
        observe(mail.permission().ok())
    }

    fn ask(&self, mail: Process) -> State {
        observe(mail.ask_permission().ok())
    }
}

fn observe(result: Option<i32>) -> State {
    match result {
        Some(0) => State::Granted,
        Some(-1743) => State::Denied,
        Some(-1744) => State::NotRequested,
        _ => State::Unknown,
    }
}

#[cfg(not(test))]
fn backend() -> Option<(Arc<Question>, Backend)> {
    Some((Arc::clone(&QUESTION), Backend))
}

#[cfg(test)]
use tests::{backend, Backend, Process};

async fn prepare(
    check: Check,
    backend: Backend,
    end: Instant,
) -> Option<(Check, Backend, Process, State)> {
    tokio::time::timeout_at(
        end,
        tokio::task::spawn_blocking(move || {
            let mail = backend.find(end)?;
            let state = backend.read(&mail);
            Some((check, backend, mail, state))
        }),
    )
    .await
    .ok()?
    .ok()?
}

pub(in crate::management_dispatch) async fn status() -> State {
    let Some((question, backend)) = backend() else {
        return State::Unknown;
    };
    let check = match question.check() {
        Ok(check) => check,
        Err(Busy::Asking) => return State::NotRequested,
        Err(Busy::Checking) => return State::Unknown,
    };
    prepare(check, backend, Instant::now() + CHECK_LIMIT)
        .await
        .map_or(State::Unknown, |(_, _, _, state)| state)
}

pub(super) async fn request(planes: &Planes) -> Reading {
    let Some(tasks) = &planes.permission_requests else {
        return reading(ROW, State::Unavailable);
    };
    let Some((question, backend)) = backend() else {
        return reading(ROW, State::Unknown);
    };
    let draining = planes.drain_signal.subscribe();
    let terminal = TerminalArbiter::current();
    let end = Instant::now() + CHECK_LIMIT;
    let end = end.min(
        crate::call_context::CALL_DEADLINE
            .try_with(|d| *d)
            .unwrap_or(end),
    );
    tasks
        .request(ROW, |stop, answer| async move {
            let stopped = || {
                stopped(&stop)
                    || stopped(&draining)
                    || terminal.as_ref().is_some_and(|call| call.gate.stopped())
                    || Instant::now() >= end
            };
            let state = request_once(question, backend, end, stopped).await;
            answer.send_replace(Some(reading(ROW, state)));
        })
        .await
}

async fn request_once(
    question: Arc<Question>,
    backend: Backend,
    end: Instant,
    stopped: impl Fn() -> bool,
) -> State {
    let check = loop {
        if stopped() {
            return State::Unknown;
        }
        match question.check() {
            Ok(check) => break check,
            Err(Busy::Asking) => return State::NotRequested,
            Err(Busy::Checking) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    let Some((check, backend, mail, state)) = prepare(check, backend, end).await else {
        return State::Unknown;
    };
    if state != State::NotRequested {
        return state;
    }
    let (answer, mut result) = oneshot::channel();
    check.asking();
    if stopped() {
        return State::Unknown;
    }
    // macOS may wait forever for the person. The module does not join this
    // thread, and the thread owns no route, module state, or held lock.
    if thread::Builder::new()
        .name("mail-automation-question".into())
        .spawn(move || {
            let _ = answer.send(backend.ask(mail));
            drop(check);
        })
        .is_err()
    {
        return State::Unknown;
    }
    result.try_recv().unwrap_or(State::NotRequested)
}

#[cfg(test)]
mod tests;
