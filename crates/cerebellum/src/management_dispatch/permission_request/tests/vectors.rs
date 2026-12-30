use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::*;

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
                (concat!($name, "-request.json"), request, &include_bytes!(concat!("../../../../tests/vectors/permission-request-v1/", $name, "-request.json"))[..]),
                (concat!($name, "-response.json"), response, &include_bytes!(concat!("../../../../tests/vectors/permission-request-v1/", $name, "-response.json"))[..]),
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
