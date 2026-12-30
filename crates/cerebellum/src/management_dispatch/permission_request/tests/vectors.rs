use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::*;

/// The recorded bodies. Each path is written out, so that the gate can see which
/// files this test reads.
const RECORDED: &[(&str, &[u8])] = &[
    (
        "calendar-denied-request.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/calendar-denied-request.json"
        ),
    ),
    (
        "calendar-denied-response.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/calendar-denied-response.json"
        ),
    ),
    (
        "calendar-request.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/calendar-request.json"),
    ),
    (
        "calendar-response.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/calendar-response.json"),
    ),
    (
        "contacts-request.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/contacts-request.json"),
    ),
    (
        "contacts-response.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/contacts-response.json"),
    ),
    (
        "contacts-unavailable-request.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/contacts-unavailable-request.json"
        ),
    ),
    (
        "contacts-unavailable-response.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/contacts-unavailable-response.json"
        ),
    ),
    (
        "invalid-request.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/invalid-request.json"),
    ),
    (
        "invalid-response.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/invalid-response.json"),
    ),
    (
        "reminders-request.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/reminders-request.json"),
    ),
    (
        "reminders-response.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/reminders-response.json"),
    ),
    (
        "screen-granted-request.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/screen-granted-request.json"
        ),
    ),
    (
        "screen-granted-response.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/screen-granted-response.json"
        ),
    ),
    (
        "screen-request.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/screen-request.json"),
    ),
    (
        "screen-response.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/screen-response.json"),
    ),
    (
        "screen-restart-request.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/screen-restart-request.json"
        ),
    ),
    (
        "screen-restart-response.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/screen-restart-response.json"
        ),
    ),
    (
        "screen-unknown-request.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/screen-unknown-request.json"
        ),
    ),
    (
        "screen-unknown-response.json",
        include_bytes!(
            "../../../../tests/vectors/permission-request-v1/screen-unknown-response.json"
        ),
    ),
    (
        "unstamped-request.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/unstamped-request.json"),
    ),
    (
        "unstamped-response.json",
        include_bytes!("../../../../tests/vectors/permission-request-v1/unstamped-response.json"),
    ),
];

fn recorded(file: &str) -> &'static [u8] {
    RECORDED
        .iter()
        .find_map(|(name, body)| (*name == file).then_some(*body))
        .unwrap_or_else(|| panic!("{file} isn't recorded"))
}

#[tokio::test]
async fn permission_request_matches_frozen_wire_vectors() {
    let mut samples = BTreeMap::new();
    macro_rules! vector {
        ($name:literal, $feature:literal, $permission:literal, $caller:expr, $ask:expr) => {{
            let request = serde_json::to_vec(&json!({"method": METHOD, "params": {
                "feature": $feature, "permission": $permission
            }})).unwrap();
            let response = exchange(&$caller, &request, $ask).await;
            for (file, actual, expected) in [
                (concat!($name, "-request.json"), request, recorded(concat!($name, "-request.json"))),
                (concat!($name, "-response.json"), response, recorded(concat!($name, "-response.json"))),
            ] {
                assert_eq!(actual, expected, "{file}");
                assert!(samples.insert(file, actual).is_none());
            }
        }};
    }
    let seen = |expected, state, relaunch_required| {
        move |row| {
            assert_eq!(row, expected);
            ready(Reading {
                row,
                state,
                relaunch_required,
            })
        }
    };
    use Row::*;
    use State::*;

    vector!(
        "screen",
        "computer-use",
        "screen-recording",
        desktop(),
        seen(ScreenRecording, NotRequested, None)
    );
    vector!(
        "calendar",
        "calendar",
        "calendars",
        desktop(),
        seen(Calendars, NotRequested, None)
    );
    vector!(
        "reminders",
        "reminders",
        "reminders",
        desktop(),
        seen(Reminders, NotRequested, None)
    );
    vector!(
        "contacts",
        "contacts",
        "contacts",
        desktop(),
        seen(Contacts, NotRequested, None)
    );
    vector!(
        "screen-granted",
        "computer-use",
        "screen-recording",
        desktop(),
        seen(ScreenRecording, Granted, Some(false))
    );
    vector!(
        "screen-restart",
        "computer-use",
        "screen-recording",
        desktop(),
        seen(ScreenRecording, Granted, Some(true))
    );
    vector!(
        "calendar-denied",
        "calendar",
        "calendars",
        desktop(),
        seen(Calendars, Denied, None)
    );
    vector!(
        "contacts-unavailable",
        "contacts",
        "contacts",
        desktop(),
        seen(Contacts, Unavailable, None)
    );
    vector!(
        "screen-unknown",
        "computer-use",
        "screen-recording",
        desktop(),
        seen(ScreenRecording, Unknown, None)
    );
    vector!(
        "invalid",
        "computer-use",
        "accessibility",
        desktop(),
        unexpected_ask
    );
    vector!(
        "unstamped",
        "computer-use",
        "screen-recording",
        AcceptedBindFacts {
            operator_app: None,
            ..desktop()
        },
        unexpected_ask
    );

    let sums: String = samples
        .iter()
        .map(|(name, bytes)| format!("{:x}  {name}\n", Sha256::digest(bytes)))
        .collect();
    assert_eq!(
        sums,
        include_str!("../../../../tests/vectors/permission-request-v1/SHA256SUMS")
    );
}
