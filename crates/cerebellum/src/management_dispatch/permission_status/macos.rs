//! Only the module's own passive readings have running-image evidence.

use super::{Reading, Row, State};
use crate::{
    computer_capability::{
        permission_probe::{fresh_grants, seen_by_copy, Grants},
        RunningComputerPlane,
    },
    permission_setup::{planned_restart::Seen, restart::permission, Permission},
    Planes,
};
use cerebellum_computer::platform::native::{SetupPermission as Need, SetupPermissionStatus};
use std::{collections::BTreeMap, future::Future, sync::OnceLock};

fn need(row: Row) -> Option<Need> {
    match row {
        Row::Accessibility => Some(Need::Accessibility),
        Row::ScreenRecording => Some(Need::ScreenRecording),
        Row::InputMonitoring => Some(Need::InputMonitoring),
        // A signed reader already running at the same path can predate an
        // upgrade. Do not start a helper or use its cached availability here.
        Row::Calendars | Row::Reminders | Row::Contacts => None,
        Row::MailFullDiskAccess | Row::MailAutomation | Row::MessagesFullDiskAccess => None,
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        Row::NotesAutomation => None,
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        Row::NotesAccessibility => Some(Need::Accessibility),
    }
}

pub(in crate::management_dispatch) fn state(status: SetupPermissionStatus) -> State {
    match status {
        SetupPermissionStatus::Granted => State::Granted,
        SetupPermissionStatus::Denied => State::Denied,
        SetupPermissionStatus::NotRequested => State::NotRequested,
        SetupPermissionStatus::Unavailable => State::Unavailable,
        SetupPermissionStatus::Unknown => State::Unknown,
    }
}

pub(in crate::management_dispatch) fn computer_reading(
    row: Row,
    running: State,
    copy_granted: bool,
) -> Reading {
    let (state, relaunch_required) = match running {
        State::Granted => (State::Granted, Some(false)),
        _ if copy_granted => (State::Granted, Some(true)),
        state => (state, None),
    };
    Reading {
        row,
        state,
        relaunch_required,
    }
}

/// The page reads this while the person sets the switches. So a permission that
/// only needs a restart gets it, and the next reading says that it works.
pub(super) async fn probe(planes: &Planes, rows: Vec<Row>) -> Result<Vec<Reading>, ()> {
    let copy = OnceLock::new();
    let readings = look(planes.computer.as_deref().ok(), rows, &copy).await?;
    let seen = seen(&readings, copy.into_inner());
    planes.permission_setup.restart.saw(planes, &seen).await;
    Ok(readings)
}

fn seen(readings: &[Reading], copy: Option<Grants>) -> Vec<(Permission, Seen)> {
    readings
        .iter()
        .filter_map(|reading| {
            let need = need(reading.row)?;
            let seen = match reading.relaunch_required {
                Some(false) => Seen::Usable,
                _ => seen_by_copy(copy, need)?,
            };
            Some((permission(need), seen))
        })
        .collect()
}

/// `copy` gets the answer of a fresh copy of the program, if one was needed.
async fn look(
    plane: Option<&RunningComputerPlane>,
    rows: Vec<Row>,
    copy: &OnceLock<Grants>,
) -> Result<Vec<Reading>, ()> {
    read(
        rows,
        |needs| async move {
            match plane {
                Some(plane) => plane.setup_readings(needs).await,
                None => Ok(needs
                    .into_iter()
                    .map(|need| (need, SetupPermissionStatus::Unknown))
                    .collect()),
            }
        },
        || async {
            let grants = fresh_grants(plane?.setup_attribution()?).await?;
            Some(*copy.get_or_init(|| grants))
        },
    )
    .await
}

