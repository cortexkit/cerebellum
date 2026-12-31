use crate::browser_choice::{BrowserChoice, BrowserProduct, BrowserTiming, PlaneInputs};
use crate::browser_session::{BROWSER_CLOSE, BROWSER_LAUNCH};
use crate::tool_dispatch::handle_browser_control;
use crate::{HealthState, JournalPersistence, Planes};
use cerebellum_browser::for_tests::automatic::*;
#[cfg(target_os = "macos")]
use cerebellum_browser::for_tests::ScriptedQuery;
use cerebellum_browser::for_tests::{set_hooks, ConstructionHooks};
use cerebellum_core::identity::{AcceptedBindFacts, ProfileDisposition, SessionKind};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "tests/boundaries.rs"]
mod boundaries;
#[path = "tests/capture_and_navigate.rs"]
mod capture_and_navigate;
#[path = "tests/startup.rs"]
mod startup;

// Resolution permits are process-wide. These tests deliberately leave one
// reader blocked, so do not compete for its second permit with each other.
use cerebellum_browser::for_tests::resolution::{
    ResolutionFailure, ResolutionWorkers, TEST_LOCK as TESTS,
};

const UNVERIFIED: &str = "executable_probe_failed";
const SHORT_LAUNCH_BUDGET_MS: u64 = 10_000;

fn plane(hooks: Hooks) -> Planes {
    plane_with_timing(hooks, BrowserTiming::default())
}

fn short_launch_timing() -> BrowserTiming {
    let mut config = BrowserTiming::default().into_pathless_config();
    config.launch_handshake_deadline_ms = SHORT_LAUNCH_BUDGET_MS;
    BrowserTiming::from_config(&config)
}

fn plane_with_timing(hooks: Hooks, timing: BrowserTiming) -> Planes {
    plane_with_hooks(
        ConstructionHooks {
            automatic: Some(hooks),
            ..ConstructionHooks::default()
        },
        timing,
    )
}

fn plane_with_hooks(hooks: ConstructionHooks, timing: BrowserTiming) -> Planes {
    let mut input = PlaneInputs::new(
        crate::browser_choice::BrowserSettings {
            choice: BrowserChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
            timing,
        },
        true,
    );
    set_hooks(&mut input, hooks);
    Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        input,
    )
}

fn accepted() -> AcceptedBindFacts {
    let mut facts = AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "route"),
        None,
        None,
        None,
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    );
    facts.identity.conversation_key = "route".into();
    facts.identity.agent_project_id = "project".into();
    facts.identity.profile_disposition = ProfileDisposition::Disposable;
    facts.identity.session_kind = SessionKind::Subagent;
    facts.principal = Some(subc_protocol::Principal::Reserved {
        module_id: "prefrontal".into(),
    });
    facts.agent_project_id_attested = true;
    facts.session_kind_attested = true;
    facts.acts_as_agent = true;
    facts.identity.witness = cerebellum_core::dispatch_witness::DispatchWitness::armed();
    facts
}

async fn launch(plane: &Planes) -> Value {
    handle_browser_control(BROWSER_LAUNCH, &json!({}), &accepted(), plane).await
}

