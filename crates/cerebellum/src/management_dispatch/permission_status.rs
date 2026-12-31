//! Read-only permission evidence for the local Desktop checklist.

use std::{collections::HashMap, fmt, future::Future};

use serde::{de, Deserialize, Serialize};
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

use super::ability_access;
use crate::{AcceptedBindFacts, ModuleError, Planes, RouteSurface, TerminalArbiter};

#[cfg(target_os = "macos")]
pub(super) mod macos;

pub(super) const METHOD: &str = "permission.status";
const ALL_FEATURES: &[&str] = &[
    "computer-use",
    "calendar",
    "reminders",
    "contacts",
    "mail",
    "messages",
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    "notes",
];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Row {
    Accessibility,
    ScreenRecording,
    InputMonitoring,
    Calendars,
    Reminders,
    Contacts,
    MailFullDiskAccess,
    MailAutomation,
    MessagesFullDiskAccess,
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    NotesAutomation,
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    NotesAccessibility,
}

impl Row {
    const ALL: [Self; 8 + 2 * cfg!(all(notes_reviewed, organizer_changes_reviewed)) as usize] = [
        Self::Accessibility,
        Self::ScreenRecording,
        Self::InputMonitoring,
        Self::Calendars,
        Self::Reminders,
        Self::Contacts,
        Self::MailFullDiskAccess,
        Self::MessagesFullDiskAccess,
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        Self::NotesAutomation,
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        Self::NotesAccessibility,
    ];

    fn pair(self) -> (&'static str, &'static str) {
        match self {
            Self::Accessibility => ("computer-use", "accessibility"),
            Self::ScreenRecording => ("computer-use", "screen-recording"),
            Self::InputMonitoring => ("computer-use", "input-monitoring"),
            Self::Calendars => ("calendar", "calendars"),
            Self::Reminders => ("reminders", "reminders"),
            Self::Contacts => ("contacts", "contacts"),
            Self::MailFullDiskAccess => ("mail", "full-disk-access"),
            Self::MailAutomation => ("mail", "automation"),
            Self::MessagesFullDiskAccess => ("messages", "full-disk-access"),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            Self::NotesAutomation => ("notes", "automation"),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            Self::NotesAccessibility => ("notes", "accessibility"),
        }
    }

