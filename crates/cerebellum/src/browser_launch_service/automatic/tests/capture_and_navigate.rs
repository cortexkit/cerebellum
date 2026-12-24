use super::*;
use crate::login_capture::{
    run_approved_for_launch_test, test_support, CaptureBrowser, CaptureEnv, CaptureLaunchRefusal,
    CaptureLauncher, CapturePlacement, CaptureScratch,
};
use crate::management_dispatch::browser_detect::tests as detection;
use crate::{browser_session::BROWSER_STATUS, settings::StartupSettings};
use subc_protocol::{Frame, FrameType};

const SITE: &str = "https://example.com/fixture";

fn capture_env(fixture: &test_support::Fixture) -> CaptureEnv {
    CaptureEnv {
        platform_supported: true,
        exclusion: fixture.exclusion.clone(),
        fs: fixture.fs.clone(),
        ..CaptureEnv::production_with_root(10_000, Some(PathBuf::from(test_support::ROOT)))
    }
}

pub(super) fn capture_plane(hooks: Hooks, fixture: &test_support::Fixture) -> Planes {
    capture_plane_with_timing(hooks, fixture, BrowserTiming::default())
}

fn capture_plane_with_timing(
    hooks: Hooks,
    fixture: &test_support::Fixture,
    timing: BrowserTiming,
) -> Planes {
    let plane = plane_with_hooks(
        ConstructionHooks {
            automatic: Some(hooks),
            capture_env: Some(capture_env(fixture)),
            ..ConstructionHooks::default()
        },
        timing,
    );
    plane
        .capture
        .set_vault(Arc::new(test_support::SharedFakeVault(
            fixture.vault.clone(),
        )));
    plane
}

fn event_count(fixture: &test_support::Fixture, event: &str) -> usize {
    fixture
        .events
        .snapshot()
        .iter()
        .filter(|seen| seen.as_str() == event)
        .count()
}

/// The capture's reply to a launch refused at `stage`.
fn refusal(stage: &str, reason: Option<&str>, message: &str, remedy: &str) -> Value {
    let mut reply = json!({
        "outcome": "capture_launch_failed",
        "stage": stage,
        "message": message,
        "remedy": remedy,
    });
    if let Some(reason) = reason {
        reply["reason"] = json!(reason);
    }
    reply
}

const UNCLEAN: &str =
    "The browser didn't start, and it couldn't be confirmed that everything of it was cleaned up.";

