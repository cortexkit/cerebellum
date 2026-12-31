//! Attended checks of the native restart gate on one synthetic Mail process.

use std::{
    future::ready,
    sync::Arc,
    time::{Duration, Instant},
};

use cerebellum_core::activity::ActivityLog;
use cerebellum_macos::apple_mail::{AccountKind, AccountProperty, EventWindow, MailProcess};

use crate::mail_restart::{Ended, MailRestarts, Unmet};

use super::super::native_restart::NativeMail;

pub fn measure_restart(process: MailProcess, case: &str) -> Option<String> {
    let expected = match case {
        "window" => Some(Unmet::OtherWindow),
        "front" => Some(Unmet::MailInFront),
        "outbox" => Some(Unmet::MailInOutbox),
        "restart" => None,
        _ => return None,
    };
    if !super::attended_run_ready() {
        return None;
    }
    let process = process.never_asking();
    is_fixture(process).then_some(())?;
    let activity = ActivityLog::in_memory();
    let restarts = Arc::new(MailRestarts::default());
    restarts.connect(
        Arc::new(NativeMail::for_attended_process(process)),
        activity.clone(),
    );
    restarts.shorten_for_attended_check(Duration::from_secs(2));
    // Let the usual wait for an earlier submission expire before checking the
    // Outbox blocker; during that wait an ordinary submission can leave it.
    std::thread::sleep(restarts.left_for_the_last_email());
    let before = restarts.possible();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .ok()?;
    if let Some(expected) = expected {
        if before != Err(expected) {
            return None;
        }
        // Exercise the native check again without authorizing any quit event.
        let ended = runtime.block_on(restarts.restart(0).ended());
        if ended != Ended::NotAllowed || restarts.ended_runs() != 0 || !activity.lines().is_empty()
        {
            return None;
        }
        return Some(format!("restart refused: {expected:?}"));
    }

    before.ok()?;
    let front = cerebellum_macos::frontmost_process_id()?;
    let before = process.contents(&mut window()).ok()?;
    if before.outbox != 0 || !is_fixture(process) {
        return None;
    }
    let ended = runtime
        .block_on(
            restarts
                .restart(0)
                .unless(|| ready(Ok::<_, std::convert::Infallible>(()))),
        )
        .ok()?;
    if ended != Ended::Restarted
        || restarts.ended_runs() != 1
        || cerebellum_macos::frontmost_process_id()? != front
    {
        return None;
    }
    let new = MailProcess::running(Instant::now() + Duration::from_secs(5))
        .ok()?
        .never_asking();
    if new == process || !is_fixture(new) || super::made_by_programs(&new).ok()?.messages >= 10 {
        return None;
    }
    let after = new.contents(&mut window()).ok()?;
    if before.window_count != after.window_count
        || after.outbox != before.outbox
        || !activity.flush(Duration::from_secs(1))
    {
        return None;
    }
    let records = activity
        .lines()
        .lines()
        .filter(|line| line.contains("mail_restart"))
        .count();
    (records == 1).then_some(
        "restart replaced the process; focus, windows and outbox unchanged; one record".into(),
    )
}

fn is_fixture(process: MailProcess) -> bool {
    let Ok(inventory) = process.assigned_accounts(&mut window()) else {
        return false;
    };
    !inventory.incomplete
        && matches!(inventory.accounts.as_slice(), [account]
        if matches!(&account.enabled, AccountProperty::Value(true))
            && matches!(&account.incoming_server, AccountProperty::Value(Some(host)) if host == "127.0.0.1")
            && matches!(&account.addresses, AccountProperty::Value(addresses) if addresses == &["billing@example.com".to_owned()])
            && matches!(&account.kind, AccountProperty::Value(AccountKind::Imap)))
}

fn window() -> EventWindow {
    let duration = Duration::from_secs(8);
    EventWindow::new(Instant::now() + duration, duration)
}
