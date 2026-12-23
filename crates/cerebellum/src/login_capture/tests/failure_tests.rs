//! A browser that fails after the sign-in page was opened, and a profile
//! directory that can't be made: each refusal names its own cause, and the
//! sign-in address and the profile's path appear nowhere.

use std::io;

use super::navigate_tests::told;
use super::*;
use crate::browser_session::NavigationDriveError as Drive;

const TOKEN: &str = "ck-made-up-login-token";
const HOME: &str = "/Users/ck-made-up-person/tmp";
const ONCE_MORE: &str = "Capture once more. If that fails too, stop and tell the person.";
const ASK_FIRST: &str =
    "Ask the person whether they still want to sign in. Capture again only if they do.";
const SIGN_IN_AGAIN: &str = "The person would have to sign in again. Ask them first, then capture once more. If that fails too, stop and tell them.";

fn request() -> CaptureRequest {
    CaptureRequest {
        login_url: format!("https://ollama.com/signin/{TOKEN}?ticket=1"),
        ..ollama()
    }
}

/// A step Chrome refused, with text that holds the sign-in address.
fn refused() -> Drive {
    Drive::CommandFailed {
        error_text: format!("cannot do that on {}", request().login_url),
    }
}

fn timed_out() -> Drive {
    Drive::CommandDeadline {
        method: "Network.getCookies".into(),
        command_sent: true,
    }
}

async fn run(script: BrowserScript) -> (Fixture, CaptureOutcome) {
    let fixture = fixture();
    *fixture.launcher.script.lock().unwrap() = script;
    let (outcome, _) = capture(&fixture, &request(), allow()).await;
    (fixture, outcome)
}

/// Check everything a refusal says: the reply, the words made from it and the
/// journal record.
fn says(outcome: &CaptureOutcome, stage: &str, message: &str, remedy: &str, kind: &str) {
    assert_eq!(
        outcome.reply,
        json!({
            "outcome": "capture_launch_failed",
            "stage": stage,
            "message": message,
            "remedy": remedy,
        })
    );
    validate(&outcome.reply);
    let told = told(&outcome.reply);
    let stage_words = stage.replace('_', " ");
    assert_eq!(told, format!("{message}\n{remedy}\nStage: {stage_words}."));
    assert_eq!(
        outcome.journal.outcome,
        format!("refused:capture_launch_failed:{stage}:{kind}")
    );
    keeps_addresses_out(outcome);
}

fn keeps_addresses_out(outcome: &CaptureOutcome) {
    let journal = serde_json::to_string(&outcome.journal).unwrap();
    for text in [outcome.reply.to_string(), told(&outcome.reply), journal] {
        for secret in [
            TOKEN,
            "ticket",
            "/signin",
            HOME,
            "ck-made-up-person",
            ROOT,
            PLANTED_VALUE,
        ] {
            assert!(!text.contains(secret), "{secret} is in {text}");
        }
    }
}

fn cookie_reads(fixture: &Fixture) -> usize {
    fixture
        .events
        .snapshot()
        .iter()
        .filter(|event| event.starts_with("cookie_header:"))
        .count()
}

/// The person has signed in by then, so one failed read must not cost them a
/// second sign-in while the browser still answers.
#[tokio::test]
async fn a_failed_cookie_read_is_repeated_while_the_browser_answers() {
    for error in [timed_out(), refused()] {
        let (fixture, outcome) = run(BrowserScript {
            cookie_read_errors: [error].into(),
            ..BrowserScript::default()
        })
        .await;
        assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
        assert_eq!(cookie_reads(&fixture), 2);
        assert_eq!(fixture.vault.calls(), 1);
        assert_eq!(
            fixture.vault.request_params()[0]["cookie"],
            planted_header().as_str()
        );
    }
}

#[tokio::test]
async fn a_failed_cookie_read_says_what_the_browser_was_doing() {
    for (errors, script, reads, what, kind) in [
        (
            vec![Drive::ConnectorFailure],
            BrowserScript::default(),
            1,
            "the browser ended before its cookies were read",
            "browser_ended",
        ),
        (
            // The third liveness reading is the first after both login polls.
            vec![timed_out()],
            BrowserScript {
                exits_at_poll: Some(3),
                ..BrowserScript::default()
            },
            1,
            "the browser ended before its cookies were read",
            "browser_ended",
        ),
        (
            vec![refused()],
            BrowserScript {
                window_gone: true,
                ..BrowserScript::default()
            },
            1,
            "the browser window was closed before its cookies were read",
            "window_closed",
        ),
        (
            vec![timed_out()],
            BrowserScript {
                stops_answering: true,
                ..BrowserScript::default()
            },
            1,
            "the browser stopped responding before its cookies were read",
            "browser_not_responding",
        ),
        (
            vec![refused(), timed_out()],
            BrowserScript::default(),
            2,
            "the browser didn't give its cookies in time",
            "browser_step_timed_out",
        ),
        (
            vec![timed_out(), refused()],
            BrowserScript::default(),
            2,
            "the browser refused to give its cookies",
            "browser_step_failed",
        ),
    ] {
        let (fixture, outcome) = run(BrowserScript {
            cookie_read_errors: errors.into(),
            ..script
        })
        .await;
        says(
            &outcome,
            "cookie_read",
            &format!("The person signed in, but {what}. Nothing was stored."),
            SIGN_IN_AGAIN,
            kind,
        );
        assert_eq!(cookie_reads(&fixture), reads, "{kind}");
        assert!(fixture.events.contains_prefix("profile_deleted"));
        nothing_captured(&fixture);
    }
}

