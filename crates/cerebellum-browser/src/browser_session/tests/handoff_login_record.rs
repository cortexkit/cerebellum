//! What a handoff leaves behind about the logins of the browser's profile.

use super::*;
use crate::browser_signed_in::SignedInDomains;

const SITE: &str = "https://login.example";
const OTHER_SITE: &str = "https://elsewhere.example";
// Let the real filesystem sync finish. The fake clock controls the handoff's
// expiry, not how long the fixture's disk happens to take.
const PRESENT_BUDGET_MS: u64 = crate::budgets::HANDOFF_PRESENT_MS;

fn fresh_profile(sessions: &BrowserSessions) {
    sessions
        .signed_in
        .initialize_profile("route", "default", "fresh", true)
        .unwrap();
    assert!(!sessions.signed_in.has_login_evidence("route", "default"));
    assert!(!sessions.signed_in.is_signed_in("route", "default", SITE));
}

#[test]
fn an_orderly_handoff_keeps_the_sites_read_at_the_end_but_an_incomplete_one_keeps_all_sites() {
    for ending in [
        "resumed",
        "expired",
        "login observed",
        "read failed",
        "browser closed",
        "still open",
    ] {
        let scratch = cortexkit_test_support::ScratchDir::new("handoff-login-record");
        let path = scratch.join("signed-in-domains.json");
        let sessions = BrowserSessions::default()
            .with_signed_in_domains(Arc::new(SignedInDomains::open(path.clone())));
        let mut clock = FakeClock::new();
        let process = handoff_session(&sessions, &clock);
        fresh_profile(&sessions);
        let presented = sessions
            .present("route", SITE, PRESENT_BUDGET_MS, &clock)
            .unwrap();
        let open_store = SignedInDomains::open(path.clone());
        assert!(open_store.is_signed_in("route", "default", OTHER_SITE));
        assert!(sessions
            .signed_in
            .is_signed_in("route", "default", OTHER_SITE));
        let carried = "https://account.example.net";
        *process.end_evidence.lock().unwrap() = (ending != "read failed")
            .then(|| BTreeSet::from([SignedInDomains::domain(carried).unwrap()]));
        match ending {
            "resumed" | "read failed" => {
                assert_eq!(
                    sessions.resume("route", &clock).unwrap().outcome,
                    HandoffOutcome::ClosedByCaller
                );
            }
            "login observed" => {
                *process.credential_field.lock().unwrap() = false;
                process.cookie_names.lock().unwrap().insert("new".into());
                assert!(matches!(
                    sessions.poll_handoff("route", presented.generation, PRESENT_BUDGET_MS, &clock),
                    HandoffPollResult::Closed(HandoffClose {
                        outcome: HandoffOutcome::LoginObserved,
                        ..
                    })
                ));
            }
            "expired" => {
                clock.advance(Duration::from_millis(HANDOFF_DURATION_MS));
                assert!(matches!(
                    sessions.poll_handoff("route", presented.generation, 30_000, &clock),
                    HandoffPollResult::Closed(HandoffClose {
                        outcome: HandoffOutcome::Expired,
                        ..
                    })
                ));
            }
            "browser closed" => {
                let id = sessions
                    .active_cell("route")
                    .unwrap()
                    .unwrap()
                    .browser_session_id
                    .clone();
                assert_eq!(sessions.close("route", &id, &config())["outcome"], "closed");
                assert_eq!(
                    sessions.poll_handoff("route", presented.generation, 30_000, &clock),
                    HandoffPollResult::Gone
                );
            }
            _ => {}
        }
        for facts in [
            Arc::clone(&sessions.signed_in),
            Arc::new(SignedInDomains::open(path.clone())),
        ] {
            assert!(facts.has_login_evidence("route", "default"), "{ending}");
            assert!(facts.is_signed_in("route", "default", SITE), "{ending}");
            let incomplete = matches!(ending, "read failed" | "browser closed" | "still open");
            assert_eq!(
                facts.is_signed_in("route", "default", OTHER_SITE),
                incomplete,
                "{ending}"
            );
            assert!(facts.is_signed_in("route", "default", carried), "{ending}");
            // The next start of the browser finds the same profile, with its
            // cookies, and must not start its history over.
            for fresh in [false, true] {
                facts
                    .initialize_profile("route", "default", "fresh", fresh)
                    .unwrap();
                assert_eq!(
                    facts.is_signed_in("route", "default", OTHER_SITE),
                    incomplete,
                    "{ending}"
                );
            }
        }
        // A restart while the window was open, or an earlier failed reading,
        // cannot be repaired by the next orderly handoff.
        if matches!(ending, "read failed" | "browser closed" | "still open") {
            let reloaded = SignedInDomains::open(path);
            assert!(reloaded
                .record_handoff("route", "default", SITE)
                .unwrap()
                .is_none());
            assert!(reloaded.is_signed_in("route", "default", OTHER_SITE));
        }
    }
}

