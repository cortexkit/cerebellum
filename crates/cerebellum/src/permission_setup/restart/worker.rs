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
    use std::{path::Path, process};

    use cerebellum_computer::platform::native::setup_attribution_is_current;
    use cerebellum_macos::{
        executed_image_identity, installed_image_identity, responsible_pid,
        spawn_barred_stdout_until,
    };

    let executable = Path::new(&attribution);
    let pid = process::id();
    // The passive provider checks startup attribution against the current
    // responsible path and PID. A path match alone cannot detect an update.
    if !setup_attribution_is_current(&attribution) {
        return None;
    }
    try_verified(
        deadline,
        || executed_image_identity(pid).ok(),
        || installed_image_identity(executable),
        |running| {
            if !setup_attribution_is_current(&attribution) {
                return None;
            }
            let (child, output) =
                spawn_barred_stdout_until(executable, super::ARG.into(), deadline).ok()?;
            let child_pid = child.generation().pid;
            // A replacement can race the on-disk read. The child cannot run its
            // first instruction until this second identity check passes.
            if executed_image_identity(child_pid).ok().as_ref() != Some(running)
                || responsible_pid(child_pid) != Some(child_pid)
                || Instant::now() >= deadline
            {
                return None;
            }
            let mut child = child.release().ok()?;
            let remaining = deadline.checked_duration_since(Instant::now())?;
            if !child.watch_exit().ok()?.wait(remaining).ok()? || child.try_wait_status() != Some(0)
            {
                return None;
            }
            read_answer(output)
        },
    )
}

pub(super) fn try_verified<T: Eq>(
    deadline: Instant,
    running: impl FnOnce() -> Option<T>,
    installed: impl FnOnce() -> Option<T>,
    launch: impl FnOnce(&T) -> Option<Grants>,
) -> Option<Grants> {
    if Instant::now() >= deadline {
        return None;
    }
    let running = running()?;
    if installed().as_ref() != Some(&running) || Instant::now() >= deadline {
        return None;
    }
    launch(&running)
}

pub(super) fn read_answer(output: impl Read) -> Option<Grants> {
    let mut bytes = Vec::new();
    output
        .take((ANSWER_LEN + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Grants::decode(&bytes)
}
