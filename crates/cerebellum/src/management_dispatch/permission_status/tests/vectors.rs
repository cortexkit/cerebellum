use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::*;

const ALL_EIGHT: &[u8] = br#"{"method":"permission.status","params":{"rows":[{"feature":"mail","permission":"full-disk-access"},{"feature":"contacts","permission":"contacts"},{"feature":"computer-use","permission":"accessibility"},{"feature":"computer-use","permission":"screen-recording"},{"feature":"calendar","permission":"calendars"},{"feature":"messages","permission":"full-disk-access"},{"feature":"computer-use","permission":"input-monitoring"},{"feature":"reminders","permission":"reminders"}]}}"#;
const COMPUTER_USE: &[u8] = br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"},{"feature":"computer-use","permission":"screen-recording"},{"feature":"computer-use","permission":"input-monitoring"}]}}"#;
const INVALID: &[u8] = br#"{"method":"permission.status","params":{"rows":[]}}"#;

async fn wire_samples() -> BTreeMap<&'static str, Vec<u8>> {
    use Row::{Accessibility, Calendars, Contacts, InputMonitoring, Reminders, ScreenRecording};

    let trusted = desktop();
    let granted_request = request(POSITIVE_REQUEST);
    let granted = exchange(
        &granted_request,
        &trusted,
        &["computer-use"],
        |rows| async move {
            assert_eq!(rows, [Accessibility]);
            Ok(vec![reading(Accessibility, State::Granted, Some(false))])
        },
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&granted.body).unwrap(),
        serde_json::from_slice::<Value>(POSITIVE_RESPONSE).unwrap()
    );

    let restart_request = request(POSITIVE_REQUEST);
    let restart = exchange(
        &restart_request,
        &trusted,
        &["computer-use"],
        |rows| async move {
            assert_eq!(rows, [Accessibility]);
            Ok(vec![reading(Accessibility, State::Granted, Some(true))])
        },
    )
    .await;

    let all_request = request(ALL_EIGHT);
    let all_eight = exchange(&all_request, &trusted, ALL_FEATURES, |rows| async move {
        assert_eq!(
            rows,
            [
                Contacts,
                Accessibility,
                ScreenRecording,
                Calendars,
                InputMonitoring,
                Reminders
            ]
        );
        Ok(vec![
            reading(ScreenRecording, State::Unknown, None),
            reading(Accessibility, State::Granted, Some(false)),
            reading(Reminders, State::Unknown, None),
            reading(Calendars, State::Denied, Some(true)),
            reading(Contacts, State::Unavailable, None),
            reading(InputMonitoring, State::NotRequested, None),
        ])
    })
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&all_eight.body).unwrap(),
        json!({"result":{"rows":[
            {"feature":"mail","permission":"full-disk-access","state":"unknown"},
            {"feature":"contacts","permission":"contacts","state":"unavailable"},
            {"feature":"computer-use","permission":"accessibility","state":"granted","relaunch_required":false},
            {"feature":"computer-use","permission":"screen-recording","state":"unknown"},
            {"feature":"calendar","permission":"calendars","state":"denied","relaunch_required":true},
            {"feature":"messages","permission":"full-disk-access","state":"unknown"},
            {"feature":"computer-use","permission":"input-monitoring","state":"not_requested"},
            {"feature":"reminders","permission":"reminders","state":"unknown"}
        ]}})
    );

    // As macOS answers before the person did anything, and after somebody switched
    // Input Monitoring off for the program.
    let computer_request = request(COMPUTER_USE);
    let mut computer = Vec::new();
    for states in [
        [State::Unknown, State::Unknown, State::NotRequested],
        [State::Granted, State::Granted, State::Denied],
    ] {
        let features = &["computer-use"];
        let probe = |rows: Vec<Row>| async move {
            assert_eq!(rows, [Accessibility, ScreenRecording, InputMonitoring]);
            let running = |state| matches!(state, State::Granted).then_some(false);
            let read = |(row, state)| reading(row, state, running(state));
            Ok(rows.into_iter().zip(states).map(read).collect())
        };
        computer.push(exchange(&computer_request, &trusted, features, probe).await);
    }
    let [nothing_yet, switched_off] = <[_; 2]>::try_from(computer).ok().unwrap();

    let invalid_request = request(INVALID);
    let invalid = exchange(&invalid_request, &trusted, ALL_FEATURES, no_probe).await;
    assert_eq!(invalid.body.as_slice(), br#"{"outcome":"invalid_request"}"#);

    let unstamped_request = request(POSITIVE_REQUEST);
    let refused = exchange(&unstamped_request, &unstamped(), ALL_FEATURES, no_probe).await;
    assert_eq!(
        refused.body.as_slice(),
        br#"{"outcome":"operator_authority_required"}"#
    );

    BTreeMap::from([
        ("desktop-granted-request.json", granted_request.body),
        ("desktop-granted-response.json", granted.body),
        ("desktop-granted-restart-request.json", restart_request.body),
        ("desktop-granted-restart-response.json", restart.body),
        ("desktop-all-eight-request.json", all_request.body),
        ("desktop-all-eight-response.json", all_eight.body),
        (
            "desktop-computer-use-nothing-yet-request.json",
            computer_request.body.clone(),
        ),
        (
            "desktop-computer-use-nothing-yet-response.json",
            nothing_yet.body,
        ),
        (
            "desktop-input-monitoring-off-request.json",
            computer_request.body,
        ),
        (
            "desktop-input-monitoring-off-response.json",
            switched_off.body,
        ),
        ("desktop-invalid-request.json", invalid_request.body),
        ("desktop-invalid-response.json", invalid.body),
        (
            "unstamped-direct-refused-request.json",
            unstamped_request.body,
        ),
        ("unstamped-direct-refused-response.json", refused.body),
    ])
}