#[tokio::test]
async fn automatic_pathless_construction_installs_a_real_service_without_a_probe() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let plane = plane(fake_hooks(&effects, || {
        Err(ResolutionFailure::NotInstalled)
    }));
    assert!(plane
        .browser_config
        .as_ref()
        .unwrap()
        .executable_path
        .is_none());
    assert!(
        plane.launch_service.is_some(),
        "Automatic must not apply the configured file filter"
    );
    assert_eq!(effects.resolves.load(SeqCst), 0);
    effects.assert_no_custody_or_child();
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn automatic_service_resolves_a_pathless_launch_before_profile_work() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let seen = effects.clone();
    let plane = plane(fake_hooks(&effects, move || {
        Err(if seen.resolves.load(SeqCst) == 1 {
            ResolutionFailure::NotInstalled
        } else {
            ResolutionFailure::Unverified
        })
    }));
    for (expected, reply) in [
        (1, json!({"outcome": "executable_missing"})),
        (
            2,
            json!({"outcome": "identity_unverifiable", "reason_code": UNVERIFIED}),
        ),
    ] {
        assert_eq!(launch(&plane).await, reply);
        assert_eq!(
            effects.resolves.load(SeqCst),
            expected,
            "each retry must reach the resolver"
        );
        effects.assert_no_custody_or_child();
    }
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn explicit_fixture_uses_its_path_and_never_resolves_automatic() {
    use crate::browser_choice::{BrowserSettings, BrowserTiming};

    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let path = std::env::current_exe().unwrap();
    let mut config = BrowserTiming::default().into_pathless_config();
    config.executable_path = Some(path.clone());
    let settings = BrowserSettings {
        timing: BrowserTiming::from_config(&config),
        choice: BrowserChoice::Explicit(crate::BrowserSurface::Available(config.clone())),
    };
    let mut input = PlaneInputs::new(settings, false);
    set_hooks(
        &mut input,
        ConstructionHooks {
            automatic: Some(fake_hooks(&effects, || {
                panic!("Explicit entered Automatic resolution")
            })),
            ..ConstructionHooks::default()
        },
    );
    let planes = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        input,
    );
    assert_eq!(
        planes
            .browser_config
            .as_ref()
            .unwrap()
            .executable_path
            .as_ref(),
        Some(&path)
    );
    assert!(
        planes.launch_service.is_some(),
        "fixture executable satisfies the file check"
    );
    // The supplied fixture has no identity so launch refuses before starting a process.
    assert_eq!(
        launch(&planes).await,
        json!({"outcome":"internal_failure", "stage":"expected_identity"})
    );
    assert_eq!(effects.resolves.load(SeqCst), 0);
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn browser_launch_wire_distinguishes_confirmed_absence_from_unverified() {
    use crate::{control_flags, handle_tool_request_for_test_with_planes, Frame, FrameType};

    let _serial = TESTS.lock().await;
    for (failure, outcome, expected_reason) in [
        (ResolutionFailure::NotInstalled, "executable_missing", "The stable version of Google Chrome wasn’t found on this computer. Install it, then try again."),
        (ResolutionFailure::Unverified, "identity_unverifiable", "Couldn’t verify Google Chrome on this computer. Check the Chrome installation before trying again."),
    ] {
        let effects = Arc::new(Effects::default());
        let planes = plane(fake_hooks(&effects, move || Err(failure)));
        for (corr, request) in [
            (1, json!({"name":"browser_use","arguments":{"action":"launch"}})),
            (2, json!({"name":"browser.launch","arguments":{}})),
        ] {
            let frame = Frame::build(FrameType::Request, control_flags(), 4, 1, corr, serde_json::to_vec(&request).unwrap()).unwrap();
            let (writer, mut replies) = tokio::sync::mpsc::channel(8);
            handle_tool_request_for_test_with_planes(frame, &writer, &planes).await.unwrap();
            let response = replies.try_recv().unwrap();
            assert_eq!(response.header.ty, FrameType::Response);
            let reply: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(reply["outcome"], outcome, "{reply}");
            assert_eq!(reply["reason"], expected_reason, "{reply}");
            if outcome == "identity_unverifiable" {
                assert_eq!(reply["reason_code"], UNVERIFIED, "{reply}");
            }
        }
        assert_eq!(effects.resolves.load(SeqCst), 2);
        effects.assert_no_custody_or_child();
    }
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn stalled_resolution_times_out_without_blocking_a_following_attempt() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let (entered, entered_result) = tokio::sync::oneshot::channel();
    let (unblock, blocked) = mpsc::channel();
    let (dropped, drop_result) = tokio::sync::oneshot::channel();
    let gate = Mutex::new(Some((entered, blocked, dropped)));
    let fixture_effects = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        let next = gate.lock().unwrap().take();
        if let Some((entered, blocked, dropped)) = next {
            entered.send(()).unwrap();
            blocked.recv().unwrap();
            let mut proof = FixtureExecutable::new(fixture_effects.clone());
            proof.dropped = Some(dropped);
            Ok(proof)
        } else {
            Err(ResolutionFailure::NotInstalled)
        }
    });
    let time = clock(&mut hooks);
    let plane = Arc::new(plane_with_timing(hooks, short_launch_timing()));
    let caller = tokio::spawn({
        let plane = plane.clone();
        async move { launch(&plane).await }
    });
    let outside_bound = Duration::from_secs(2);
    tokio::time::timeout(outside_bound, entered_result)
        .await
        .unwrap()
        .unwrap();
    time.store(SHORT_LAUNCH_BUDGET_MS, SeqCst);
    assert_launch_budget_expired(
        tokio::time::timeout(outside_bound, caller)
            .await
            .unwrap()
            .unwrap(),
        None,
    );
    assert_eq!(effects.resolves.load(SeqCst), 1);
    effects.assert_no_custody_or_child();

    assert_eq!(
        tokio::time::timeout(outside_bound, launch(&plane))
            .await
            .unwrap(),
        json!({"outcome": "executable_missing"})
    );
    assert_eq!(effects.resolves.load(SeqCst), 2);
    unblock.send(()).unwrap();
    tokio::time::timeout(outside_bound, drop_result)
        .await
        .unwrap()
        .unwrap();
    effects.assert_no_custody_or_child();
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn assert_rolled_back(effects: &Effects) {
    let acquired = effects.acquisitions.lock().unwrap();
    assert_eq!(acquired.len(), 1);
    let acquired = &acquired[0];
    assert!(acquired.fresh);
    assert!(acquired.root.exists());
    assert!(
        !acquired.profile.exists(),
        "roll back the newly opened disposable profile"
    );
    assert!(
        !lease_is_held(&acquired.holder),
        "do not retain live custody"
    );
}

