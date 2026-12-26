//! What a handoff leaves behind about the logins of the browser's profile.

use super::*;
use crate::browser_signed_in::SignedInDomains;

const SITE: &str = "https://login.example";
const OTHER_SITE: &str = "https://elsewhere.example";

fn fresh_profile(sessions: &BrowserSessions) {
    sessions
        .signed_in
        .initialize_profile("route", "default", "fresh", true)
        .unwrap();
    assert!(!sessions.signed_in.has_login_evidence("route", "default"));
    assert!(!sessions.signed_in.is_signed_in("route", "default", SITE));
}

/// The person can sign in to the site that the window shows or to any other,
/// and no check has to notice it. However the handoff ends, the browser never
/// counts as signed out again, also not after a restart.
#[test]
fn a_handoff_counts_as_a_possible_login_everywhere_however_it_ends() {
    for ending in ["resumed", "expired", "browser closed", "still open"] {
        let scratch = cortexkit_test_support::ScratchDir::new("handoff-login-record");
        let path = scratch.join("signed-in-domains.json");
        let sessions = BrowserSessions::default()
            .with_signed_in_domains(Arc::new(SignedInDomains::open(path.clone())));
        let mut clock = FakeClock::new();
        let _ = handoff_session(&sessions, &clock);
        fresh_profile(&sessions);
        let presented = sessions.present("route", SITE, 10, &clock).unwrap();
        match ending {
            "resumed" => {
                assert_eq!(
                    sessions.resume("route", &clock).unwrap().outcome,
                    HandoffOutcome::ClosedByCaller
                );
            }
            "expired" => {
                clock.advance(Duration::from_millis(HANDOFF_DURATION_MS));
                assert!(matches!(
                    sessions.poll_handoff("route", presented.generation, 10, &clock),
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
                    sessions.poll_handoff("route", presented.generation, 10, &clock),
                    HandoffPollResult::Gone
                );
            }
            _ => {}
        }
        for facts in [
            Arc::clone(&sessions.signed_in),
            Arc::new(SignedInDomains::open(path)),
        ] {
            assert!(facts.has_login_evidence("route", "default"), "{ending}");
            assert!(facts.is_signed_in("route", "default", SITE), "{ending}");
            assert!(
                facts.is_signed_in("route", "default", OTHER_SITE),
                "{ending}"
            );
            // The next start of the browser finds the same profile, with its
            // cookies, and must not start its history over.
            for fresh in [false, true] {
                facts
                    .initialize_profile("route", "default", "fresh", fresh)
                    .unwrap();
                assert!(
                    facts.is_signed_in("route", "default", OTHER_SITE),
                    "{ending}"
                );
            }
        }
    }
}

/// A window without a record would let a later page count as signed out, so
/// the window stays where it is.
#[test]
fn a_handoff_whose_possible_login_cannot_be_saved_shows_no_window() {
    let scratch = cortexkit_test_support::ScratchDir::new("handoff-login-unsaved");
    let path = scratch.join("signed-in-domains.json");
    std::fs::write(&path, b"not a record").unwrap();
    let sessions =
        BrowserSessions::default().with_signed_in_domains(Arc::new(SignedInDomains::open(path)));
    let clock = FakeClock::new();
    let facts = handoff_session(&sessions, &clock);
    facts.observations.lock().unwrap().clear();
    assert_eq!(
        sessions.present("route", SITE, 10, &clock),
        Err(PresentRefusal::LoginNotRecorded)
    );
    assert_eq!(facts.observations.lock().unwrap().as_slice(), ["url"]);
    assert!(sessions.human_in_control("route", &clock).is_none());
}
