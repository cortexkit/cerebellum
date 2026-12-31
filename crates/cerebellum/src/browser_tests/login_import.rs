use crate::browser_session::*;
use cerebellum_browser::for_tests::OpenImportProfile;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// Login import uses the system sqlite3 program and macOS/Linux browser
// paths. Run these CLI-backed tests on Windows when Cerebellum ports
// login import and controlled browser sessions for the alpha release.
#[cfg(unix)]
struct ImportProcess(Arc<Mutex<Vec<&'static str>>>);
#[cfg(unix)]
impl OwnedBrowserProcess for ImportProcess {
    fn navigate(
        &mut self,
        _: &str,
        url: &str,
        _: NavigationWait,
        _: u64,
        tracker: &mut crate::browser::Tracker,
    ) -> Result<(), NavigationDriveError> {
        self.0.lock().unwrap().push("navigate");
        tracker.main_frame_navigated(None, url.to_string());
        tracker.load(std::time::Instant::now());
        Ok(())
    }
    fn generation_matches(&self) -> bool {
        true
    }
    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        self.0.lock().unwrap().push("close");
        Ok(())
    }
    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        Ok(true)
    }
    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
    fn main_frame_url(&mut self, _: &str, _: u64) -> Result<String, NavigationDriveError> {
        Ok("https://x.com/page".into())
    }
    fn present(&mut self, _: &str, _: u64) -> Result<(), NavigationDriveError> {
        Ok(())
    }
    fn cookie_names_for_origin(
        &mut self,
        _: &str,
        _: &str,
        _: u64,
    ) -> Result<std::collections::BTreeSet<String>, NavigationDriveError> {
        Ok(Default::default())
    }
}
#[cfg(unix)]
struct ImportCleanup;
#[cfg(unix)]
impl SessionCleanup for ImportCleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        Ok(SessionCleanupOutcome::Complete)
    }
}
#[cfg(unix)]
struct ImportLauncher {
    events: Arc<Mutex<Vec<&'static str>>>,
    fail: bool,
}
#[cfg(unix)]
impl BrowserSessionLauncher for ImportLauncher {
    fn launch(&self, _: &crate::AcceptedBindFacts, _: &str) -> Result<LaunchedBrowser, Value> {
        self.events.lock().unwrap().push("launch");
        if self.fail {
            return Err(json!({"outcome":"executable_missing"}));
        }
        Ok(LaunchedBrowser {
            process: Box::new(ImportProcess(self.events.clone())),
            cleanup: Box::new(ImportCleanup),
            executable_identity_checkpoints:
                crate::browser_launch::ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec,
        })
    }
}

