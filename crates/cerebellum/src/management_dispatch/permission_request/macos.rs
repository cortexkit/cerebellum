use std::future::Future;

use super::{reading, Reading, Row, State};
use crate::management_dispatch::permission_status::macos::computer_reading;

#[cfg(not(test))]
pub(super) async fn request(planes: &crate::Planes, row: Row) -> Reading {
    use cerebellum_ability::Token;
    use tokio::time::Instant;

    use super::tasks::{prompt_reading, stopped};
    use crate::{
        ability_helper::permission_prompt, permission_setup::restart::request_screen_copy,
    };

    let Some(tasks) = &planes.permission_requests else {
        return reading(row, State::Unavailable);
    };
    let computer = planes.computer.as_ref().ok().cloned();
    let draining = planes.drain_signal.subscribe();
    let terminal = crate::TerminalArbiter::current();
    let deadline = Instant::now() + crate::ability_source::SOURCE_LIMIT;
    let deadline = deadline.min(
        crate::call_context::CALL_DEADLINE
            .try_with(|d| *d)
            .unwrap_or(deadline),
    );
    tasks
        .request(row, |stop, answer| async move {
            let tearing_down = || stopped(&stop) || stopped(&draining);
            let stopped_before_request =
                || tearing_down() || terminal.as_ref().is_some_and(|call| call.gate.stopped());
            let token = match row {
                Row::ScreenRecording => {
                    let result = screen(
                        || async {
                            if stopped_before_request() {
                                return Err(());
                            }
                            tokio::time::timeout_at(deadline, running_screen(computer.as_deref()))
                                .await
                                .map_err(|_| ())?
                        },
                        async {
                            if stopped_before_request() {
                                return None;
                            }
                            let attribution = computer.as_deref()?.setup_attribution()?.to_owned();
                            let stop = stop.clone();
                            let draining = draining.clone();
                            let terminal = terminal.clone();
                            request_screen_copy(attribution, deadline, move || {
                                !stopped(&stop)
                                    && !stopped(&draining)
                                    && !terminal.as_ref().is_some_and(|call| call.gate.stopped())
                            })
                            .await
                        },
                    )
                    .await;
                    answer.send_replace(Some(result));
                    return;
                }
                Row::Calendars => Token::Calendar,
                Row::Reminders => Token::Reminders,
                Row::Contacts => Token::Contacts,
                _ => unreachable!("request parameters admit only requestable permissions"),
            };
            permission_prompt::ask(
                token,
                deadline,
                &stopped_before_request,
                &tearing_down,
                |start| {
                    answer.send_replace(Some(prompt_reading(row, start)));
                },
            )
            .await;
        })
        .await
}

#[cfg(not(test))]
async fn running_screen(
    plane: Option<&crate::computer_capability::RunningComputerPlane>,
) -> Result<State, ()> {
    use cerebellum_computer::platform::native::SetupPermission::ScreenRecording;

    let Some(plane) = plane else {
        return Ok(State::Unknown);
    };
    let observed = plane
        .setup_readings(vec![ScreenRecording])
        .await?
        .remove(&ScreenRecording)
        .ok_or(())?;
    Ok(crate::management_dispatch::permission_status::macos::state(
        observed,
    ))
}

async fn screen<F: Future<Output = Result<State, ()>>>(
    check: impl Fn() -> F,
    ask: impl Future<Output = Option<bool>>,
) -> Reading {
    let row = Row::ScreenRecording;
    let Ok(running) = check().await else {
        return reading(row, State::Unknown);
    };
    if matches!(running, State::Granted | State::Unavailable) {
        return computer_reading(row, running, false);
    }
    match ask.await {
        Some(true) => computer_reading(row, check().await.unwrap_or(State::Unknown), true),
        Some(false) => reading(row, State::NotRequested),
        None => reading(row, State::Unknown),
    }
}

#[cfg(test)]
mod tests;
