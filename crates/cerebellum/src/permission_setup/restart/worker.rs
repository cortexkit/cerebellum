use std::{
    io::Read,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use tokio::sync::watch;

use super::{Grants, ANSWER_LEN};

const BUDGET: Duration = Duration::from_secs(1);
const REUSE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Probe(Arc<Mutex<Option<Flight>>>);

struct Flight {
    attribution: String,
    deadline: Instant,
    answer: watch::Receiver<Option<Grants>>,
    finished: Option<Instant>,
}

impl Probe {
    pub(super) async fn read(
        &self,
        attribution: &str,
        caller_deadline: Instant,
        launch: impl FnOnce(String, Instant) -> Option<Grants> + Send + 'static,
    ) -> Option<Grants> {
        let now = Instant::now();
        if now >= caller_deadline {
            return None;
        }
        let (deadline, mut receiver) = {
            let mut slot = self.0.lock().unwrap();
            if let Some(flight) = slot.as_ref().filter(|flight| {
                flight.finished.is_none_or(|finished| {
                    flight.attribution == attribution && now.duration_since(finished) < REUSE
                })
            }) {
                if flight.attribution != attribution {
                    return None;
                }
                if flight.finished.is_some() {
                    return *flight.answer.borrow();
                }
                (flight.deadline, flight.answer.clone())
            } else {
                let deadline = now + BUDGET;
                let attribution = attribution.to_owned();
                let (send, answer) = watch::channel(None);
                *slot = Some(Flight {
                    attribution: attribution.clone(),
                    deadline,
                    answer: answer.clone(),
                    finished: None,
                });
                let slot = Arc::clone(&self.0);
                // Requests only wait for the answer. This task keeps the slot
                // until cleanup finishes even when every waiting request is gone.
                tokio::spawn(async move {
                    let result = tokio::task::spawn_blocking(move || launch(attribution, deadline))
                        .await
                        .ok()
                        .flatten();
                    let finished = Instant::now();
                    let mut slot = slot.lock().unwrap();
                    send.send_replace(result.filter(|_| finished < deadline));
                    if let Some(flight) = slot.as_mut() {
                        flight.finished = Some(finished);
                    }
                });
                (deadline, answer)
            }
        };
        tokio::time::timeout_at(caller_deadline.min(deadline).into(), receiver.changed())
            .await
            .ok()?
            .ok()?;
        let answer = receiver.borrow();
        *answer
    }
}

pub(crate) async fn fresh_grants(attribution: &str) -> Option<Grants> {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    let deadline = crate::call_context::CALL_DEADLINE
        .try_with(|deadline| deadline.into_std())
        .unwrap_or_else(|_| Instant::now() + BUDGET);
    PROBE
        .get_or_init(Probe::default)
        .read(attribution, deadline, launch_copy)
        .await
}

#[cfg(test)]
fn launch_copy(_: String, _: Instant) -> Option<Grants> {
    None
}

#[cfg(not(test))]
fn launch_copy(attribution: String, deadline: Instant) -> Option<Grants> {
    launch_verified_copy(&attribution, super::ARG, deadline, || true, read_answer)
}

#[cfg(not(test))]
pub(crate) async fn request_screen_copy(
    attribution: String,
    caller_deadline: tokio::time::Instant,
    still_wanted: impl Fn() -> bool + Send + 'static,
) -> Option<bool> {
    let deadline = caller_deadline
        .into_std()
        .min(Instant::now() + Duration::from_secs(5));
    tokio::task::spawn_blocking(move || {
        launch_verified_copy(
            &attribution,
            super::SCREEN_REQUEST_ARG,
            deadline,
            still_wanted,
            read_screen_answer,
        )
        .filter(|_| Instant::now() < deadline)
    })
    .await
    .ok()?
}

#[cfg(not(test))]
fn launch_verified_copy<T>(
    attribution: &str,
    arg: &str,
    deadline: Instant,
    still_wanted: impl Fn() -> bool,
    decode: impl FnOnce(std::os::unix::net::UnixStream) -> Option<T>,
) -> Option<T> {
    use std::{path::Path, process};

    use cerebellum_computer::platform::native::setup_attribution_is_current;
    use cerebellum_macos::{
        executed_image_identity, installed_image_identity, responsible_pid,
        spawn_barred_stdout_until,
    };

    let executable = Path::new(attribution);
    let pid = process::id();
    // The passive provider checks startup attribution against the current
    // responsible path and PID. A path match alone cannot detect an update.
    if !still_wanted() || !setup_attribution_is_current(attribution) {
        return None;
    }
    try_verified(
        deadline,
        || executed_image_identity(pid).ok(),
        || installed_image_identity(executable),
        |running| {
            if !still_wanted() || !setup_attribution_is_current(attribution) {
                return None;
            }
            let (child, output) =
                spawn_barred_stdout_until(executable, arg.into(), deadline).ok()?;
            let child_pid = child.generation().pid;
            let mut child = release_verified(
                running,
                || executed_image_identity(child_pid).ok(),
                || responsible_pid(child_pid) == Some(child_pid),
                || Instant::now() < deadline && still_wanted(),
                || child.release().ok(),
            )?;
            if child.exit_status_until(deadline) != Some(0) {
                return None;
            }
            decode(output)
        },
    )
}

pub(super) fn try_verified<T: Eq, U>(
    deadline: Instant,
    running: impl FnOnce() -> Option<T>,
    installed: impl FnOnce() -> Option<T>,
    launch: impl FnOnce(&T) -> Option<U>,
) -> Option<U> {
    if Instant::now() >= deadline {
        return None;
    }
    let running = running()?;
    if installed().as_ref() != Some(&running) || Instant::now() >= deadline {
        return None;
    }
    launch(&running)
}

// A replacement can race the on-disk read. The child cannot run its first
// instruction before its mapped image and responsible process are verified.
pub(super) fn release_verified<T: Eq, U>(
    running: &T,
    mapped_image: impl FnOnce() -> Option<T>,
    responsible: impl FnOnce() -> bool,
    still_wanted: impl FnOnce() -> bool,
    release: impl FnOnce() -> Option<U>,
) -> Option<U> {
    if mapped_image().as_ref() != Some(running) || !responsible() || !still_wanted() {
        return None;
    }
    release()
}

pub(super) fn read_answer(output: impl Read) -> Option<Grants> {
    Grants::decode(&read_bounded(output, ANSWER_LEN)?)
}

pub(super) fn read_screen_answer(output: impl Read) -> Option<bool> {
    match read_bounded(output, super::SCREEN_ANSWER_LEN)?.as_slice() {
        b"SR10\n" => Some(false),
        b"SR11\n" => Some(true),
        _ => None,
    }
}

fn read_bounded(output: impl Read, len: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    output.take((len + 1) as u64).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}