async fn request(
    plane: &Planes,
    channel: u16,
    serial: u64,
    name: &str,
    arguments: Value,
) -> (FrameType, Value) {
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        1,
        serial,
        serde_json::to_vec(&json!({"name": name, "arguments": arguments})).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = tokio::sync::mpsc::channel(8);
    crate::browser_queue::scope(
        crate::browser_queue::arrive(&frame, plane),
        crate::handle_tool_request_for_test_with_existing_planes(frame, &writer, plane),
    )
    .await
    .unwrap();
    let reply = replies.try_recv().unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

async fn navigate(plane: &Planes, channel: u16, serial: u64) -> Value {
    let (kind, reply) = request(plane, channel, serial, crate::flat_tools::BROWSER_USE, json!({
        "action": "navigate", "url": SITE, "intent": "navigate the synthetic browser", "wait": "none",
        "severity": {"tier": 1, "credential": false, "financial": false},
    })).await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    reply
}

async fn status(plane: &Planes, facts: &AcceptedBindFacts) -> Value {
    handle_browser_control(BROWSER_STATUS, &json!({}), facts, plane).await
}

async fn close(plane: &Planes, facts: &AcceptedBindFacts, id: &Value) {
    let reply = handle_browser_control(
        BROWSER_CLOSE,
        &json!({"browser_session_id": id}),
        facts,
        plane,
    )
    .await;
    assert_eq!(reply["outcome"], "closed", "{reply}");
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Control,
    Navigate,
    Capture,
}

#[tokio::test]
async fn one_service_rediscovers_through_each_entry_without_disturbing_an_attached_route() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let install = Arc::new(AtomicUsize::new(1));
    let observed = install.clone();
    let launched = effects.clone();
    let hooks = fake_hooks(&effects, move || {
        let version = match observed.load(SeqCst) {
            0 => return Err(ResolutionFailure::NotInstalled),
            3 => return Err(ResolutionFailure::Unverified),
            version => format!("{version:02x}"),
        };
        let mut executable = FixtureExecutable::new(launched.clone());
        executable.fixture_with_navigation = true;
        match &mut executable.identity {
            VerifiedExecutableIdentity::ImageDigest { sha256 } => *sha256 = version.repeat(32),
            VerifiedExecutableIdentity::CodeSignedFile {
                slice_code_hashes, ..
            } => {
                *slice_code_hashes = [version.repeat(20)].into();
            }
        }
        Ok(Box::new(executable))
    });
    let fixture = test_support::fixture();
    let mut plane = capture_plane(hooks, &fixture);
    plane
        .routes
        .insert(detection::CHANNEL, 1, detection::desktop());
    let reads = Arc::new(AtomicUsize::new(0));
    detection::inject(&mut plane, true, {
        let install = install.clone();
        let reads = reads.clone();
        move |product, _| {
            assert_eq!(product, BrowserProduct::ChromeStable);
            reads.fetch_add(1, SeqCst);
            match install.load(SeqCst) {
                0 => Err(ResolutionFailure::NotInstalled),
                3 => Err(ResolutionFailure::Unverified),
                _ => Ok(()),
            }
        }
    });
    let mut a = accepted();
    a.control_operations = crate::browser_session::CONTROL_TOOLS
        .map(str::to_owned)
        .into();
    let mut b = a.clone();
    b.identity.conversation_key = "second-route".into();
    b.identity.agent_project_id = "second-project".into();
    plane.routes.insert(4, 1, a.clone());
    plane.routes.insert(5, 1, b.clone());
    assert_no_inquiry_probes(&plane, &a, &effects).await;
    let reply_a = handle_browser_control(BROWSER_LAUNCH, &json!({}), &a, &plane).await;
    assert_eq!(reply_a["outcome"], "launched", "{reply_a}");
    assert_eq!(
        reply_a["executable_identity_checkpoints"],
        "before_spawn_and_after_exec"
    );
    let id_a = &reply_a["browser_session_id"];
    let first_navigation = navigate(&plane, 4, 4).await;
    assert_eq!(first_navigation["outcome"], "ok", "{first_navigation}");

    let mut serial = 10;
    for entry in [Entry::Control, Entry::Navigate, Entry::Capture] {
        for version in [0, 1, 2, 3, 4, 5] {
            install.store(version, SeqCst);
            let resolves = effects.resolves.load(SeqCst);
            let releases = effects.releases.load(SeqCst);
            let acquisitions = effects.acquisitions.lock().unwrap().len();
            let deleted = event_count(&fixture, "profile_deleted");
            let before_read = reads.load(SeqCst);
            let expected_status = match version {
                0 => "not_installed",
                3 => "unverified",
                _ => "detected",
            };
            let detected = detection::query_reply(&plane).await;
            assert_eq!(
                detection::body(&detected),
                detection::status(expected_status)
            );
            assert_eq!(reads.load(SeqCst), before_read + 1);
            assert_eq!(effects.resolves.load(SeqCst), resolves);
            assert_eq!(effects.acquisitions.lock().unwrap().len(), acquisitions);
            assert_eq!(effects.releases.load(SeqCst), releases);
            // A successful read is not launch authority: remove the installed
            // candidate between the Desktop query and each launch entry.
            if version == 5 {
                install.store(0, SeqCst);
            }
            let expected = match install.load(SeqCst) {
                0 => Some(json!({"outcome": "executable_missing"})),
                3 => Some(json!({"outcome": "identity_unverifiable", "reason_code": UNVERIFIED})),
                _ => None,
            };
            let success = expected.is_none();
            match entry {
                Entry::Capture => {
                    // Stop after a ready launch, before any window or login UI.
                    let capture = run_approved_for_launch_test(&plane.capture, &b, || {
                        effects.releases.load(SeqCst) > releases
                    })
                    .await;
                    let expected_reply = expected.as_ref().map_or_else(
                        || json!({"outcome": "cancelled"}),
                        |failure| match failure["reason_code"].as_str() {
                            None => refusal(
                                "executable_missing",
                                None,
                                "Google Chrome wasn't found on this computer, so no browser was started.",
                                "Tell the person, so they can install Google Chrome. Capture again only after that.",
                            ),
                            reason => refusal(
                                "identity_unverifiable",
                                reason,
                                "Google Chrome on this computer couldn't be verified, so it wasn't used.",
                                "Tell the person to check the Chrome installation. Capture again only after that.",
                            ),
                        },
                    );
                    assert_eq!(capture.reply, expected_reply);
                    assert_eq!(capture.journal.deletion_succeeded, Some(true));
                    assert_eq!(event_count(&fixture, "profile_deleted"), deleted + 1);
                    assert_eq!(effects.acquisitions.lock().unwrap().len(), acquisitions);
                    assert_eq!(fixture.vault.calls(), 0);
                }
                Entry::Control | Entry::Navigate => {
                    let reply_b = match entry {
                        Entry::Control => {
                            handle_browser_control(BROWSER_LAUNCH, &json!({}), &b, &plane).await
                        }
                        Entry::Navigate => navigate(&plane, 5, serial).await,
                        Entry::Capture => unreachable!(),
                    };
                    if let Some(mut expected) = expected {
                        if matches!(entry, Entry::Navigate) {
                            use crate::browser_choice::launch::{
                                STABLE_ABSENT_MESSAGE, UNVERIFIED_MESSAGE,
                            };
                            expected["reason"] = json!(if install.load(SeqCst) == 0 {
                                STABLE_ABSENT_MESSAGE
                            } else {
                                UNVERIFIED_MESSAGE
                            });
                        }
                        assert_eq!(reply_b, expected, "{entry:?}, install {version}");
                    } else {
                        assert_eq!(
                            reply_b["outcome"],
                            match entry {
                                Entry::Control => "launched",
                                _ => "ok",
                            },
                            "{entry:?}: {reply_b}"
                        );
                        if matches!(entry, Entry::Control) {
                            assert_eq!(
                                reply_b["executable_identity_checkpoints"],
                                "before_spawn_and_after_exec"
                            );
                            assert_eq!(reply_b.as_object().unwrap().len(), 5);
                        }
                        let ready = status(&plane, &b).await;
                        assert_eq!(ready["outcome"], "ready", "{ready}");
                        close(&plane, &b, &ready["browser_session_id"]).await;
                    }
                    assert_eq!(
                        effects.acquisitions.lock().unwrap().len(),
                        acquisitions + usize::from(success)
                    );
                }
            }
            assert_eq!(
                effects.resolves.load(SeqCst),
                resolves + 1,
                "{entry:?}, install {version}"
            );
            assert_eq!(
                effects.releases.load(SeqCst),
                releases + usize::from(success)
            );

            assert_eq!(
                handle_browser_control(BROWSER_LAUNCH, &json!({}), &a, &plane).await,
                json!({"outcome": "browser_session_exists", "browser_session_id": id_a})
            );
            assert_eq!(status(&plane, &a).await["browser_session_id"], *id_a);
            let on_a = navigate(&plane, 4, serial + 1).await;
            assert_eq!(on_a["outcome"], "ok", "{on_a}");
            assert_eq!(
                effects.resolves.load(SeqCst),
                resolves + 1,
                "attached A must not discover again"
            );
            serial += 2;
        }
    }
    close(&plane, &a, id_a).await;
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

async fn assert_no_inquiry_probes(plane: &Planes, facts: &AcceptedBindFacts, effects: &Effects) {
    use subc_client_rs::config::{
        ConfigStatus, ConfigView, Layer, LayerValue, Schema, ValidationContext,
    };

    let _ = plane.health.report();
    let (kind, catalog) = request(plane, 4, 2, "tool.catalog", json!({})).await;
    assert_eq!(kind, FrameType::Response, "{catalog}");
    assert!(catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == crate::flat_tools::BROWSER_USE));
    let (kind, user) = request(
        plane,
        4,
        3,
        crate::flat_tools::BROWSER_USE,
        json!({"action": "status", "browser": "user"}),
    )
    .await;
    assert_eq!(kind, FrameType::Response, "{user}");
    assert_eq!(
        user,
        json!({"browser": "user", "outcome": "ok", "connected": false, "tabs": []})
    );
    assert_eq!(status(plane, facts).await, json!({"outcome": "no_session"}));
    let settings =
        crate::settings::config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    let tuple = Schema::new(settings.schema)
        .unwrap()
        .review_tuple(
            &[LayerValue::new(Layer::User, json!({}))],
            &ValidationContext::new("cerebellum", None),
        )
        .unwrap();
    let view = ConfigView::new(
        0,
        tuple.effective,
        tuple.sources,
        vec![],
        ConfigStatus::Active,
    );
    assert!(matches!(
        crate::settings::StartupSettings::from_view(&view)
            .unwrap()
            .browser
            .choice,
        crate::browser_choice::BrowserChoice::Disabled
    ));
    assert_eq!(effects.resolves.load(SeqCst), 0);
}

