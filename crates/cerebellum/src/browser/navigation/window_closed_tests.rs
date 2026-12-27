use super::actuation::Input;
use super::test_support::FakeClock;
use super::tests::attached_driver;
use super::*;
use serde_json::json;

fn detached(session: &str) -> Value {
    json!({"method":"Target.detachedFromTarget","params":{"sessionId":session}})
}

fn missing_session(id: u64) -> Value {
    json!({"id":id,"error":{"code":-32001,"message":"Session with given id not found."}})
}

#[test]
fn idle_root_detach_retires_the_owned_page_but_not_for_other_sessions() {
    let mut nested = detached("session-own");
    nested["sessionId"] = json!("child");
    let mut driver = attached_driver([detached("other"), nested, detached("session-own")]);
    driver
        .frame_sessions
        .insert("embedded".into(), "child".into());
    driver
        .configured_frame_sessions
        .insert("session-own".into());
    driver
        .pending_javascript_dialogs
        .push_back(PendingJavaScriptDialog {
            session_id: "session-own".into(),
            dialog_type: "alert".into(),
        });
    for _ in 0..2 {
        assert!(driver.service_connection().unwrap());
        assert!(driver.attachment.is_some());
    }
    assert!(driver.service_connection().unwrap());
    assert!(driver.attachment.is_none());
    assert_eq!(driver.identities.target_count(), 0);
    assert!(driver.pending_javascript_dialogs.is_empty());
    assert!(driver.frame_sessions.is_empty());
    assert!(driver.configured_frame_sessions.is_empty());
    assert!(driver.pipe.writes.is_empty());
}

#[test]
fn a_read_refused_by_chrome_marks_the_window_closed_and_sends_no_second_read() {
    let mut driver = attached_driver([missing_session(1)]);
    let mut clock = FakeClock::new();
    for _ in 0..2 {
        assert_eq!(
            driver.main_frame_url_with_clock("route-own", 100, &mut clock),
            Err(NavigationDriveError::WindowClosed)
        );
    }
    assert!(driver.attachment.is_none());
    assert!(!driver.transport.is_closed());
    assert_eq!(driver.pipe.writes.len(), 1);
    assert_eq!(driver.pipe.writes[0]["method"], "Page.getNavigationHistory");
}

#[test]
fn a_read_after_idle_detach_is_refused_without_opening_a_page() {
    let mut driver = attached_driver([detached("session-own")]);
    assert!(driver.service_connection().unwrap());
    let error = driver.main_frame_url("route-own", 100).unwrap_err();
    let refusal = crate::browser::map_navigation_drive_error(error);
    assert_eq!(refusal.outcome(), "no_session");
    assert_eq!(refusal.detail().unwrap()["reason_code"], "window_closed");
    assert_eq!(refusal.remedy(), "The window of the Fonso's browser was closed. Call navigate with the page's address: it opens a new one. Most sign-ins in this browser are kept.");
    assert!(driver.pipe.writes.is_empty());
}

#[test]
fn navigate_replaces_a_closed_window_with_one_background_tab_in_the_same_call() {
    let url = "https://next.example/";
    let mut driver = attached_driver([
        missing_session(1),
        json!({"id":2,"result":{"targetId":"target-next"}}),
        json!({"id":3,"result":{"sessionId":"session-next"}}),
        json!({"id":4,"sessionId":"session-next","result":{}}),
        json!({"id":5,"sessionId":"session-next","result":{}}),
        json!({"id":6,"sessionId":"session-next","result":{}}),
        json!({"id":7,"sessionId":"session-next","result":{}}),
        json!({"id":8,"sessionId":"session-next","result":{"currentIndex":0,"entries":[{"url":url}]}}),
    ]);
    driver.downloads_denied = true;
    driver
        .configured_frame_sessions
        .insert("session-own".into());
    let mut clock = FakeClock::new();
    driver
        .navigate_for_test(
            "route-own",
            url,
            NavigationWait::None,
            100,
            &mut Tracker::default(),
            &mut clock,
        )
        .unwrap();
    assert_eq!(
        driver
            .main_frame_url_with_clock("route-own", 100, &mut clock)
            .unwrap(),
        url
    );
    let created: Vec<_> = driver
        .pipe
        .writes
        .iter()
        .filter(|write| write["method"] == "Target.createTarget")
        .collect();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["params"]["background"], true);
    assert_eq!(driver.pipe.writes[6]["method"], "Page.navigate");
    assert_eq!(driver.pipe.writes[6]["params"]["url"], url);
    assert_eq!(driver.identities.target_count(), 1);
}

#[test]
fn navigate_does_not_replace_a_window_closed_while_its_page_loads() {
    let mut driver = attached_driver([
        json!({"id":1,"sessionId":"session-own","result":{}}),
        detached("session-own"),
    ]);
    driver
        .configured_frame_sessions
        .insert("session-own".into());
    let mut clock = FakeClock::new();
    assert_eq!(
        driver.navigate_for_test(
            "route-own",
            "https://next.example/",
            NavigationWait::Settle,
            100,
            &mut Tracker::default(),
            &mut clock
        ),
        Err(NavigationDriveError::ClosedDuringNavigation)
    );
    assert_eq!(driver.pipe.writes.len(), 1);
    assert_eq!(driver.pipe.writes[0]["method"], "Page.navigate");
}

/// Chrome can end the tab before it answers whether it took the navigation. The site may
/// have got the request, so the reply must not say that nothing was opened.
#[test]
fn a_window_closed_after_navigate_was_sent_leaves_the_outcome_open() {
    let mut driver = attached_driver([detached("session-own")]);
    driver
        .configured_frame_sessions
        .insert("session-own".into());
    let mut clock = FakeClock::new();
    let error = driver
        .navigate_for_test(
            "route-own",
            "https://next.example/",
            NavigationWait::None,
            100,
            &mut Tracker::default(),
            &mut clock,
        )
        .unwrap_err();
    assert_eq!(driver.pipe.writes.len(), 1);
    assert_eq!(driver.pipe.writes[0]["method"], "Page.navigate");
    let refusal = crate::browser::map_navigation_drive_error(error);
    assert_eq!(refusal.outcome(), "dispatch_outcome_unknown");
    assert_eq!(
        refusal.detail().unwrap(),
        json!({"dispatched":true,"step":"navigate"})
    );
    let remedy = refusal.remedy();
    assert!(remedy.contains("may have got the request"), "{remedy}");
}

#[test]
fn a_click_sent_before_detach_stays_unknown_and_is_not_replayed() {
    let mut driver = attached_driver([detached("session-own"), missing_session(1)]);
    let position = BrowserClickPosition {
        x_css: 10.0,
        y_css: 20.0,
    };
    let mut clock = FakeClock::new();
    let mut sent = Vec::new();
    let deadline = clock.now() + Duration::from_secs(1);
    let result = driver.send_input(
        "route-own",
        "session-own",
        Input::Mouse(position, None),
        Tracker::default(),
        deadline,
        100,
        &mut |event| sent.push(event),
        &mut clock,
    );
    assert_eq!(result, Err(NavigationDriveError::ClickUnconfirmed));
    assert_eq!(sent, [BrowserInputEvent::Press(position)]);
    assert_eq!(driver.pipe.writes.len(), 1);
    assert!(driver.service_connection().unwrap());
    assert!(!driver.transport.is_closed());
}