    fn full_disk_access(self) -> bool {
        matches!(
            self,
            Self::MailFullDiskAccess | Self::MessagesFullDiskAccess
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    #[cfg(any(test, target_os = "macos"))]
    Granted,
    #[cfg(any(test, target_os = "macos"))]
    Denied,
    #[cfg(any(test, target_os = "macos"))]
    NotRequested,
    Unavailable,
    Unknown,
}

#[derive(Clone, Copy)]
pub(super) struct Reading {
    pub(super) row: Row,
    pub(super) state: State,
    pub(super) relaunch_required: Option<bool>,
}

// Derived structs also accept positional sequences unless deserialization
// is restricted to maps. Keep the original map so repeated keys are visible.
#[derive(Deserialize)]
#[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
pub(super) struct Object<T>(#[serde(deserialize_with = "object")] pub(super) T);

fn object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: de::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct ObjectVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<P> {
    method: String,
    params: Object<P>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    #[serde(deserialize_with = "bounded_rows")]
    rows: Vec<Object<Pair>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pair {
    feature: String,
    permission: String,
}

impl Pair {
    fn matches(&self, row: Row) -> bool {
        row.pair() == (self.feature.as_str(), self.permission.as_str())
    }

    pub(super) fn row(&self, allowed: &[Row]) -> Result<Row, ()> {
        allowed
            .iter()
            .copied()
            .find(|row| self.matches(*row))
            .ok_or(())
    }
}

pub(super) fn parse<P: for<'de> Deserialize<'de>>(body: &[u8], method: &str) -> Result<P, ()> {
    let body = std::str::from_utf8(body).map_err(|_| ())?;
    let Object(Request {
        method: actual,
        params: Object(params),
    }) = serde_json::from_str::<Object<Request<P>>>(body).map_err(|_| ())?;
    (actual == method).then_some(params).ok_or(())
}

fn bounded_rows<'de, D: de::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Object<Pair>>, D::Error> {
    struct Rows;

    impl<'de> de::Visitor<'de> for Rows {
        type Value = Vec<Object<Pair>>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                formatter,
                "an array of one to {} permission pairs",
                Row::ALL.len()
            )
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            while rows.len() < Row::ALL.len() {
                match seq.next_element()? {
                    Some(row) => rows.push(row),
                    None if !rows.is_empty() => return Ok(rows),
                    None => return Err(de::Error::invalid_length(0, &self)),
                }
            }
            if seq.next_element::<de::IgnoredAny>()?.is_some() {
                return Err(de::Error::invalid_length(rows.len() + 1, &self));
            }
            Ok(rows)
        }
    }

    deserializer.deserialize_seq(Rows)
}

fn requested_rows(body: &[u8], supported_features: &[&str]) -> Result<Vec<Row>, ()> {
    let Params { rows: pairs } = parse(body, METHOD)?;
    let mut rows = Vec::with_capacity(pairs.len());
    for Object(pair) in pairs {
        // Mail Automation is opt-in. The existing checklist and batch bound
        // keep the same rows as before.
        let row = if pair.matches(Row::MailAutomation) {
            Row::MailAutomation
        } else {
            pair.row(&Row::ALL)?
        };
        if !supported_features.contains(&row.pair().0) || rows.contains(&row) {
            return Err(());
        }
        rows.push(row);
    }
    Ok(rows)
}

#[derive(Serialize)]
pub(super) struct StatusRow {
    feature: &'static str,
    permission: &'static str,
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    relaunch_required: Option<bool>,
}

impl StatusRow {
    pub(super) fn new(row: Row, state: State, relaunch_required: Option<bool>) -> Self {
        let (feature, permission) = row.pair();
        Self {
            feature,
            permission,
            state,
            relaunch_required,
        }
    }
}

async fn collect_status<F>(rows: Vec<Row>, probe: impl FnOnce(Vec<Row>) -> F) -> Result<Value, ()>
where
    F: Future<Output = Result<Vec<Reading>, ()>>,
{
    // Full Disk Access has no safe status probe; even a backend answer for
    // one of its rows is unsolicited and invalidates the batch.
    let queried: Vec<_> = rows
        .iter()
        .copied()
        .filter(|row| !row.full_disk_access())
        .collect();
    let mut by_row = HashMap::new();
    if !queried.is_empty() {
        let readings = probe(queried.clone()).await?;
        if readings.len() != queried.len() {
            return Err(());
        }
        for reading in readings {
            if !queried.contains(&reading.row) || by_row.insert(reading.row, reading).is_some() {
                return Err(());
            }
        }
    }

    let statuses = rows
        .into_iter()
        .map(|row| {
            let (state, relaunch_required) = if row.full_disk_access() {
                (State::Unknown, None)
            } else {
                let reading = by_row.remove(&row).ok_or(())?;
                (reading.state, reading.relaunch_required)
            };
            Ok(StatusRow::new(row, state, relaunch_required))
        })
        .collect::<Result<Vec<_>, ()>>()?;
    Ok(json!({"result": {"rows": statuses}}))
}

pub(super) async fn serve(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    _planes: &Planes,
) -> Result<(), ModuleError> {
    // The person may have allowed Accessibility just now, which the watch for
    // permission windows needs.
    #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
    if ability_access::desktop_operator(facts) {
        _planes.permission_notices.look_again();
    }
    #[cfg(all(test, not(target_os = "macos")))]
    if let Ok(probe) = tests::entry::PROBE.try_with(|probe| *probe) {
        return handle(
            frame,
            writer,
            facts,
            ALL_FEATURES,
            Some(|rows| std::future::ready(probe(rows))),
        )
        .await;
    }

    #[cfg(target_os = "macos")]
    let probe = Some(|rows| macos::probe(_planes, rows));
    #[cfg(not(target_os = "macos"))]
    let probe = None::<fn(Vec<Row>) -> std::future::Ready<Result<Vec<Reading>, ()>>>;

    handle(frame, writer, facts, ALL_FEATURES, probe).await
}

/// Serve a management request using the daemon's accepted bind facts.
/// Without a platform backend, every valid row is unavailable.
async fn handle<F>(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    supported_features: &[&str],
    probe: Option<impl FnOnce(Vec<Row>) -> F>,
) -> Result<(), ModuleError>
where
    F: Future<Output = Result<Vec<Reading>, ()>>,
{
    respond_to_desktop(frame, writer, facts, || async {
        match requested_rows(&frame.body, supported_features) {
            Err(()) => ability_access::refusal("invalid_request"),
            Ok(rows) => match probe {
                Some(probe) => collect_status(rows, probe)
                    .await
                    .unwrap_or_else(|()| ability_access::refusal("backend_unavailable")),
                None => {
                    let rows: Vec<_> = rows
                        .into_iter()
                        .map(|row| StatusRow::new(row, State::Unavailable, None))
                        .collect();
                    json!({"result": {"rows": rows}})
                }
            },
        }
    })
    .await
}

pub(super) async fn respond_to_desktop<F: Future<Output = Value>>(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    reply: impl FnOnce() -> F,
) -> Result<(), ModuleError> {
    if frame.header.ty != FrameType::Request || frame.header.channel == 0 {
        return Ok(());
    }

    let terminal = TerminalArbiter::current();
    let stopped = || terminal.as_ref().is_some_and(|call| call.gate.stopped());
    if stopped() {
        return Ok(());
    }
    let respond = async {
        let reply = if facts.surface != RouteSurface::Management
            || facts.scope.is_some()
            || facts.paired_device.is_some()
            || !ability_access::desktop_operator(facts)
        {
            ability_access::refusal("operator_authority_required")
        } else {
            reply().await
        };
        if stopped() {
            return Ok(());
        }
        let h = &frame.header;
        crate::send_tool_response(writer, h.ver, h.channel, h.epoch, h.corr, reply).await
    };

    if let Some(terminal) = &terminal {
        tokio::select! {
            biased;
            _ = terminal.watch_reply() => Ok(()),
            result = respond => result,
        }
    } else {
        respond.await
    }
}

#[cfg(test)]
pub(super) mod tests;