async fn read<F, G>(
    rows: Vec<Row>,
    check: impl FnOnce(Vec<Need>) -> F,
    fresh: impl FnOnce() -> G,
) -> Result<Vec<Reading>, ()>
where
    F: Future<Output = Result<BTreeMap<Need, SetupPermissionStatus>, ()>>,
    G: Future<Output = Option<Grants>>,
{
    let mut needs = Vec::new();
    for service in rows.iter().copied().filter_map(need) {
        if !needs.contains(&service) {
            needs.push(service);
        }
    }
    let readings = if needs.is_empty() {
        BTreeMap::new()
    } else {
        check(needs.clone()).await?
    };
    if readings.len() != needs.len() || !needs.iter().all(|need| readings.contains_key(need)) {
        return Err(());
    }
    let copy = if readings
        .values()
        .any(|status| *status != SetupPermissionStatus::Granted)
    {
        fresh().await
    } else {
        None
    };
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        if row == Row::MailAutomation {
            #[cfg(mail_source_reviewed)]
            let state = super::super::permission_request::mail::status().await;
            #[cfg(not(mail_source_reviewed))]
            let state = State::Unavailable;
            result.push(Reading {
                row,
                state,
                relaunch_required: None,
            });
            continue;
        }
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        if row == Row::NotesAutomation {
            result.push(Reading {
                row,
                state: notes_automation().await,
                relaunch_required: None,
            });
            continue;
        }
        result.push(match need(row) {
            Some(key) => computer_reading(
                row,
                state(*readings.get(&key).ok_or(())?),
                copy.is_some_and(|grants| grants.allows(key)),
            ),
            None => Reading {
                row,
                state: State::Unknown,
                relaunch_required: None,
            },
        });
    }
    Ok(result)
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
async fn notes_automation() -> State {
    if cfg!(test) {
        return State::Unknown;
    }
    tokio::task::spawn_blocking(|| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let process = cerebellum_macos::apple_notes::NotesProcess::running(end);
        // A status read doesn't start Notes or make macOS show a question.
        match process.and_then(|process| process.automation_status(false)) {
            Ok(0) => State::Granted,
            Ok(-1743) => State::Denied,
            Ok(-1744) => State::NotRequested,
            _ => State::Unknown,
        }
    })
    .await
    .unwrap_or(State::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management_dispatch::permission_status::collect_status;
    use serde_json::json;

    #[tokio::test]
    async fn a_missing_computer_plane_cannot_attribute_a_main_process_grant() {
        let copy = OnceLock::new();
        let response = collect_status(vec![Row::Accessibility], |rows| look(None, rows, &copy))
            .await
            .unwrap();
        assert_eq!(
            response,
            json!({"result":{"rows":[
                {"feature":"computer-use","permission":"accessibility","state":"unknown"}
            ]}})
        );
    }

    #[tokio::test]
    async fn a_checklist_for_readers_needs_no_computer_or_personal_data() {
        let copy = OnceLock::new();
        let response = collect_status(
            vec![
                Row::MailFullDiskAccess,
                Row::Contacts,
                Row::Calendars,
                Row::Reminders,
                Row::MessagesFullDiskAccess,
            ],
            |rows| look(None, rows, &copy),
        )
        .await
        .unwrap();
        assert_eq!(
            response,
            json!({"result":{"rows":[
                {"feature":"mail","permission":"full-disk-access","state":"unknown"},
                {"feature":"contacts","permission":"contacts","state":"unknown"},
                {"feature":"calendar","permission":"calendars","state":"unknown"},
                {"feature":"reminders","permission":"reminders","state":"unknown"},
                {"feature":"messages","permission":"full-disk-access","state":"unknown"}
            ]}})
        );
    }

    #[tokio::test]
    async fn mixed_status_uses_only_the_requested_native_readings() {
        let response = collect_status(
            vec![
                Row::InputMonitoring,
                Row::Calendars,
                Row::Accessibility,
                Row::ScreenRecording,
            ],
            |rows| {
                read(
                    rows,
                    |needs| async move {
                        assert_eq!(
                            needs,
                            [
                                Need::InputMonitoring,
                                Need::Accessibility,
                                Need::ScreenRecording
                            ]
                        );
                        Ok(BTreeMap::from([
                            (Need::Accessibility, SetupPermissionStatus::Granted),
                            (Need::ScreenRecording, SetupPermissionStatus::Unknown),
                            (Need::InputMonitoring, SetupPermissionStatus::NotRequested),
                        ]))
                    },
                    || async { None },
                )
            },
        )
        .await
        .unwrap();
        assert_eq!(
            response,
            json!({"result":{"rows":[
                {"feature":"computer-use","permission":"input-monitoring","state":"not_requested"},
                {"feature":"calendar","permission":"calendars","state":"unknown"},
                {"feature":"computer-use","permission":"accessibility","state":"granted","relaunch_required":false},
                {"feature":"computer-use","permission":"screen-recording","state":"unknown"}
            ]}})
        );
        for extra in [false, true] {
            let result = read(
                vec![Row::Accessibility],
                |_| async move {
                    let mut readings = BTreeMap::new();
                    if extra {
                        readings.insert(Need::Accessibility, SetupPermissionStatus::Granted);
                        readings.insert(Need::InputMonitoring, SetupPermissionStatus::Denied);
                    }
                    Ok(readings)
                },
                || async { panic!("a malformed provider reply must not start a copy") },
            )
            .await;
            assert!(result.is_err());
        }
    }

    #[tokio::test]
    async fn a_definite_no_is_off_but_a_missing_reading_is_unknown() {
        for (status, expected) in [
            (SetupPermissionStatus::NotRequested, "not_requested"),
            (SetupPermissionStatus::Unknown, "unknown"),
        ] {
            let response = collect_status(vec![Row::Accessibility, Row::ScreenRecording], |rows| {
                read(
                    rows,
                    |_| async {
                        Ok(BTreeMap::from([
                            (Need::Accessibility, status),
                            (Need::ScreenRecording, status),
                        ]))
                    },
                    || async { Grants::decode(b"CP1000\n") },
                )
            })
            .await
            .unwrap();
            assert_eq!(
                response,
                json!({"result":{"rows":[
                    {"feature":"computer-use","permission":"accessibility","state":expected},
                    {"feature":"computer-use","permission":"screen-recording","state":expected}
                ]}})
            );
        }
    }

    #[tokio::test]
    async fn a_grant_only_visible_to_the_copy_is_reported_as_pending_restart() {
        let response = collect_status(
            vec![
                Row::Accessibility,
                Row::ScreenRecording,
                Row::InputMonitoring,
            ],
            |rows| {
                read(
                    rows,
                    |_| async {
                        Ok(BTreeMap::from([
                            (Need::Accessibility, SetupPermissionStatus::Denied),
                            (Need::ScreenRecording, SetupPermissionStatus::Granted),
                            (Need::InputMonitoring, SetupPermissionStatus::NotRequested),
                        ]))
                    },
                    || async { Grants::decode(b"CP1100\n") },
                )
            },
        )
        .await
        .unwrap();
        assert_eq!(
            response,
            json!({"result":{"rows":[
                {"feature":"computer-use","permission":"accessibility","state":"granted","relaunch_required":true},
                {"feature":"computer-use","permission":"screen-recording","state":"granted","relaunch_required":false},
                {"feature":"computer-use","permission":"input-monitoring","state":"not_requested"}
            ]}})
        );
    }

    #[test]
    fn only_an_answer_of_the_copy_says_that_a_permission_is_off_or_waits() {
        let reading = |row, relaunch_required| Reading {
            row,
            state: State::Unknown,
            relaunch_required,
        };
        let readings = [
            reading(Row::Accessibility, Some(true)),
            reading(Row::ScreenRecording, Some(false)),
            reading(Row::InputMonitoring, None),
            reading(Row::Calendars, None),
        ];
        assert_eq!(
            seen(&readings, Grants::decode(b"CP1110\n")),
            [
                (Permission::Accessibility, Seen::Pending),
                (Permission::ScreenRecording, Seen::Usable),
                (Permission::InputMonitoring, Seen::Off),
            ]
        );
        assert_eq!(
            seen(&readings, None),
            [(Permission::ScreenRecording, Seen::Usable)]
        );
    }

    #[tokio::test]
    async fn already_granted_rows_do_not_start_a_copy() {
        let response = collect_status(vec![Row::Accessibility], |rows| {
            read(
                rows,
                |_| async {
                    Ok(BTreeMap::from([(
                        Need::Accessibility,
                        SetupPermissionStatus::Granted,
                    )]))
                },
                || async { panic!("a running grant needs no fresh copy") },
            )
        })
        .await
        .unwrap();
        assert_eq!(
            response,
            json!({"result":{"rows":[
                {"feature":"computer-use","permission":"accessibility","state":"granted","relaunch_required":false}
            ]}})
        );
    }
}