#[tokio::test]
async fn off_detect_launch_navigation_and_approved_capture_do_not_resolve() {
    let _serial = TESTS.lock().await;
    let settings = StartupSettings::from_view(&detection::view(
        Some("off"),
        subc_protocol::config::ConfigStatus::Active,
    ))
    .unwrap();
    let effects = Arc::new(Effects::default());
    let hooks = fake_hooks(&effects, || {
        panic!("Off must never start launch resolution")
    });
    let fixture = test_support::fixture();
    let mut plane = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        PlaneInputs {
            hooks: Some(ConstructionHooks {
                automatic: Some(hooks),
                capture_env: Some(capture_env(&fixture)),
                ..Default::default()
            }),
            ..PlaneInputs::new(settings.browser, true)
        },
    );
    detection::inject(&mut plane, true, |_, _| {
        panic!("Off must never start detection")
    });
    plane
        .routes
        .insert(detection::CHANNEL, 1, detection::desktop());
    let mut facts = accepted();
    facts.control_operations = crate::browser_session::CONTROL_TOOLS
        .map(str::to_owned)
        .into();
    plane.routes.insert(4, 1, facts.clone());
    assert_eq!(
        detection::body(&detection::query_reply(&plane).await),
        detection::status("off")
    );
    assert_eq!(
        handle_browser_control(BROWSER_LAUNCH, &json!({}), &facts, &plane).await,
        crate::browser_choice::launch::not_configured()
    );
    let navigation = navigate(&plane, 4, 4).await;
    assert_eq!(navigation["outcome"], "executable_missing", "{navigation}");
    assert_eq!(
        navigation["reason"],
        crate::browser_choice::launch::OFF_MESSAGE
    );
    // Send capture through the keyed tool route and its reply validator.
    use crate::tests::{bind_identity_for_test, capture_initial_reply, ScriptedConsent};
    plane.routes.insert(4, 1, AcceptedBindFacts::from_bind(
        &bind_identity_for_test(),
        crate::session_caller_principal_for_test(),
        Some(&json!({"agentProjectId":"test-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"], "browserControlOperations":["browser.capture_login"]})),
        None,
        &subc_protocol::RouteTarget::ToolProvider { module_id: "cerebellum".into() },
    ));
    let consent = ScriptedConsent::new();
    let plane = consent.wire(plane, 4, 1);
    let (writer, mut replies) = tokio::sync::mpsc::channel(8);
    let capture = capture_initial_reply(
        &plane,
        &writer,
        &mut replies,
        501,
        json!({
            "browser":"own", "credential_domain":"127.0.0.1", "account":"test",
            "login_url":"https://127.0.0.1/login", "fetch_url":"https://127.0.0.1/fetch",
        }),
    )
    .await;
    assert_eq!(
        capture["outcome"], "capture_browser_unavailable",
        "{capture}"
    );
    assert_eq!(
        capture["remedy"],
        crate::browser_choice::launch::OFF_MESSAGE
    );
    assert!(consent.methods().is_empty());
    assert!(plane.launch_service.is_none());
    assert_eq!(effects.resolves.load(SeqCst), 0);
    effects.assert_no_custody_or_child();
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn capture_passes_the_current_invocation_into_the_blocking_launch() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let cancelled = crate::CancelHandle::pending();
    let cancel_at_resolver = cancelled.clone();
    let hooks = fake_hooks(&effects, move || {
        cancel_at_resolver.cancel();
        Err(ResolutionFailure::Unverified)
    });
    let storage = hooks.journal.clone().unwrap();
    let fixture = test_support::fixture();
    let plane = capture_plane(hooks, &fixture);
    let facts = accepted();
    let guard = invocation_guard(cancelled.clone());
    let reply = crate::grant_enforcement::scope(cancelled, async {
        crate::grant_enforcement::track_invocation(&guard);
        run_approved_for_launch_test(&plane.capture, &facts, || false).await
    })
    .await;
    assert_eq!(
        reply.reply,
        refusal(
            "launch_cancelled",
            None,
            "The capture was stopped while the browser was starting.",
            "Capture again only if it's still needed.",
        )
    );
    assert_eq!(reply.journal.outcome, "refused:capture_launch_failed");
    assert_eq!(reply.journal.deletion_succeeded, Some(true));
    assert_eq!(effects.resolves.load(SeqCst), 1);
    effects.assert_no_custody_or_child();
    assert_eq!(event_count(&fixture, "profile_deleted"), 1);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn capture_expiry_before_environment_starts_no_backup_query_and_deletes_scratch() {
    check_capture_backup_expiry(true).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn capture_expiry_after_backup_query_wins_over_the_backup_answer() {
    check_capture_backup_expiry(false).await;
}

#[cfg(target_os = "macos")]
async fn check_capture_backup_expiry(before_query: bool) {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        Ok(Box::new(FixtureExecutable::new(next.clone())))
    });
    let query = Arc::new(ScriptedQuery::included());
    hooks.backup_query = Some(query.clone());
    if before_query {
        let time = clock(&mut hooks);
        hooks.before_backup_query =
            Some(Arc::new(move || time.store(SHORT_LAUNCH_BUDGET_MS, SeqCst)));
    } else {
        let start = Instant::now();
        let observed = query.clone();
        hooks.now = Some(Arc::new(move || {
            if observed.asked.lock().unwrap().is_some() {
                start + Duration::from_millis(SHORT_LAUNCH_BUDGET_MS)
            } else {
                start
            }
        }));
    }
    let storage = hooks.journal.clone().unwrap();
    let fixture = test_support::fixture();
    let plane = capture_plane_with_timing(hooks, &fixture, short_launch_timing());
    let capture = run_approved_for_launch_test(&plane.capture, &accepted(), || false).await;
    assert_eq!(
        capture.reply,
        refusal(
            "identity_unverifiable",
            Some("deadline_expired"),
            "The browser didn't start in time.",
            "Capture once more. If that fails too, stop and tell the person.",
        )
    );
    assert_eq!(capture.journal.outcome, "refused:capture_launch_failed");
    assert_eq!(capture.journal.deletion_succeeded, Some(true));
    assert_eq!(effects.resolves.load(SeqCst), 1);
    effects.assert_no_custody_or_child();
    assert_eq!(event_count(&fixture, "profile_created"), 1);
    assert_eq!(event_count(&fixture, "profile_deleted"), 1);
    if before_query {
        assert!(
            query.asked.lock().unwrap().is_none(),
            "backup ran after expiry"
        );
    } else {
        assert_crash_report_directory_removed(&query);
    }
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[derive(Clone, Copy)]
enum CleanupCase {
    SafeRefusal,
    UnprovenRefusal,
    WorkerLost,
    CloseFailed,
}