#[tokio::test]
async fn permission_status_matches_frozen_wire_vectors() {
    let samples = wire_samples().await;
    let frozen: &[(&str, &[u8])] = &[
        (
            "desktop-all-eight-request.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-all-eight-request.json"),
        ),
        (
            "desktop-all-eight-response.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-all-eight-response.json"),
        ),
        (
            "desktop-granted-request.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-granted-request.json"),
        ),
        (
            "desktop-granted-response.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-granted-response.json"),
        ),
        (
            "desktop-granted-restart-request.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-granted-restart-request.json"),
        ),
        (
            "desktop-granted-restart-response.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-granted-restart-response.json"),
        ),
        (
            "desktop-computer-use-nothing-yet-request.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-computer-use-nothing-yet-request.json"),
        ),
        (
            "desktop-computer-use-nothing-yet-response.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-computer-use-nothing-yet-response.json"),
        ),
        (
            "desktop-input-monitoring-off-request.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-input-monitoring-off-request.json"),
        ),
        (
            "desktop-input-monitoring-off-response.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-input-monitoring-off-response.json"),
        ),
        (
            "desktop-invalid-request.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-invalid-request.json"),
        ),
        (
            "desktop-invalid-response.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/desktop-invalid-response.json"),
        ),
        (
            "unstamped-direct-refused-request.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/unstamped-direct-refused-request.json"),
        ),
        (
            "unstamped-direct-refused-response.json",
            include_bytes!("../../../../tests/vectors/permission-status-v1/unstamped-direct-refused-response.json"),
        ),
    ];
    assert_eq!(samples.len(), frozen.len());
    for (name, body) in frozen {
        assert_eq!(samples[*name], *body, "{name}");
    }
    let checksums: String = samples
        .iter()
        .map(|(name, bytes)| format!("{:x}  {name}\n", Sha256::digest(bytes)))
        .collect();
    assert_eq!(
        checksums.as_bytes(),
        include_bytes!("../../../../tests/vectors/permission-status-v1/SHA256SUMS")
    );
}