#[tokio::test]
async fn zero_budget_after_intent_rolls_back_without_creating_a_child() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || Ok(FixtureExecutable::new(next.clone())));
    let time = clock(&mut hooks);
    let storage = journal(&hooks);
    expire_before_creation(&mut hooks, time);
    let plane = plane_with_timing(hooks, short_launch_timing());

    let before = failure_stage_count("before_spawn");
    assert_launch_budget_expired(launch(&plane).await, Some("before_spawn"));
    assert!(failure_stage_count("before_spawn") > before);
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn cancellation_at_creation_names_the_stage_and_rolls_back() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || Ok(FixtureExecutable::new(next.clone())));
    let storage = journal(&hooks);
    #[cfg(target_os = "macos")]
    let query = backup_query(&hooks);
    let cancelled = crate::CancelHandle::pending();
    let gate_calls = cancel_before_creation(&mut hooks, &cancelled);
    let plane = plane(hooks);
    let guard = invocation_guard(cancelled.clone());
    let reply = crate::grant_enforcement::scope(cancelled, async {
        crate::grant_enforcement::track_invocation(&guard);
        launch(&plane).await
    })
    .await;
    assert_eq!(
        reply,
        json!({"outcome": "launch_cancelled", "stage": "before_spawn"})
    );
    assert_eq!(gate_calls.load(SeqCst), 1);
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    #[cfg(target_os = "macos")]
    assert_crash_report_directory_removed(&query);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "macos")]
