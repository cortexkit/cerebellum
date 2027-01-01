//! Operator-initiated permission requests, separate from passive evidence.

use std::future::Future;

use serde_json::{json, Value};
use subc_protocol::Frame;
use tokio::sync::mpsc;

use super::{
    ability_access::refusal,
    permission_status::{parse, respond_to_desktop, Pair, Reading, Row, State, StatusRow},
};
use crate::{AcceptedBindFacts, ModuleError, Planes};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(mail_source_reviewed)]
pub(super) mod mail;
#[cfg(any(target_os = "macos", test))]
mod tasks;
#[cfg(any(target_os = "macos", test))]
pub(crate) use tasks::Tasks;

pub(super) const METHOD: &str = "permission.request";
const ROWS: [Row; 5] = [
    Row::ScreenRecording,
    Row::Calendars,
    Row::Reminders,
    Row::Contacts,
    Row::MailAutomation,
];

pub(super) async fn serve(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    _planes: &Planes,
) -> Result<(), ModuleError> {
    #[cfg(test)]
    if let Ok(ask) = tests::ASK.try_with(|ask| *ask) {
        return handle(frame, writer, facts, |row| std::future::ready(ask(row))).await;
    }

    handle(frame, writer, facts, |row| async move {
        // A synthetic desktop must not open the operator's permission dialog.
        #[cfg(all(target_os = "macos", module_fixtures))]
        if _planes.desktop_fixture {
            return reading(row, State::Unavailable);
        }
        if row == Row::MailAutomation {
            #[cfg(mail_source_reviewed)]
            return mail::request(_planes).await;
            #[cfg(not(mail_source_reviewed))]
            return reading(row, State::Unavailable);
        }
        #[cfg(all(target_os = "macos", not(test)))]
        return macos::request(_planes, row).await;
        #[cfg(any(not(target_os = "macos"), test))]
        reading(row, State::Unavailable)
    })
    .await
}

async fn handle<F: Future<Output = Reading>>(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    ask: impl FnOnce(Row) -> F,
) -> Result<(), ModuleError> {
    respond_to_desktop(frame, writer, facts, || async {
        match parse::<Pair>(&frame.body, METHOD).and_then(|pair| pair.row(&ROWS)) {
            Ok(row) => answer(ask(row).await),
            Err(()) => refusal("invalid_request"),
        }
    })
    .await
}

fn answer(reading: Reading) -> Value {
    json!({"result": {"rows": [StatusRow::new(reading.row, reading.state, reading.relaunch_required)]}})
}

fn reading(row: Row, state: State) -> Reading {
    Reading {
        row,
        state,
        relaunch_required: None,
    }
}

#[cfg(test)]
mod tests;