struct ScratchLauncher {
    case: CleanupCase,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    ready: Arc<test_support::FakeLauncher>,
}

impl CaptureLauncher for ScratchLauncher {
    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        self.ready
            .launch_capture(accepted, launch_attempt_id, placement)
    }

    fn launch_capture_cancellable(
        &self,
        accepted: &AcceptedBindFacts,
        id: &str,
        placement: &CapturePlacement,
        _: &dyn Fn() -> bool,
    ) -> Result<Box<dyn CaptureBrowser>, (CaptureLaunchRefusal, CaptureScratch)> {
        self.cancelled.store(true, SeqCst);
        let stage = CaptureLaunchRefusal::from_launch(
            &json!({"outcome": "cleanup_failure", "stage": "reap"}),
        );
        match self.case {
            CleanupCase::SafeRefusal => Err((stage, CaptureScratch::Dispose)),
            CleanupCase::UnprovenRefusal => Err((stage, CaptureScratch::Retain)),
            CleanupCase::WorkerLost => panic!("synthetic failure of the capture worker"),
            CleanupCase::CloseFailed => self
                .launch_capture(accepted, id, placement)
                .map_err(|error| (error, CaptureScratch::Dispose)),
        }
    }

    fn scratch_on_unproven_cleanup(&self) -> CaptureScratch {
        CaptureScratch::Retain
    }
}