fn assert_crash_report_directory_removed(query: &ScriptedQuery) {
    let asked = query.asked.lock().unwrap();
    let directory = asked
        .as_ref()
        .expect("query the created crash-report directory");
    assert!(
        !directory.try_exists().unwrap(),
        "remove the crash-report directory"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn expiry_during_profile_setup_starts_no_backup_query() {
    check_backup_expiry(true).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn expiry_during_the_backup_query_takes_precedence_over_a_late_answer() {
    check_backup_expiry(false).await;
}

#[cfg(target_os = "macos")]
async fn check_backup_expiry(before_query: bool) {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || Ok(FixtureExecutable::new(next.clone())));
    // A real negative answer is distinct from the launch budget expiring.
    let query = Arc::new(ScriptedQuery::included());
    use_backup_query(&mut hooks, query.clone());
    let observed = query.clone();
    let acquired = effects.clone();
    let start = Instant::now();
    read_clock(&mut hooks, move || {
        let expired = if before_query {
            !acquired.acquisitions.lock().unwrap().is_empty()
        } else {
            observed.asked.lock().unwrap().is_some()
        };
        if expired {
            start + Duration::from_secs(30)
        } else {
            start
        }
    });
    let storage = journal(&hooks);
    let plane = plane(hooks);
    let reply = launch(&plane).await;
    if before_query {
        assert!(
            query.asked.lock().unwrap().is_none(),
            "backup ran after expiry"
        );
    } else {
        assert_crash_report_directory_removed(&query);
    }
    assert_launch_budget_expired(reply, None);
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn automatic_fake_launch_refuses_a_backed_up_crash_reports_directory_and_rolls_back() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || Ok(FixtureExecutable::new(next.clone())));
    let query = Arc::new(ScriptedQuery::included());
    use_backup_query(&mut hooks, query.clone());
    let storage = journal(&hooks);
    let plane = plane(hooks);

    assert_eq!(
        launch(&plane).await,
        json!({
            "outcome": "internal_failure",
            "stage": "crash_reports_directory",
            "reason_code": "crash_reports_directory_backed_up",
        })
    );
    assert_eq!(effects.spawns.load(SeqCst), 0);
    assert_eq!(effects.releases.load(SeqCst), 0);
    assert_rolled_back(&effects);
    assert_crash_report_directory_removed(&query);
    assert!(reopened(&storage)
        .active_launch_record(1)
        .unwrap()
        .is_none());
    assert!(matches!(
        plane
            .sessions
            .acquire_launch_slot_for_profile("route", None),
        crate::browser_session::LaunchSlot::Acquired { .. }
    ));
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn invocation_guard(cancelled: crate::CancelHandle) -> Arc<crate::ability_grants::InvocationGuard> {
    use crate::ability_grants::{
        turn_on::AbilityVersion, AbilityGrants, GrantRow, InvocationGuard, Picks, Reach,
    };
    let store = Arc::new(AbilityGrants::in_memory());
    let site = "https://example.test".to_owned();
    let row = GrantRow {
        agent_id: "agent".into(),
        ability: "@fixture/browser".into(),
        reach: Reach {
            mail_address: false,
            apps: vec![],
            sites: vec![site.clone()],
            stores: vec![],
            app_commands: vec![],
        },
        reach_digest: "sha256:test".into(),
        acts_allowed: true,
        picks: Picks {
            mail_address: None,
            apps: vec![],
            sites: vec![site],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
    store
        .compare_and_write(row.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    let version = AbilityVersion {
        ability: row.ability.clone(),
        reach: row.reach.clone(),
        reach_digest: row.reach_digest.clone(),
        acts: true,
    };
    InvocationGuard::bind(
        &store,
        &row,
        snapshot().stamp,
        version,
        None,
        Some(cancelled),
    )
    .unwrap()
}

#[tokio::test]
async fn handshake_does_not_restart_the_budget_after_release() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let instant = Instant::now();
    let time = Arc::new(AtomicU64::new(0));
    let (release_time, read_time) = (time.clone(), time);
    let next = effects.clone();
    let mut hooks = fake_hooks(&effects, move || {
        let mut fixture = FixtureExecutable::new(next.clone());
        fixture.expire_on_release = Some(release_time.clone());
        Ok(fixture)
    });
    read_clock(&mut hooks, move || {
        instant + Duration::from_millis(read_time.load(SeqCst))
    });
    let plane = plane_with_timing(hooks, short_launch_timing());

    let reply = launch(&plane).await;
    assert_eq!(
        reply,
        json!({
            "outcome": "profile_startup_indeterminate",
            "stage": "handshake_deadline",
            "cause": "deadline_expired",
            "ambiguity": "indeterminate_startup_failure",
            "possible_reasons": ["external_profile_holder", "profile_unopenable_or_corrupt", "browser_startup_failure", "invalid_browser_invocation", "platform_or_sandbox_denial"],
        })
    );
    assert_eq!(effects.spawns.load(SeqCst), 1);
    assert_eq!(effects.releases.load(SeqCst), 1);
    assert_rolled_back(&effects);
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn assert_launch_budget_expired(reply: Value, stage: Option<&str>) {
    assert_eq!(reply["outcome"], "identity_unverifiable", "{reply}");
    assert_eq!(reply["reason_code"], "deadline_expired", "{reply}");
    assert_eq!(reply["stage"].as_str(), stage, "{reply}");
    assert!(
        reply["remedy"].as_str().unwrap().contains("times out"),
        "{reply}"
    );
}

fn failure_stage_count(name: &str) -> u64 {
    let report = crate::with_process_gauges(crate::HealthState::new().report());
    let crate::ModuleControlResponse::HealthCheck {
        metrics: Some(metrics),
        ..
    } = report
    else {
        panic!("expected a health report with metrics");
    };
    metrics["browserLaunchFailureStages"][name]
        .as_u64()
        .unwrap()
}

#[tokio::test]
async fn successful_automatic_launch_reports_both_checkpoints_and_is_recoverable() {
    let _serial = TESTS.lock().await;
    let effects = Arc::new(Effects::default());
    let next = effects.clone();
    let hooks = fake_hooks(&effects, move || Ok(FixtureExecutable::new(next.clone())));
    let storage = journal(&hooks);
    let plane = plane(hooks);

    let reply = launch(&plane).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    assert_eq!(
        reply["executable_identity_checkpoints"],
        "before_spawn_and_after_exec"
    );
    assert_eq!(reply.as_object().unwrap().len(), 5);
    assert_eq!(launch(&plane).await["outcome"], "browser_session_exists");
    assert_eq!(effects.resolves.load(SeqCst), 1);
    assert_eq!(effects.spawns.load(SeqCst), 1);
    assert_eq!(effects.releases.load(SeqCst), 1);

    let mut after_restart = reopened(&storage);
    let record = after_restart.active_launch_record(1).unwrap().unwrap();
    assert!(record.dispatched && record.attestation_trusted);
    assert_eq!(
        record.intent.launch_attempt_id,
        reply["browser_session_id"].as_str().unwrap()
    );
    let recovered = recover_released_shell(
        &mut after_restart,
        effects.acquisitions.lock().unwrap()[0].holder.clone(),
    );
    assert_eq!(recovered.outcomes, 1);
    assert!(recovered.journal_action);
    assert!(recovered.released);
    assert!(after_restart.active_launch_record(1).unwrap().is_none());

    let _ = handle_browser_control(
        BROWSER_CLOSE,
        &json!({"browser_session_id": reply["browser_session_id"]}),
        &accepted(),
        &plane,
    )
    .await;
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}