#[cfg(unix)]
async fn open_import_case(
    decision: &str,
    presented: bool,
    fail: bool,
    granted: bool,
) -> (Value, Value, String, Vec<&'static str>) {
    let profile = OpenImportProfile::create();
    let mut planes = crate::tests::management_bound_planes_with_admission_facts(
        4,
        1,
        Some(&json!({"agentProjectId": "test-project", "sessionKind": "primary"})),
    );
    let mut facts = planes.routes.get(4, 1).unwrap();
    facts.identity.profile_disposition = cerebellum_core::identity::ProfileDisposition::Durable;
    let config = crate::browser_config::BrowserConfig {
        executable_path: Some(profile.executable().to_path_buf()),
        expected_identity: None,
        browser_idle_timeout_ms: 30_000,
        browser_exit_observation_deadline_ms: 100,
        navigation_settle_deadline_ms: 100,
        launch_handshake_deadline_ms: 100,
        termination_grace_period_ms: 100,
    };
    planes.browser_config = Some(config.clone());
    planes.browser = Arc::new(
        crate::browser::BrowserPlane::with_session_gate(
            planes.sessions.clone(),
            planes.lease_clock.clone(),
            100,
        )
        .with_shared_grants(planes.management.websites.browser_grants()),
    );
    if granted {
        planes
            .management
            .websites
            .browser_grants()
            .lock()
            .await
            .replace(crate::authorization::ActionGrant::new(
                "restore",
                1,
                &facts.identity.conversation_key,
                crate::authorization::Severity::new(1, false, false),
                ["https://x.com"],
            ))
            .unwrap();
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    planes.launch_service = Some(Arc::new(ImportLauncher {
        events: events.clone(),
        fail: false,
    }));
    let launched = crate::handle_browser_control(BROWSER_LAUNCH, &json!({}), &facts, &planes).await;
    assert_eq!(launched["outcome"], "launched", "{launched}");
    let old_id = launched["browser_session_id"].as_str().unwrap().to_string();
    events.lock().unwrap().clear();
    planes.launch_service = Some(Arc::new(ImportLauncher {
        events: events.clone(),
        fail,
    }));
    if presented {
        planes
            .sessions
            .present(
                &facts.identity.conversation_key,
                "https://x.com",
                100,
                planes.lease_clock.as_ref(),
            )
            .unwrap();
    }
    let plan = profile.plan(&facts.identity.agent_project_id, &events);
    planes = crate::computer_grants_wire_tests::install_cards(planes, 4, 1);
    let mut facts = planes.routes.get(4, 1).unwrap();
    facts.identity.witness = crate::fixture_dispatch_witness();
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let cancel = crate::CancelHandle::pending();
    let request = crate::computer_grants::tests::with_live(crate::complete_login_import(
        &planes,
        &facts,
        &tx,
        4,
        1,
        plan,
        Some(cancel.clone()),
    ));
    let answer = async {
        let question = planes.consent_test.as_ref().unwrap().card(4, 1).await;
        assert!(
            events.lock().unwrap().is_empty(),
            "browser closed before consent"
        );
        if decision == "cancel" {
            cancel.cancel();
            return;
        }
        let ending = match decision {
            "no_answer" => crate::cingulate_client::ScriptedAnswer::NoAnswer,
            "not_put_to_anyone" => crate::cingulate_client::ScriptedAnswer::NotPutToAnyone,
            "undeliverable" => crate::cingulate_client::ScriptedAnswer::Undeliverable,
            _ => crate::cingulate_client::ScriptedAnswer::Answered(json!({"decision":decision})),
        };
        assert!(planes
            .consent_test
            .as_ref()
            .unwrap()
            .answer(question.header.corr, ending));
    };
    let (reply, ()) = tokio::join!(request, answer);
    crate::browser::validate_browser_result(crate::management::IMPORT_LOGIN, &reply).unwrap();
    let status = planes.sessions.status(
        &facts.identity.conversation_key,
        planes.lease_clock.as_ref(),
        std::time::SystemTime::now(),
    );
    if reply["outcome"] == "transferred" {
        assert_eq!(profile.copied_value(), "736563726574");
    }
    let recorded = events.lock().unwrap().clone();
    (reply, status, old_id, recorded)
}

#[cfg(unix)]
#[tokio::test]
async fn import_open_session_closes_copies_and_relaunches() {
    let (reply, status, old, events) =
        open_import_case("transfer:chrome", false, false, false).await;
    assert_eq!(reply["outcome"], "transferred");
    assert_eq!(events, ["close", "copy", "launch"]);
    assert_eq!(status["outcome"], "ready");
    assert_eq!(
        reply["relaunched"]["browser_session_id"],
        status["browser_session_id"]
    );
    assert_ne!(status["browser_session_id"], old);
    assert!(reply["relaunched"]["restored_url"].is_null());
    for malformed in [
        json!({"browser_session_id": 7, "restored_url": null}),
        json!({"browser_session_id":"id"}),
        json!({"browser_session_id":"id","restored_url":null,"extra":true}),
    ] {
        let mut invalid = reply.clone();
        invalid["relaunched"] = malformed;
        assert!(
            crate::browser::validate_browser_result(crate::management::IMPORT_LOGIN, &invalid)
                .is_err()
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn import_restores_url_only_with_a_grant() {
    let (reply, _, _, events) = open_import_case("transfer:chrome", false, false, true).await;
    assert_eq!(
        reply["relaunched"]["restored_url"], "https://x.com/page",
        "{reply}"
    );
    assert_eq!(events, ["close", "copy", "launch", "navigate"]);
}

#[cfg(unix)]
#[tokio::test]
async fn import_deny_and_hand_off_leave_open_session_untouched() {
    for decision in ["deny", "hand_off", "transfer:unknown", "cancel"] {
        let (reply, status, old, events) = open_import_case(decision, false, false, false).await;
        assert_eq!(
            reply["outcome"],
            if decision == "hand_off" {
                "hand_off"
            } else if decision == "transfer:unknown" {
                "unrecognized_answer"
            } else if decision == "cancel" {
                "cancelled"
            } else {
                "denied"
            }
        );
        if decision == "cancel" {
            assert!(reply.get("remedy").is_none());
        }
        assert_eq!(status["outcome"], "ready");
        assert_eq!(status["browser_session_id"], old);
        assert!(events.is_empty());
    }
}

/// Every way the consent question can end without an answer is reported as
/// that ending, never as `denied`, and copies nothing.
///
/// The endings call for opposite next steps: a refusal should not be asked
/// again, a person who stayed silent may answer next time, and a question
/// nobody was shown is shown to nobody next time either. Reported as
/// `denied`, a question the carrier never put to anyone told the agent the
/// person had refused.
#[cfg(unix)]
#[tokio::test]
async fn an_import_question_that_ended_unanswered_is_never_reported_as_denied() {
    // Script the card's ending, then check its wire outcome and remedy.
    // Silence, requester refusal and transport failure are not declines.
    let cases = [
        ("deny", "denied", None),
        (
            "no_answer",
            "no_answer",
            Some("Ask again when they are available"),
        ),
        (
            "not_put_to_anyone",
            "not_put_to_anyone",
            Some("shown to no one"),
        ),
        ("undeliverable", "undeliverable", Some("could not be sent")),
        (
            "some_future_word",
            "unrecognized_answer",
            Some("couldn't be read"),
        ),
    ];
    for (decision, outcome, remedy) in cases {
        let (reply, status, old, events) = open_import_case(decision, false, false, false).await;
        assert_eq!(reply["outcome"], outcome, "{decision}: {reply}");
        match remedy {
            Some(remedy) => assert!(
                reply["remedy"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(remedy),
                "{decision}: {reply}"
            ),
            None => assert!(reply.get("remedy").is_none(), "{decision}: {reply}"),
        }
        if decision == "not_put_to_anyone" {
            let remedy = reply["remedy"].as_str().unwrap().to_lowercase();
            for loop_word in ["ask again", "retry", "wait"] {
                assert!(
                    !remedy.contains(loop_word),
                    "a question nobody was shown sends the caller round a loop: {remedy}"
                );
            }
        }
        // Nothing was copied, and the agent's open browser session, which a
        // transfer would close first, is still the same one.
        assert!(events.is_empty(), "{decision}: {events:?}");
        assert!(reply.get("rows").is_none(), "{decision}: {reply}");
        assert_eq!(status["outcome"], "ready", "{decision}");
        assert_eq!(status["browser_session_id"], old, "{decision}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn import_presented_session_is_not_closed() {
    let (reply, status, old, events) =
        open_import_case("transfer:chrome", true, false, false).await;
    assert_eq!(reply["outcome"], "session_open");
    assert_eq!(
        reply["remedy"], "close",
        "the agent closes the idle session, so the remedy names the flat close action: {reply}"
    );
    assert_eq!(status["browser_session_id"], old);
    assert_eq!(status["outcome"], "ready");
    assert!(events.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn import_relaunch_failure_preserves_transferred_outcome() {
    let (reply, status, _, events) = open_import_case("transfer:chrome", false, true, false).await;
    assert_eq!(reply["outcome"], "transferred");
    assert!(reply["relaunched"].is_null());
    assert_eq!(reply["detail"]["outcome"], "executable_missing");
    assert_ne!(status["outcome"], "ready");
    assert_eq!(events, ["close", "copy", "launch"]);
}