#[tokio::test]
async fn capture_disposal_depends_on_proof_not_stage_or_cancellation() {
    use std::sync::atomic::AtomicBool;

    for (case, expected_stage, deletes) in [
        (CleanupCase::SafeRefusal, "reap", 1),
        (CleanupCase::UnprovenRefusal, "reap", 0),
        (CleanupCase::WorkerLost, "launch_task", 0),
        (CleanupCase::CloseFailed, "reap", 0),
    ] {
        let fixture = test_support::fixture();
        let cancelled = Arc::new(AtomicBool::new(false));
        fixture.launcher.script.lock().unwrap().close_fails = true;
        fixture.module.set_launcher(Arc::new(ScratchLauncher {
            case,
            cancelled: cancelled.clone(),
            ready: fixture.launcher.clone(),
        }));
        let facts = accepted();
        let reply =
            run_approved_for_launch_test(&fixture.module, &facts, || cancelled.load(SeqCst)).await;
        assert_eq!(reply.journal.outcome, "refused:capture_launch_failed");
        assert_eq!(reply.journal.deletion_succeeded, Some(deletes == 1));
        assert_eq!(fixture.fs.profile_delete_attempts.load(SeqCst), deletes);
        assert_eq!(event_count(&fixture, "profile_created"), 1);
        if deletes == 1 {
            assert_eq!(
                reply.reply,
                refusal(
                    expected_stage,
                    None,
                    UNCLEAN,
                    "Tell the person that the browser may still be running. Capture again only after they have checked.",
                )
            );
        } else {
            let remedy = "the capture directory could not be proved safe to remove; leave it in place and ask an operator to check the browser launch";
            // Of these, only the refused launch says what happened.
            let expected = match case {
                CleanupCase::UnprovenRefusal => refusal(expected_stage, None, UNCLEAN, remedy),
                _ => {
                    json!({"outcome": "capture_launch_failed", "stage": expected_stage, "remedy": remedy})
                }
            };
            assert_eq!(reply.reply, expected);
            // Whether the browser is gone cannot be read, so the next
            // capture's cleanup keeps the directory and refuses.
            *fixture.evidence.profile_use.lock().unwrap() = None;
            let retry = run_approved_for_launch_test(&fixture.module, &facts, || false).await;
            assert_eq!(retry.reply["outcome"], "capture_residue_present");
            assert_eq!(
                retry.reply["remedy"],
                "The previous sign-in may still be open. Close its Chrome window before trying again."
            );
            assert_eq!(fixture.fs.profile_delete_attempts.load(SeqCst), 0);
        }
    }
}