#[test]
fn a_closed_window_ends_the_next_handoff_poll_and_frees_the_tools_before_resume() {
    for read_succeeded in [false, true] {
        let sessions = BrowserSessions::default();
        let mut clock = FakeClock::new();
        let process = handoff_session(&sessions, &clock);
        fresh_profile(&sessions);
        // Keep the idle lease live so tool admission depends only on the handoff.
        let cell = sessions.active_cell("route").unwrap().unwrap();
        cell.meta()
            .unwrap_or_else(|_| panic!("handoff metadata lock is poisoned"))
            .lease = BrowserLease::established(HANDOFF_DURATION_MS, &clock);
        let presented = sessions
            .present("route", SITE, PRESENT_BUDGET_MS, &clock)
            .unwrap();
        assert!(matches!(
            sessions.accept_dispatch("route", &clock),
            DispatchAdmission::Handoff(_)
        ));
        *process.end_evidence.lock().unwrap() = read_succeeded.then(BTreeSet::new);
        process.window_closed.store(true, Ordering::Release);
        clock.advance(Duration::from_millis(HANDOFF_POLL_INTERVAL_MS));
        let HandoffPollResult::Closed(closed) =
            sessions.poll_handoff("route", presented.generation, PRESENT_BUDGET_MS, &clock)
        else {
            panic!("the first poll after closure must end the handoff");
        };
        assert_eq!(closed.outcome, HandoffOutcome::WindowClosed);
        assert_eq!(
            crate::handoff_ending(closed.outcome),
            crate::journal::call_records::HandoffEnding::HandoffInterrupted
        );
        assert_eq!(
            sessions
                .signed_in
                .is_signed_in("route", "default", OTHER_SITE),
            !read_succeeded
        );
        assert!(sessions.human_in_control("route", &clock).is_none());
        assert!(matches!(
            sessions.accept_dispatch("route", &clock),
            DispatchAdmission::Accepted(_)
        ));
        assert_eq!(
            sessions.resume("route", &clock).unwrap().outcome.as_str(),
            "window_closed"
        );
    }
}

#[test]
fn the_fonso_is_fenced_during_the_final_read_and_the_last_sites_are_saved() {
    let scratch = cortexkit_test_support::ScratchDir::new("handoff-final-read");
    let path = scratch.join("signed-in-domains.json");
    let sessions = BrowserSessions::default()
        .with_signed_in_domains(Arc::new(SignedInDomains::open(path.clone())));
    let clock = FakeClock::new();
    let process = handoff_session(&sessions, &clock);
    fresh_profile(&sessions);
    sessions
        .present("route", SITE, PRESENT_BUDGET_MS, &clock)
        .unwrap();
    let (reading, wait_reading) = std::sync::mpsc::channel();
    let (continue_read, finish_read) = std::sync::mpsc::channel();
    *process.before_final_read.lock().unwrap() = Some(Box::new(move || {
        reading.send(()).unwrap();
        finish_read
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
    }));

    std::thread::scope(|scope| {
        let closing = scope.spawn(|| sessions.resume("route", &clock));
        wait_reading
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        let admission = sessions.accept_dispatch("route", &clock);
        let during =
            SignedInDomains::open(path.clone()).is_signed_in("route", "default", OTHER_SITE);
        let last = "https://last.example.org";
        *process.end_evidence.lock().unwrap() =
            Some(BTreeSet::from([SignedInDomains::domain(last).unwrap()]));
        continue_read.send(()).unwrap();
        closing.join().unwrap().unwrap();
        assert!(matches!(admission, DispatchAdmission::Handoff(_)));
        assert!(during);
        let reopened = SignedInDomains::open(path);
        assert!(reopened.is_signed_in("route", "default", last));
        assert!(!reopened.is_signed_in("route", "default", OTHER_SITE));
    });
}

#[test]
fn a_resume_does_not_read_chrome_after_its_deadline() {
    let sessions = BrowserSessions::default();
    let clock = FakeClock::new();
    let process = handoff_session(&sessions, &clock);
    fresh_profile(&sessions);
    sessions
        .present("route", SITE, PRESENT_BUDGET_MS, &clock)
        .unwrap();
    *process.before_final_read.lock().unwrap() = Some(Box::new(|| {
        panic!("the browser was read after the deadline")
    }));
    let closed = sessions
        .prepare_resume("route", &clock, Instant::now())
        .unwrap()
        .consume()
        .unwrap();
    assert_eq!(closed.outcome, HandoffOutcome::ClosedByCaller);
    assert!(sessions
        .signed_in
        .is_signed_in("route", "default", OTHER_SITE));
    assert!(process.before_final_read.lock().unwrap().is_some());
}

/// A window without a record would let a later page count as signed out, so
/// the window stays where it is.
#[test]
fn a_handoff_whose_possible_login_cannot_be_saved_shows_no_window() {
    let scratch = cortexkit_test_support::ScratchDir::new("handoff-login-unsaved");
    let path = scratch.join("signed-in-domains.json");
    std::fs::create_dir(&path).unwrap();
    let sessions =
        BrowserSessions::default().with_signed_in_domains(Arc::new(SignedInDomains::open(path)));
    let clock = FakeClock::new();
    let facts = handoff_session(&sessions, &clock);
    facts.observations.lock().unwrap().clear();
    assert_eq!(
        sessions.present("route", SITE, PRESENT_BUDGET_MS, &clock),
        Err(PresentRefusal::LoginNotRecorded)
    );
    assert_eq!(facts.observations.lock().unwrap().as_slice(), ["url"]);
    assert!(sessions.human_in_control("route", &clock).is_none());
}
