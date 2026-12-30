use std::cell::Cell;

use super::*;

#[tokio::test]
async fn permission_request_never_starts_a_copy_when_the_running_grant_is_usable() {
    let reading = screen(|| async { Ok(State::Granted) }, async {
        panic!("a grant is already usable")
    })
    .await;
    assert_eq!(reading.state, State::Granted);
    assert_eq!(reading.relaunch_required, Some(false));
}

#[tokio::test]
async fn permission_request_reports_the_copy_result_and_rechecks_running_access_on_a_grant() {
    for (copied, after, expected, relaunch) in [
        (None, State::NotRequested, State::Unknown, None),
        (Some(false), State::NotRequested, State::NotRequested, None),
        (Some(true), State::NotRequested, State::Granted, Some(true)),
        (Some(true), State::Granted, State::Granted, Some(false)),
    ] {
        let asked = Cell::new(false);
        let reading = screen(
            || {
                std::future::ready(Ok(if asked.get() {
                    after
                } else {
                    State::NotRequested
                }))
            },
            async {
                assert!(!asked.replace(true));
                copied
            },
        )
        .await;
        assert!(asked.get());
        assert_eq!(reading.state, expected);
        assert_eq!(reading.relaunch_required, relaunch);
    }
}
