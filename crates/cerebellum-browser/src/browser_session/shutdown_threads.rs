use super::{BrowserSessions, SessionCell, ShutdownPlan};
use std::sync::Arc;
use std::time::Duration;

pub(super) fn run(
    sessions: &BrowserSessions,
    cells: &[Arc<SessionCell>],
    grace: Duration,
    plan: &ShutdownPlan,
) -> usize {
    // One thread per session keeps the total wait to the slowest session's wait.
    std::thread::scope(|scope| {
        let shutdowns: Vec<_> = cells
            .iter()
            .map(|cell| {
                scope.spawn(cerebellum_core::thread_entry::protect(move || {
                    sessions.shutdown_cell(cell, grace, plan)
                }))
            })
            .collect();
        shutdowns
            .into_iter()
            .map(|shutdown| {
                shutdown
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .filter(|left_running| *left_running)
            .count()
    })
}