#[tokio::test]
async fn a_window_that_was_not_shown_says_what_the_browser_was_doing() {
    for (error, script, message, remedy, kind) in [
        (
            Drive::ConnectorFailure,
            BrowserScript::default(),
            "The browser window was closed, or the browser ended, before the person could sign in.",
            ASK_FIRST,
            "browser_ended",
        ),
        (
            refused(),
            BrowserScript {
                exits_at_poll: Some(1),
                ..BrowserScript::default()
            },
            "The browser window was closed, or the browser ended, before the person could sign in.",
            ASK_FIRST,
            "browser_ended",
        ),
        (
            refused(),
            BrowserScript {
                window_gone: true,
                ..BrowserScript::default()
            },
            "The browser window was closed before the person could sign in.",
            ASK_FIRST,
            "window_closed",
        ),
        (
            timed_out(),
            BrowserScript {
                stops_answering: true,
                ..BrowserScript::default()
            },
            "The browser stopped responding while it was showing the sign-in window.",
            ONCE_MORE,
            "browser_not_responding",
        ),
        (
            timed_out(),
            BrowserScript::default(),
            "The browser didn't show the sign-in window in time.",
            ONCE_MORE,
            "browser_step_timed_out",
        ),
        (
            refused(),
            BrowserScript::default(),
            "The browser didn't carry out a step of showing the sign-in window.",
            ONCE_MORE,
            "browser_step_failed",
        ),
    ] {
        let (fixture, outcome) = run(BrowserScript {
            present_error: Some(CapturePresentError::Drive(error.into())),
            ..script
        })
        .await;
        says(&outcome, "present", message, remedy, kind);
        assert!(fixture.events.contains_prefix("profile_deleted"));
        nothing_captured(&fixture);
    }
}

/// The reply of a capture whose session check failed with this text of
/// Chrome's until the handoff ended.
async fn unloadable(error_text: &str) -> CaptureOutcome {
    let fixture = fixture_with(|env| env.handoff_duration = Duration::from_millis(100));
    *fixture.launcher.script.lock().unwrap() = BrowserScript {
        verifications: vec![ScriptedVerification::Fails(Drive::NavigationFailed {
            error_text: error_text.into(),
        })],
        ..BrowserScript::default()
    };
    let (outcome, _) = capture(&fixture, &request(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "expired", "{}", outcome.reply);
    assert_eq!(outcome.reply["reason"], LOGIN_NOT_VERIFIED);
    validate(&outcome.reply);
    keeps_addresses_out(&outcome);
    nothing_captured(&fixture);
    outcome
}

#[tokio::test]
async fn a_session_check_that_could_not_load_names_the_network_error() {
    let outcome = unloadable("net::ERR_NAME_NOT_RESOLVED").await;
    assert_eq!(
        outcome.reply["remedy"],
        "the sign-in looked finished, but loading https://ollama.com/settings with the browser's session failed: net::ERR_NAME_NOT_RESOLVED; nothing was captured. Check that fetch_url is right and that its site can be reached. After that, capture again; the person has to sign in again"
    );
}

/// Text that isn't a bare network error name can carry an address.
#[tokio::test]
async fn a_session_check_leaves_out_text_that_is_not_a_network_error() {
    let outcome = unloadable(&format!("net::ERR_FAILED {}", request().login_url)).await;
    let remedy = outcome.reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains(
            "session could not be loaded; nothing was captured. Have the person finish signing in"
        ),
        "{remedy}"
    );
}

const DISK_FULL: (&str, &str, &str) = (
    "The temporary folder for this sign-in couldn't be made, because the disk is full.",
    "Tell the person to free some disk space. Capture again only after that.",
    "disk_full",
);
const PERMISSIONS: (&str, &str, &str) = (
    "The temporary folder for this sign-in couldn't be used, because its permissions don't allow it.",
    "Tell the person to check the permissions of their account's temporary folder. Capture again only after that.",
    "permissions",
);
const UNUSABLE: (&str, &str, &str) = (
    "The temporary folder for this sign-in couldn't be used.",
    ONCE_MORE,
    "unusable",
);

/// The numbers this system gives for a full disk, a used-up quota and a
/// missing permission.
#[cfg(target_os = "linux")]
const FULL_QUOTA_DENIED: [i32; 3] = [28, 122, 13];
#[cfg(target_os = "macos")]
const FULL_QUOTA_DENIED: [i32; 3] = [28, 69, 13];
#[cfg(windows)]
const FULL_QUOTA_DENIED: [i32; 3] = [112, 1295, 5];

/// On Windows the capture prepares its root and the launch makes the profile;
/// elsewhere the capture makes the profile itself. Both say the same.
#[tokio::test]
async fn a_profile_directory_that_cannot_be_made_says_why() {
    let [full, quota, denied] = FULL_QUOTA_DENIED;
    for (number, (message, remedy, kind)) in [
        (Some(full), DISK_FULL),
        (Some(quota), DISK_FULL),
        (Some(denied), PERMISSIONS),
        (None, UNUSABLE),
    ] {
        for registry in [false, true] {
            let kind_of_error = number.map_or(io::ErrorKind::NotADirectory, |number| {
                io::Error::from_raw_os_error(number).kind()
            });
            let error = io::Error::new(kind_of_error, format!("cannot make {HOME}/profile"));
            let fixture = if registry {
                let fs = Arc::new(super::super::test_support::FakeFs::new(Default::default()));
                *fs.prepare_error.lock().unwrap() = Some(error);
                fixture_with(|env| env.fs = Arc::new(RegistryCaptureFs(fs)))
            } else {
                let fixture = fixture();
                *fixture.fs.create_error.lock().unwrap() = Some(error);
                fixture
            };
            let (outcome, _) = capture(&fixture, &request(), allow()).await;
            says(&outcome, "profile_directory", message, remedy, kind);
            assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 0);
            nothing_captured(&fixture);
        }
    }
}
