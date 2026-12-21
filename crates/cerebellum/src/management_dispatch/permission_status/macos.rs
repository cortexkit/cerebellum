//! Only the module's own passive readings have running-image evidence.

use super::{Reading, Row, State};
use crate::computer_capability::RunningComputerPlane;
use cerebellum_computer::platform::native::{SetupPermission as Need, SetupPermissionStatus};
use std::{collections::BTreeMap, future::Future};

fn need(row: Row) -> Option<Need> {
    match row {
        Row::Accessibility => Some(Need::Accessibility),
        Row::ScreenRecording => Some(Need::ScreenRecording),
        Row::InputMonitoring => Some(Need::InputMonitoring),
        // A signed reader already running at the same path can predate an
        // upgrade. Do not start a helper or use its cached availability here.
        Row::Calendars | Row::Reminders | Row::Contacts => None,
        Row::MailFullDiskAccess | Row::MessagesFullDiskAccess => None,
    }
}

fn state(status: SetupPermissionStatus) -> State {
    match status {
        SetupPermissionStatus::Granted => State::Granted,
        SetupPermissionStatus::Denied => State::Denied,
        SetupPermissionStatus::NotRequested => State::NotRequested,
        SetupPermissionStatus::Unavailable => State::Unavailable,
        SetupPermissionStatus::Unknown => State::Unknown,
    }
}

pub(super) async fn probe(
    plane: Option<&RunningComputerPlane>,
    rows: Vec<Row>,
) -> Result<Vec<Reading>, ()> {
    read(rows, |needs| async move {
        match plane {
            Some(plane) => plane.setup_readings(needs).await,
            None => Ok(needs
                .into_iter()
                .map(|need| (need, SetupPermissionStatus::Unknown))
                .collect()),
        }
    })
    .await
}

async fn read<F>(rows: Vec<Row>, check: impl FnOnce(Vec<Need>) -> F) -> Result<Vec<Reading>, ()>
where
    F: Future<Output = Result<BTreeMap<Need, SetupPermissionStatus>, ()>>,
{
    let needs: Vec<_> = rows.iter().copied().filter_map(need).collect();
    let mut readings = if needs.is_empty() {
        BTreeMap::new()
    } else {
        check(needs).await?
    };
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        result.push(Reading {
            row,
            state: match need(row) {
                Some(key) => state(readings.remove(&key).ok_or(())?),
                None => State::Unknown,
            },
            relaunch_required: None,
        });
    }
    if !readings.is_empty() {
        return Err(());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management_dispatch::permission_status::collect_status;
    use serde_json::json;

    #[tokio::test]
    async fn a_missing_computer_plane_cannot_attribute_a_main_process_grant() {
        let response = collect_status(vec![Row::Accessibility], |rows| probe(None, rows))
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
        let response = collect_status(
            vec![
                Row::MailFullDiskAccess,
                Row::Contacts,
                Row::Calendars,
                Row::Reminders,
                Row::MessagesFullDiskAccess,
            ],
            |rows| probe(None, rows),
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
                read(rows, |needs| async move {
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
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(
            response,
            json!({"result":{"rows":[
                {"feature":"computer-use","permission":"input-monitoring","state":"not_requested"},
                {"feature":"calendar","permission":"calendars","state":"unknown"},
                {"feature":"computer-use","permission":"accessibility","state":"granted"},
                {"feature":"computer-use","permission":"screen-recording","state":"unknown"}
            ]}})
        );
        for extra in [false, true] {
            let result = read(vec![Row::Accessibility], |_| async move {
                let mut readings = BTreeMap::new();
                if extra {
                    readings.insert(Need::Accessibility, SetupPermissionStatus::Granted);
                    readings.insert(Need::InputMonitoring, SetupPermissionStatus::Denied);
                }
                Ok(readings)
            })
            .await;
            assert!(result.is_err());
        }
    }
}
