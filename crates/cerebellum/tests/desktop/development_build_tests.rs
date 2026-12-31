//! The desktop app's review build as exercised through computer-use actions.
//!
//! Only `REVIEW_COPY_DRIVER` may drive a development build, and it does so
//! with no card: the call is admitted as if an "always" app grant were held,
//! and nothing is stored. Every other agent, and every other kind of caller
//! acting for the driver, is refused it. The daily app, the released app and
//! iPhone Mirroring stay refused for the driver too. A review build is also
//! refused if part of its identity cannot be read or if its signature belongs
//! to the release team.
//!
//! The `serve_as` helper calls with a carrier that has no answers queued and
//! checks that no question was sent: an admitted call that asked one would
//! wait for an answer that never comes.

use cerebellum::agent_grants::GrantHolder;
use cerebellum::computer_capability::apps::{ListedNameUnreadable, TargetResolver};
use cerebellum::computer_grants::{
    AlwaysOpenRoute, AppCode, AppIdentity, AppIdentityUnreadable, ConsentContext, GrantCaller,
    QuestionCarrier,
};
#[cfg(not(windows))]
use cerebellum::for_tests::{consent_context, desktop_planes};
use cerebellum::management::ManagementPlane;
use cerebellum_computer::app_state::source::{AppStateSource, ReadBounds, RunningApp};
use cerebellum_computer::capture::InMemoryCaptureBackend;
use cerebellum_computer::platform::{ProcessGrant, TargetResolution, UnreadableReason};
use cerebellum_desktop::computer_capability::*;
use cerebellum_desktop::for_tests::operator_apps::{
    driver_named_by, drives_development_builds, BOUND_DRIVER, RELEASE_TEAM_ID, REVIEW_COPY_DRIVER,
};
use cerebellum_desktop::for_tests::{element_actions, operator_apps, root::*};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

#[allow(dead_code)]
mod support {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/it/support/computer.rs"
    ));
}

use support::{InjectedCode, ScriptedCarrier};

type Plane = ComputerPlane<InMemoryCaptureBackend>;

/// The agent that develops the desktop app, as the fixture build names it.
const CKDESK: &str = BOUND_DRIVER;
/// Any other agent.
const OTHER_AGENT: &str = "agent_0badc0de";

/// One fixture process: what it claims, what it runs, and how it is signed.
struct App {
    bundle_identity: &'static str,
    pid: u32,
    name: &'static str,
    /// `None` when the executable cannot be read.
    executable: Option<&'static str>,
    signature: Result<AppIdentity, AppIdentityUnreadable>,
}

/// The review build; its process is signed ad hoc.
const DEV: &str = "dev.cortexkit.alfonso.review";
const DEV_PID: u32 = 7101;
/// The person's daily build, with the same executable and ad-hoc signing.
const DAILY: &str = "dev.cortexkit.alfonso";
/// The released app's identifier, running the development executable with
/// an ad-hoc signature: the identifier alone refuses it.
const RELEASED_BY_ID: &str = "io.cortexkit.alfonso.desktop";
/// A review identifier running the development executable, signed by the
/// release team: the signature alone refuses it.
const RELEASED_BY_SIGNATURE: &str = "dev.cortexkit.alfonso.review.signed";
/// An ordinary identifier, signed ad hoc, running the released executable:
/// the executable alone refuses it.
const RELEASED_BY_EXECUTABLE: &str = "com.example.Renamed";
/// A development identifier carrying the release team's signature.
const DEV_RELEASE_SIGNED: &str = "dev.cortexkit.alfonso.review.preview";
/// A development identifier whose process carries no signature at all.
const DEV_UNSIGNED: &str = "dev.cortexkit.alfonso.review.unsigned";
/// iPhone Mirroring.
const MIRRORING: &str = "com.apple.ScreenContinuity";
/// An application whose executable cannot be read, running under a name
/// that says Alfonso.
const UNIDENTIFIED: &str = "com.example.Mystery";
/// An application that cannot be resolved to a process at all, running
/// under a name that says Alfonso.
const UNRESOLVABLE: &str = "com.example.Unread";

fn ad_hoc() -> AppIdentity {
    AppIdentity {
        team_id: None,
        designated_requirement: "cdhash H\"0123456789abcdef0123456789abcdef01234567\"".into(),
        ad_hoc: true,
        apple_anchored: false,
    }
}

fn release_signed() -> AppIdentity {
    AppIdentity {
        team_id: Some(RELEASE_TEAM_ID.into()),
        designated_requirement: format!(
            "anchor apple generic and certificate leaf[subject.OU] = \"{RELEASE_TEAM_ID}\""
        ),
        ad_hoc: false,
        apple_anchored: false,
    }
}

fn apps() -> Vec<App> {
    let app = |bundle_identity, pid, name, executable, signature| App {
        bundle_identity,
        pid,
        name,
        executable,
        signature,
    };
    let fixture = support::grant();
    vec![
        app(
            support::TARGET_BUNDLE_ID,
            fixture.pid,
            "Safari",
            Some("Safari"),
            Ok(support::team_identity(support::FIXTURE_TEAM)),
        ),
        app(
            DEV,
            DEV_PID,
            "Alfonso",
            Some("alfonso-desktop"),
            Ok(ad_hoc()),
        ),
        app(
            RELEASED_BY_ID,
            7102,
            "Approvals",
            Some("alfonso-desktop"),
            Ok(ad_hoc()),
        ),
        app(
            RELEASED_BY_SIGNATURE,
            7103,
            "Signed Helper",
            Some("alfonso-desktop"),
            Ok(release_signed()),
        ),
        app(
            RELEASED_BY_EXECUTABLE,
            7104,
            "Renamed Helper",
            Some("Alfonso"),
            Ok(ad_hoc()),
        ),
        app(
            DEV_RELEASE_SIGNED,
            7105,
            "Preview",
            Some("alfonso-desktop"),
            Ok(release_signed()),
        ),
        app(
            DEV_UNSIGNED,
            7106,
            "Unsigned",
            Some("alfonso-desktop"),
            Err(AppIdentityUnreadable::Unsigned),
        ),
        app(
            MIRRORING,
            7107,
            "iPhone Mirroring",
            Some("iPhone Mirroring"),
            Ok(AppIdentity {
                team_id: None,
                designated_requirement: "anchor apple".into(),
                ad_hoc: false,
                apple_anchored: true,
            }),
        ),
        app(UNIDENTIFIED, 7108, "Alfonso Nightly", None, Ok(ad_hoc())),
        app(
            DAILY,
            7110,
            "Alfonso Daily",
            Some("alfonso-desktop"),
            Ok(ad_hoc()),
        ),
    ]
}

fn process(app: &App) -> ProcessGrant {
    ProcessGrant {
        pid: app.pid,
        bundle_identity: app.bundle_identity.to_string(),
        process_generation_evidence: format!("generation-{}", app.pid),
    }
}

/// The desktop's processes, each signed as its fixture says. The process of
/// [`UNRESOLVABLE`] cannot be identified.
struct Desktop(Vec<App>);

impl Desktop {
    fn app(&self, pid: u32) -> Option<&App> {
        self.0.iter().find(|app| app.pid == pid)
    }
}

impl TargetResolver for Desktop {
    fn resolve(&self, bundle_identity: &str) -> TargetResolution {
        if bundle_identity == UNRESOLVABLE {
            return TargetResolution::Unreadable(UnreadableReason::WindowListUnavailable);
        }
        self.0
            .iter()
            .find(|app| app.bundle_identity == bundle_identity)
            .map(process)
            .map_or(TargetResolution::NotRunning, TargetResolution::Resolved)
    }

    fn display_name(&self, grant: &ProcessGrant) -> Option<String> {
        self.app(grant.pid).map(|app| app.name.to_string())
    }

    fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        self.app(pid).map(process)
    }

    fn app_code(&self, grant: &ProcessGrant) -> Arc<dyn AppCode> {
        let signature = self
            .app(grant.pid)
            .map_or(Err(AppIdentityUnreadable::Unsigned), |app| {
                app.signature.clone()
            });
        Arc::new(InjectedCode::new(signature))
    }
}

struct Rig {
    desk: support::Desk,
    plane: Plane,
    management: Arc<ManagementPlane>,
}

fn rig() -> Rig {
    let desk = support::focused_text_desk();
    {
        let mut state = desk.state();
        state.running = Some(
            apps()
                .iter()
                .map(|app| RunningApp {
                    name: app.name.into(),
                    bundle_identity: app.bundle_identity.into(),
                    pid: app.pid,
                    frontmost: false,
                })
                .chain([RunningApp {
                    name: "Alfonso Beta".into(),
                    bundle_identity: UNRESOLVABLE.into(),
                    pid: 7109,
                    frontmost: false,
                }])
                .collect(),
        );
    }
    let executables: HashMap<u32, &'static str> = apps()
        .iter()
        .filter_map(|app| Some((app.pid, app.executable?)))
        .collect();
    let plane = ComputerPlane::with_result_schema_enforcement(ResultSchemaEnforcement::Withhold)
        .with_permission_liveness(support::live_permissions())
        .with_app_state_source(desk.source())
        .with_process_executable_reader(move |process| {
            executables.get(&process.pid).map(|name| name.to_string())
        });
    Rig {
        desk,
        plane,
        management: Arc::new(ManagementPlane::new(Arc::new(Desktop(apps())))),
    }
}

#[test]
fn development_snapshot_reports_a_clean_ad_hoc_signature_and_release_mismatch() {
    let desktop = Desktop(apps());
    let grant = desktop.process_for_pid(DEV_PID).unwrap();
    let management = ManagementPlane::new(Arc::new(desktop));
    let snapshot = operator_apps::development_build_snapshot(&management.apps, &grant);
    assert_eq!(snapshot["pid"], DEV_PID);
    assert_eq!(snapshot["bundle_identity"], DEV);
    assert_eq!(snapshot["app_need_is_app"], true);
    assert_eq!(snapshot["identity"]["ok"]["team_id"], Value::Null);
    assert_eq!(snapshot["identity"]["ok"]["ad_hoc"], true);
    assert_eq!(
        snapshot["identity"]["ok"]["designated_requirement"],
        "cdhash H\"0123456789abcdef0123456789abcdef01234567\""
    );
    assert_eq!(
        snapshot["satisfies_release_requirement"],
        json!({"ok": false})
    );
    assert_eq!(
        snapshot["release_requirement"],
        "anchor apple generic and certificate leaf[subject.OU] = \"5R5846NBPW\""
    );
}

#[test]
fn development_snapshot_preserves_both_signature_errors_even_when_identity_fails() {
    let mut fixtures = apps();
    let app = fixtures.iter_mut().find(|app| app.pid == DEV_PID).unwrap();
    let detail = "signature reader: OSStatus -67050\npath: /Volumes/Example Disk/Example.app";
    app.signature = Err(AppIdentityUnreadable::Failed {
        detail: detail.into(),
    });
    let grant = process(app);
    let management = ManagementPlane::new(Arc::new(Desktop(fixtures)));
    let snapshot = operator_apps::development_build_snapshot(&management.apps, &grant);
    for field in ["identity", "satisfies_release_requirement"] {
        assert_eq!(snapshot[field]["detail"], detail);
        assert_eq!(
            snapshot[field]["error"],
            "Failed { detail: \"signature reader: OSStatus -67050\\npath: /Volumes/Example Disk/Example.app\" }"
        );
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn ckdesk_operator_refusal_reports_the_first_failed_development_check() {
    let rig = rig();
    for (target, condition, remedy_contains) in [
        (DEV_RELEASE_SIGNED, "release_signed", None),
        (
            DEV_UNSIGNED,
            "signature_unreadable",
            Some("couldn't verify this app's signature"),
        ),
        (RELEASED_BY_ID, "not_a_development_build", None),
        (
            UNIDENTIFIED,
            "title_fallback",
            Some("its name suggests it may be the released app"),
        ),
        (
            "Alfonso Beta",
            "process_unresolved",
            Some("couldn't identify this app's running process"),
        ),
    ] {
        let reply = rig
            .serve_as(
                &head(CKDESK),
                "computer.read_state",
                json!({"target":target}),
            )
            .await;
        assert_refused(&reply, target);
        if let Some(text) = remedy_contains {
            assert!(reply["remedy"].as_str().unwrap().contains(text), "{reply}");
        } else {
            assert_eq!(reply["remedy"], operator_apps::refusal()["remedy"]);
        }
        let check = &reply["detail"]["development_build_check"];
        assert_eq!(check["condition"], condition, "{target}: {reply}");
        match condition {
            "signature_unreadable" => assert_eq!(check["error_kind"], "Unsigned"),
            "not_a_development_build" => assert_eq!(check["classes"]["bundle_identity"], "always"),
            "title_fallback" => {
                assert_eq!(check["bundle_identity_present"], true);
                assert_eq!(check["executable_present"], false);
            }
            "process_unresolved" => {
                assert!(check["error"].is_string());
                assert_eq!(check["processes"], json!([{"pid":7109}]));
            }
            _ => {}
        }
    }
    assert!(rig.plane.result_schema_findings().is_empty());
}

#[cfg(not(windows))]
#[tokio::test]
async fn unreadable_program_location_refuses_with_path_error_and_recovery() {
    const PATH: &str = "/Volumes/Example Disk/Review.app/Contents/MacOS/example-desktop";
    let mut rig = rig();
    pretend_process_executable(
        &mut rig.plane,
        Arc::new(|_| {
            Err(operator_apps::unreadable_program_location(
                Some(PATH.into()),
                Some(std::io::ErrorKind::PermissionDenied),
                None,
            ))
        }),
    );
    let reply = rig
        .serve_as(&head(CKDESK), "computer.read_state", json!({"target": DEV}))
        .await;
    assert_refused(&reply, DEV);
    assert_eq!(
        reply["remedy"],
        format!("Cerebellum couldn't read the running app's program location at {PATH} to confirm it's a development build, so it treats the app as the released one. Run the development build from a location Cerebellum can read (an internal disk), then retry. Cerebellum checked the named app ({DEV}).")
    );
    assert_eq!(
        reply["detail"]["development_build_check"],
        json!({"condition":"executable_unreadable", "path":PATH, "error":"permission denied"})
    );
    assert!(rig.plane.result_schema_findings().is_empty());
}

#[cfg(not(windows))]
#[tokio::test]
async fn every_action_rechecks_the_same_development_build_evidence() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut rig = rig();
    let readable = Arc::new(AtomicBool::new(true));
    let app_readable = Arc::clone(&readable);
    let original = Arc::clone(executable_reader(&rig.plane));
    pretend_process_executable(
        &mut rig.plane,
        Arc::new(move |process| {
            if process.pid == DEV_PID && !app_readable.load(Ordering::Relaxed) {
                return Err(operator_apps::unreadable_program_location(
                    None,
                    Some(std::io::ErrorKind::PermissionDenied),
                    None,
                ));
            }
            original(process)
        }),
    );
    let ckdesk = head(CKDESK);
    let read = rig
        .serve_as(&ckdesk, "computer.read_state", json!({"target": DEV}))
        .await;
    assert_eq!(read["outcome"], "completed", "{read}");
    let element = rig.element_of(DEV);

    readable.store(false, Ordering::Relaxed);
    for (action, arguments, source) in [
        (
            "computer.read_state",
            json!({"target": DEV}),
            "the named app",
        ),
        (
            "computer.press_element",
            json!({"element_id": element}),
            "the element's app",
        ),
        (
            "computer.takeover_scroll",
            json!({"target": DEV,"axis":"vertical","amount_lines":15}),
            "the named app",
        ),
    ] {
        let reply = rig.serve_as(&ckdesk, action, arguments).await;
        assert_refused(&reply, action);
        assert_eq!(
            reply["detail"]["development_build_check"],
            json!({"condition":"executable_unreadable", "error":"permission denied"}),
            "{action}: {reply}"
        );
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .ends_with(&format!("Cerebellum checked {source} ({DEV}).")),
            "{reply}"
        );
    }
    assert!(rig.plane.result_schema_findings().is_empty());
}

#[cfg(not(windows))]
#[tokio::test]
async fn scroll_refusal_distinguishes_the_frontmost_app_and_the_app_under_the_pointer() {
    let mut rig = rig();
    let original = Arc::clone(executable_reader(&rig.plane));
    pretend_process_executable(
        &mut rig.plane,
        Arc::new(move |process| {
            if process.pid == DEV_PID {
                return Err(operator_apps::unreadable_program_location(
                    None,
                    None,
                    Some("confirm the program location still belonged to the same running process"),
                ));
            }
            original(process)
        }),
    );
    for (hit, source) in [
        (None, "the frontmost app"),
        (Some((2, Some(DEV_PID))), "the app under the pointer"),
    ] {
        {
            let mut desk = rig.desk.state();
            desk.frontmost = Some(DEV_PID);
            desk.real_cursor = Some((10.0, 10.0));
            desk.system_wide_hit = hit;
        }
        let reply = rig
            .serve_as(
                &head(CKDESK),
                "computer.takeover_scroll",
                json!({"target":support::TARGET_BUNDLE_ID,"axis":"vertical","amount_lines":15}),
            )
            .await;
        assert_refused(&reply, source);
        assert_eq!(
            reply["detail"]["development_build_check"],
            json!({"condition":"executable_unreadable"})
        );
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(
            remedy.contains(
                "confirm the program location still belonged to the same running process"
            ),
            "{reply}"
        );
        assert!(
            remedy.ends_with(&format!("Cerebellum checked {source} ({DEV}).")),
            "{reply}"
        );
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn ckdesk_operator_refusal_retains_a_short_signature_reader_error() {
    let mut rig = rig();
    let mut fixtures = apps();
    fixtures
        .iter_mut()
        .find(|app| app.pid == DEV_PID)
        .unwrap()
        .signature = Err(AppIdentityUnreadable::Failed {
        detail: "SigningInformation(-67050)".into(),
    });
    rig.management = Arc::new(ManagementPlane::new(Arc::new(Desktop(fixtures))));
    let reply = rig
        .serve_as(&head(CKDESK), "computer.read_state", json!({"target": DEV}))
        .await;
    assert_refused(&reply, DEV);
    assert_eq!(
        reply["detail"]["development_build_check"],
        json!({
            "condition":"signature_unreadable", "error_kind":"Failed", "error":"SigningInformation(-67050)",
        })
    );
}

#[tokio::test]
async fn other_callers_operator_refusals_remain_byte_identical() {
    let rig = rig();
    let mut unattested = head(CKDESK);
    unattested.durable_identity_attested = false;
    let mut worker = head(CKDESK);
    worker.holder = Some(GrantHolder::Worker {
        agent_id: CKDESK.into(),
        scope_ref: "worker-scope".into(),
    });
    let expected = serde_json::to_vec(&json!({
        "outcome":"authorization_denied",
        "reason":"operator_app_blocked",
        "remedy":"The Fonso may not use this app, because it confirms the person's own actions; nothing was read or done in it, and nobody was asked. No Fonso may use it, so ask the person to act in the app themselves.",
        "screen_lock_state":"unknown",
    })).unwrap();
    for caller in [head(OTHER_AGENT), unattested, worker] {
        for target in [
            DEV,
            DEV_UNSIGNED,
            RELEASED_BY_ID,
            UNIDENTIFIED,
            "Alfonso Beta",
        ] {
            let reply = rig
                .serve_as(&caller, "computer.read_state", json!({"target":target}))
                .await;
            assert_eq!(
                serde_json::to_vec(&reply).unwrap(),
                expected,
                "{target}: {reply}"
            );
        }
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn a_release_requirement_read_error_stays_closed_and_names_the_error() {
    struct Code;
    impl AppCode for Code {
        fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
            Ok(ad_hoc())
        }
        fn satisfies(&self, _: &str) -> Result<bool, AppIdentityUnreadable> {
            Err(AppIdentityUnreadable::Failed {
                detail: "TimedOut".into(),
            })
        }
    }
    struct Resolver(Desktop);
    impl TargetResolver for Resolver {
        fn resolve(&self, bundle_identity: &str) -> TargetResolution {
            self.0.resolve(bundle_identity)
        }
        fn app_code(&self, _: &ProcessGrant) -> Arc<dyn AppCode> {
            Arc::new(Code)
        }
    }
    let mut rig = rig();
    rig.management = Arc::new(ManagementPlane::new(Arc::new(Resolver(Desktop(apps())))));
    let reply = rig
        .serve_as(&head(CKDESK), "computer.read_state", json!({"target": DEV}))
        .await;
    assert_refused(&reply, DEV);
    assert_eq!(
        reply["detail"]["development_build_check"],
        json!({
            "condition":"signature_unreadable","error_kind":"Failed","error":"TimedOut",
        })
    );
}

/// A head the daemon attested, as the route's accepted bind names it.
fn head(agent: &str) -> GrantCaller {
    GrantCaller::new(
        support::identity().conversation_key,
        agent.to_string(),
        true,
    )
}

/// A consent context that asks through `carrier`.
fn asking(caller: GrantCaller, carrier: &ScriptedCarrier) -> ConsentContext {
    let (sender, drain) = tokio::sync::watch::channel(false);
    // Kept alive: a dropped sender would read as a drain.
    std::mem::forget(sender);
    ConsentContext::new(
        caller,
        Some(Arc::new(carrier.clone()) as Arc<dyn QuestionCarrier>),
        Arc::new(AlwaysOpenRoute),
        drain,
        None,
    )
}

impl Rig {
    async fn serve(&self, name: &str, arguments: Value, consent: ConsentContext) -> Value {
        let clock = cerebellum_core::clock::FakeClock::new();
        self.plane
            .serve(
                servable(name).expect("the row is served"),
                &arguments,
                ServeContext {
                    cancel: cerebellum::CancelHandle::pending(),
                    grantee: support::GRANTEE,
                    identity: support::identity(),
                    apps: &self.management.apps,
                    consent,
                    clock: &clock,
                    now_ms: 10,
                },
                |_| InMemoryCaptureBackend::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("{name} replied outside its row: {error:?}"))
    }

    /// Serve as `caller` with nobody to answer, and check nobody was asked.
    async fn serve_as(&self, caller: &GrantCaller, name: &str, arguments: Value) -> Value {
        let carrier = ScriptedCarrier::answering(&[]);
        let reply = self
            .serve(name, arguments, asking(caller.clone(), &carrier))
            .await;
        assert!(
            carrier.questions().is_empty(),
            "{name}: the person was asked: {reply}"
        );
        reply
    }

    /// An element id read from the process of `bundle_identity`.
    fn element_of(&self, bundle_identity: &str) -> String {
        let app = apps()
            .into_iter()
            .find(|app| app.bundle_identity == bundle_identity)
            .expect("a fixture app");
        let process = process(&app);
        let raw = self
            .desk
            .read_app_state(&process, ReadBounds::default())
            .expect("the desk reads");
        let read = self.management.apps.app_state_sessions().observe(
            &support::identity().conversation_key,
            &process,
            &raw,
        );
        read.roots[0].children[0]
            .element_id
            .clone()
            .expect("the text field is numbered")
    }

    fn listed(&self, reply: &Value) -> Vec<String> {
        assert_eq!(reply["outcome"], "completed", "{reply}");
        reply["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .map(|app| app["bundle_identity"].as_str().unwrap().to_string())
            .collect()
    }
}

fn assert_refused(reply: &Value, what: &str) {
    assert_eq!(reply["outcome"], "authorization_denied", "{what}: {reply}");
    assert_eq!(reply["reason"], "operator_app_blocked", "{what}: {reply}");
}

/// Refused on `target` by name and, for a fixture app, on an element read
/// from it.
async fn assert_target_refused(rig: &Rig, caller: &GrantCaller, target: &str) {
    let reply = rig
        .serve_as(caller, "computer.read_state", json!({"target": target}))
        .await;
    assert_refused(&reply, target);
    let reply = rig
        .serve_as(
            caller,
            "computer.keys",
            json!({"target": target, "keys": ["s"]}),
        )
        .await;
    assert_refused(&reply, target);
    if apps().iter().any(|app| app.bundle_identity == target) {
        let element = rig.element_of(target);
        let reply = rig
            .serve_as(
                caller,
                "computer.write_text",
                json!({"element_id": element, "text": "hi", "write_mode": "replace_value"}),
            )
            .await;
        assert_refused(&reply, target);
    }
    assert!(rig.desk.state().writes.is_empty(), "{target}: wrote");
}

#[test]
fn the_agent_the_build_names_is_the_one_development_build_driver() {
    assert_eq!(REVIEW_COPY_DRIVER, Some(CKDESK));
    assert_eq!(driver_named_by(""), None);
}

#[tokio::test]
async fn review_build_driver_cannot_use_the_ad_hoc_daily_app() {
    let rig = rig();
    assert_target_refused(&rig, &head(CKDESK), DAILY).await;
}

#[cfg(not(windows))]
#[tokio::test]
async fn review_build_is_admitted_only_with_the_matching_executable() {
    let mut rig = rig();
    let ckdesk = head(CKDESK);
    let read = rig
        .serve_as(&ckdesk, "computer.read_state", json!({"target": DEV}))
        .await;
    assert_eq!(read["outcome"], "completed", "{read}");

    pretend_process_executable(&mut rig.plane, Arc::new(|_| Ok("other-program".into())));
    assert_target_refused(&rig, &ckdesk, DEV).await;
}

#[cfg(not(windows))]
#[tokio::test]
async fn ckdesk_drives_a_development_build_with_no_card_and_no_stored_grant() {
    let rig = rig();
    let ckdesk = head(CKDESK);
    let reply = rig
        .serve_as(&ckdesk, "computer.read_state", json!({"target": DEV}))
        .await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    // The fixture's text field belongs to the development build's process,
    // and its value can be written.
    {
        let mut desk = rig.desk.state();
        let field = desk.elements.get_mut(&2).expect("the text field");
        field.facts.pid = Some(DEV_PID);
        field.facts.value_settable = true;
    }
    let element = rig.element_of(DEV);
    let reply = rig
        .serve_as(
            &ckdesk,
            "computer.write_text",
            json!({"element_id": element, "text": "hi", "write_mode": "replace_value"}),
        )
        .await;
    assert_ne!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(rig.desk.state().writes.len(), 1, "{reply}");
    // Admitted without a grant: none was recorded for the conversation.
    let need = rig.management.apps.app_need(
        DEV,
        &process(&apps().into_iter().find(|app| app.pid == DEV_PID).unwrap()),
        String::new(),
    );
    assert!(!rig.management.apps.computer_grants().holds(&ckdesk, &need));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_never_exempts_even_ckdesk_from_the_operator_floor() {
    let rig = rig();
    let caller = head(CKDESK);
    assert!(!drives_development_builds(&caller));
    assert_target_refused(&rig, &caller, DEV).await;
    let read = rig
        .serve_as(&caller, "computer.read_state", json!({"target": DEV}))
        .await;
    assert!(
        read["detail"].get("development_build_check").is_none(),
        "{read}"
    );
    let list = rig.serve_as(&caller, "computer.list_apps", json!({})).await;
    assert!(!rig.listed(&list).contains(&DEV.into()), "{list}");
}

#[tokio::test]
async fn any_other_agent_is_refused_a_development_build() {
    let rig = rig();
    assert_target_refused(&rig, &head(OTHER_AGENT), DEV).await;
}

#[tokio::test]
async fn a_worker_acting_for_ckdesk_is_refused_a_development_build() {
    let rig = rig();
    let worker = GrantCaller {
        holder: Some(GrantHolder::Worker {
            agent_id: CKDESK.into(),
            scope_ref: "worker-scope".into(),
        }),
        conversation_key: support::identity().conversation_key,
        agent_project_id: CKDESK.into(),
        scope: None,
        durable_identity_attested: false,
    };
    assert_target_refused(&rig, &worker, DEV).await;
}

/// The caller a route's bind leads to, through the same derivation a live
/// computer call takes.
#[cfg(not(windows))]
fn caller_from_scope(attributes: subc_protocol::scope::ScopeAttributes) -> ConsentContext {
    let core = cerebellum::session_caller_principal_for_test().expect("the session caller");
    let stamp = subc_protocol::scope::ScopeStamp::new(
        core.clone(),
        "scope-1",
        1,
        subc_protocol::scope::ScopeKind::Head,
    )
    .with_attributes(attributes)
    .with_owner_authorized(true);
    let facts = cerebellum_core::identity::AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "test-session".to_string()),
        Some(core),
        Some(&json!({
            "sessionKind": "primary",
            "effectiveCapabilityScope": ["*"],
        })),
        Some(&["elicitation".to_string()]),
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".to_string(),
        },
    )
    .with_scope(Some(stamp));
    let planes = desktop_planes(Arc::new(cerebellum::HealthState::default()), None);
    let (writer, _frames) = tokio::sync::mpsc::channel(1);
    consent_context(&planes, &facts, &writer, 7, 1)
}

#[cfg(not(windows))]
#[tokio::test]
async fn a_scope_naming_ckdesk_only_on_behalf_of_it_is_refused() {
    // The control: a scope with the development agent identity and delegation is its head.
    let delegated = caller_from_scope(
        subc_protocol::scope::ScopeAttributes::new()
            .with_agent_id(Some(CKDESK.into()))
            .with_delegates(true),
    );
    assert!(
        drives_development_builds(&delegated.caller),
        "{:?}",
        delegated.caller
    );
    let rig = rig();
    let reply = rig
        .serve_as(
            &delegated.caller,
            "computer.read_state",
            json!({"target": DEV}),
        )
        .await;
    assert_eq!(reply["outcome"], "completed", "{reply}");

    // A scope that names the development agent only as the agent it works for has
    // no agent of its own and gets none of the development agent's authority.
    let attributed = caller_from_scope(
        subc_protocol::scope::ScopeAttributes::new().with_on_behalf_of_agent(Some(CKDESK.into())),
    );
    assert!(
        !drives_development_builds(&attributed.caller),
        "{:?}",
        attributed.caller
    );
    let reply = rig
        .serve("computer.read_state", json!({"target": DEV}), attributed)
        .await;
    assert_refused(&reply, "on_behalf_of_agent");
}

#[tokio::test]
async fn ckdesk_is_refused_the_released_app_by_id_by_signature_and_by_executable() {
    let rig = rig();
    let ckdesk = head(CKDESK);
    for target in [
        RELEASED_BY_ID,
        RELEASED_BY_SIGNATURE,
        RELEASED_BY_EXECUTABLE,
        // Named while not running, under a child of the released identifier.
        "io.cortexkit.alfonso.desktop.helper",
    ] {
        assert_target_refused(&rig, &ckdesk, target).await;
    }
}

#[tokio::test]
async fn ckdesk_is_refused_iphone_mirroring() {
    let rig = rig();
    assert_target_refused(&rig, &head(CKDESK), MIRRORING).await;
    assert_target_refused(&rig, &head(CKDESK), "iPhone Mirroring").await;
}

#[tokio::test]
async fn safety_level_signed_apps_does_not_bypass_the_operator_app_block() {
    let rig = rig();
    let carrier = ScriptedCarrier::answering(&[]);
    for target in [RELEASED_BY_SIGNATURE, MIRRORING] {
        let mut consent = asking(head(CKDESK), &carrier);
        consent.approvals.signed_apps = true;
        let reply = rig
            .serve("computer.read_state", json!({"target":target}), consent)
            .await;
        assert_refused(&reply, target);
    }
    assert!(carrier.questions().is_empty());
}

#[tokio::test]
async fn ckdesk_is_refused_a_development_id_signed_by_the_release_team_or_unsigned() {
    let rig = rig();
    assert_target_refused(&rig, &head(CKDESK), DEV_RELEASE_SIGNED).await;
    assert_target_refused(&rig, &head(CKDESK), DEV_UNSIGNED).await;
}

#[tokio::test]
async fn ckdesk_is_refused_an_unidentified_app_titled_alfonso() {
    let rig = rig();
    // Its executable cannot be read, so it might be the released app.
    assert_target_refused(&rig, &head(CKDESK), UNIDENTIFIED).await;
    // Its process cannot be identified at all.
    let reply = rig
        .serve_as(
            &head(CKDESK),
            "computer.read_state",
            json!({"target": "Alfonso Beta"}),
        )
        .await;
    assert_refused(&reply, "Alfonso Beta");
}

/// The running-application record and the window server can name one process
/// differently. When its executable cannot be read, a name from either that
/// says Alfonso refuses it, even if the other says something else or fails.
#[test]
fn an_unidentified_app_is_refused_when_either_of_its_names_says_alfonso() {
    /// Names the process as macOS does: the running-application name first,
    /// and the listed name only when that is missing.
    struct TwoNames {
        running: Option<&'static str>,
        listed: Option<&'static str>,
    }
    impl TargetResolver for TwoNames {
        fn resolve(&self, _: &str) -> TargetResolution {
            unreachable!("the process is already resolved")
        }
        fn display_name(&self, _: &ProcessGrant) -> Option<String> {
            self.running.or(self.listed).map(str::to_owned)
        }
        fn listed_name(&self, _: &ProcessGrant) -> Result<Option<String>, ListedNameUnreadable> {
            Ok(self.listed.map(str::to_owned))
        }
    }

    let rig = rig();
    let unidentified = apps()
        .into_iter()
        .find(|app| app.bundle_identity == UNIDENTIFIED)
        .expect("a fixture app");
    let grant = process(&unidentified);
    for (running, listed, refused) in [
        (Some("Helper"), Some("Alfonso"), true),
        (Some("Alfonso"), Some("Helper"), true),
        (Some("Helper"), Some("Helper"), false),
        (None, Some("Alfonso"), true),
        (Some("Alfonso"), None, true),
        (Some("Helper"), None, false),
        // With no name at all, the bundle identity stands in for it.
        (None, None, false),
    ] {
        let management = Arc::new(ManagementPlane::new(Arc::new(TwoNames { running, listed })));
        let refusal = rig
            .plane
            .operator_lookup(&management.apps, &head(OTHER_AGENT))
            .process_refusal(&grant, Vec::new(), true);
        assert_eq!(refusal.is_some(), refused, "{running:?} {listed:?}");
        if let Some(reply) = refusal {
            assert_refused(&reply, "unidentified");
        }
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn list_apps_shows_development_builds_to_ckdesk_alone() {
    let rig = rig();
    // The application whose process cannot be identified is left out for
    // every caller, since its name says Alfonso.
    let ordinary = [support::TARGET_BUNDLE_ID];
    for (caller, expected) in [
        (head(CKDESK), vec![DEV]),
        (head(OTHER_AGENT), vec![]),
        (
            GrantCaller {
                holder: None,
                conversation_key: support::identity().conversation_key,
                agent_project_id: String::new(),
                scope: None,
                durable_identity_attested: false,
            },
            vec![],
        ),
    ] {
        let reply = rig.serve_as(&caller, "computer.list_apps", json!({})).await;
        let mut listed = rig.listed(&reply);
        listed.sort();
        let mut expected: Vec<String> = expected
            .into_iter()
            .chain(ordinary)
            .map(str::to_string)
            .collect();
        expected.sort();
        assert_eq!(listed, expected, "{caller:?}: {reply}");
    }
}

/// Windows shell, sign-in, lock and protection surfaces are refused by name
/// before any process is resolved or grant looked up, even when one is
/// running and verifiable; an ordinary packaged app still reaches resolution.
#[tokio::test]
async fn windows_protected_surfaces_are_refused_before_any_grant_lookup() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counting {
        resolved: AtomicUsize,
        code: AtomicUsize,
    }
    struct Resolver(Arc<Counting>);
    impl TargetResolver for Resolver {
        fn resolve(&self, bundle_identity: &str) -> TargetResolution {
            self.0.resolved.fetch_add(1, Ordering::SeqCst);
            // Every target would resolve, so only an earlier refusal stops it.
            TargetResolution::Resolved(ProcessGrant {
                pid: 7200,
                bundle_identity: bundle_identity.into(),
                process_generation_evidence: "generation-7200".into(),
            })
        }
        fn app_code(&self, _: &ProcessGrant) -> Arc<dyn AppCode> {
            self.0.code.fetch_add(1, Ordering::SeqCst);
            Arc::new(InjectedCode::new(Ok(support::team_identity(
                support::FIXTURE_TEAM,
            ))))
        }
    }

    for target in [
        "win-package:Microsoft.LockApp_cw5n1h2txyewy!WindowsDefaultLockScreen",
        "win-package:Microsoft.AAD.BrokerPlugin_cw5n1h2txyewy!App",
        "win-package:Microsoft.Windows.CloudExperienceHost_cw5n1h2txyewy!App",
        "win-package:Microsoft.CredDialogHost_cw5n1h2txyewy!App",
        "win-package:Microsoft.AccountsControl_cw5n1h2txyewy!App",
        "win-package:Microsoft.Windows.SecHealthUI_cw5n1h2txyewy!SecHealthUI",
        "win-package:Microsoft.SecHealthUI_8wekyb3d8bbwe!SecHealthUI",
        "win-package:Microsoft.YourPhone_8wekyb3d8bbwe!App",
        "SearchHost.exe",
        "CredentialUIBroker.exe",
        r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\TextInputHost.exe",
    ] {
        let counting = Arc::new(Counting::default());
        let mut rig = rig();
        rig.management = Arc::new(ManagementPlane::new(Arc::new(Resolver(counting.clone()))));
        let reply = rig
            .serve_as(
                &head("ordinary-agent"),
                "computer.read_state",
                json!({"target": target}),
            )
            .await;
        assert_refused(&reply, target);
        assert_eq!(counting.resolved.load(Ordering::SeqCst), 0, "{target}");
        assert_eq!(counting.code.load(Ordering::SeqCst), 0, "{target}");
    }

    let settings =
        "win-package:windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";
    let counting = Arc::new(Counting::default());
    let mut rig = rig();
    rig.management = Arc::new(ManagementPlane::new(Arc::new(Resolver(counting.clone()))));
    // Deny any question, so the call ends whether or not one is asked.
    let carrier = ScriptedCarrier::answering(&["deny"]);
    let reply = rig
        .serve(
            "computer.read_state",
            json!({"target": settings}),
            asking(head("ordinary-agent"), &carrier),
        )
        .await;
    assert_ne!(reply["reason"], "operator_app_blocked", "{reply}");
    assert!(
        counting.resolved.load(Ordering::SeqCst) > 0,
        "Settings never reached resolution: {reply}"
    );
}

/// One application under test, named as macOS names it: by its own record and
/// by the window server's list, each of which can be missing. It has no
/// readable process unless `identified` is set.
struct TwoSources {
    running: &'static str,
    listed: Listed,
    /// Whether this platform has a window server list of names at all.
    lists_names: bool,
    identified: bool,
    /// What Windows says about a process it gives no identity for.
    operator_app: bool,
    listings: std::sync::atomic::AtomicUsize,
}

/// What the window server's list says about it: `Ok(None)` when it has no
/// window there.
type Listed = Result<Option<&'static str>, ListedNameUnreadable>;

/// Its bundle identity says nothing about Alfonso.
const HELPER: &str = "com.example.Helper";
const HELPER_PID: u32 = 7301;

impl TwoSources {
    fn new(running: &'static str, listed: Listed) -> Self {
        Self {
            running,
            listed,
            lists_names: true,
            identified: false,
            operator_app: false,
            listings: Default::default(),
        }
    }

    fn grant() -> ProcessGrant {
        ProcessGrant {
            pid: HELPER_PID,
            bundle_identity: HELPER.into(),
            process_generation_evidence: "generation-7301".into(),
        }
    }

    fn listings(&self) -> usize {
        self.listings.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl TargetResolver for TwoSources {
    fn resolve(&self, bundle_identity: &str) -> TargetResolution {
        if bundle_identity != HELPER {
            Desktop(apps()).resolve(bundle_identity)
        } else if self.identified {
            TargetResolution::Resolved(TwoSources::grant())
        } else {
            TargetResolution::Unreadable(UnreadableReason::GenerationUnreadable { pid: HELPER_PID })
        }
    }

    fn display_name(&self, grant: &ProcessGrant) -> Option<String> {
        (grant.pid == HELPER_PID).then(|| self.running.to_owned())
    }

    fn listed_name(&self, grant: &ProcessGrant) -> Result<Option<String>, ListedNameUnreadable> {
        self.listings
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(grant.pid, HELPER_PID);
        Ok(self.listed?.map(str::to_owned))
    }

    fn has_listed_names(&self) -> bool {
        self.lists_names
    }

    fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        (self.identified && pid == HELPER_PID).then(TwoSources::grant)
    }

    fn is_operator_app(&self, pid: u32) -> bool {
        self.operator_app && pid == HELPER_PID
    }

    fn app_code(&self, grant: &ProcessGrant) -> Arc<dyn AppCode> {
        if grant.pid == HELPER_PID {
            return Arc::new(InjectedCode::new(Ok(support::team_identity(
                support::FIXTURE_TEAM,
            ))));
        }
        Desktop(apps()).app_code(grant)
    }
}

/// A desk whose frontmost and only other application is `names`, running
/// `executable` where that can be read.
fn rig_with(names: &Arc<TwoSources>, executable: Option<&'static str>) -> Rig {
    let mut rig = rig();
    {
        let mut desk = rig.desk.state();
        desk.frontmost = Some(HELPER_PID);
        desk.running = Some(vec![RunningApp {
            name: names.running.into(),
            bundle_identity: HELPER.into(),
            pid: HELPER_PID,
            frontmost: true,
        }]);
    }
    let original = Arc::clone(executable_reader(&rig.plane));
    pretend_process_executable(
        &mut rig.plane,
        Arc::new(move |process| {
            if process.pid == HELPER_PID {
                executable.map(str::to_owned).ok_or_else(Default::default)
            } else {
                original(process)
            }
        }),
    );
    rig.management = Arc::new(ManagementPlane::new(names.clone()));
    rig
}

impl Rig {
    fn lookup(&self) -> operator_apps::Lookup {
        self.plane
            .operator_lookup(&self.management.apps, &head(OTHER_AGENT))
    }
}

/// The names an unidentified application can go by, and whether they refuse a
/// pointer action on it.
const NAME_PAIRS: [(&str, Listed, bool); 7] = [
    ("Helper", Ok(Some("Alfonso")), true),
    ("Alfonso", Ok(Some("Helper")), true),
    ("Helper", Ok(Some("Alf\u{200b}onso")), true),
    ("Alf\u{200b}onso", Ok(Some("Helper")), true),
    // The listed name cannot be read, so nothing rules Alfonso out.
    ("Helper", Err(ListedNameUnreadable), true),
    ("Helper", Ok(Some("Helper")), false),
    ("Helper", Ok(Some("Alfonsoville")), false),
];

#[test]
fn a_frontmost_app_without_a_readable_process_is_checked_by_both_names() {
    for (running, listed, refused) in NAME_PAIRS {
        let names = Arc::new(TwoSources::new(running, listed));
        let refusal = rig_with(&names, None).lookup().frontmost_refusal();
        assert_eq!(refusal.is_some(), refused, "{running:?} {listed:?}");
        if let Some(reply) = refusal {
            assert_refused(&reply, "frontmost");
            // An unread name may belong to any app, so the remedy must not
            // claim that this one confirms the person's actions.
            assert_eq!(
                reply["remedy"].as_str().unwrap().contains("Retry"),
                listed.is_err(),
                "{reply}"
            );
        }
    }

    // An app missing from the running-application list still has its names read.
    let names = Arc::new(TwoSources::new("Helper", Ok(Some("Alfonso"))));
    let rig = rig_with(&names, None);
    rig.desk.state().running = Some(Vec::new());
    assert!(rig.lookup().frontmost_refusal().is_some());

    // Where no list of names exists, a missing one says nothing.
    let mut names = TwoSources::new("Helper", Ok(None));
    names.lists_names = false;
    let rig = rig_with(&Arc::new(names), None);
    assert!(rig.lookup().frontmost_refusal().is_none());
    assert!(rig.lookup().named_refusal(HELPER, true).is_none());
}

/// Windows gives no process for an app that no agent may use, leaves it out of the
/// list of running apps and has no second list of names.
#[test]
fn a_windows_operator_app_in_front_refuses_a_pointer_action() {
    // The shell is in front whenever the person clicks the desktop.
    assert!(operator_apps::operator_program("Alfonso.exe"));
    assert!(!operator_apps::operator_program("explorer.exe"));
    for operator_app in [true, false] {
        let mut names = TwoSources::new("Helper", Ok(None));
        names.lists_names = false;
        names.operator_app = operator_app;
        let rig = rig_with(&Arc::new(names), None);
        rig.desk.state().running = Some(Vec::new());
        let refusal = rig.lookup().frontmost_refusal();
        assert_eq!(refusal.is_some(), operator_app, "{refusal:?}");
        if let Some(reply) = refusal {
            assert_refused(&reply, "frontmost");
        }
    }
}

/// An app can keep its windows out of the list, as the desktop app does with
/// its review windows, so a missing window alone proves nothing about an app
/// that can't be identified. An identified one isn't stopped for having none.
#[test]
fn a_frontmost_app_with_no_listed_window_is_refused_only_without_an_identity() {
    for (listed, identity, refused) in [
        (Err(ListedNameUnreadable), HELPER, true),
        (Err(ListedNameUnreadable), "", true),
        (Ok(None), HELPER, false),
        (Ok(None), "", true),
    ] {
        // An app without a bundle identity is left out of the running list,
        // or its entry has a blank one.
        for listed_as_running in [true, false] {
            if !listed_as_running && !identity.is_empty() {
                continue;
            }
            let rig = rig_with(&Arc::new(TwoSources::new("Helper", listed)), None);
            {
                let mut desk = rig.desk.state();
                let running = desk.running.as_mut().unwrap();
                running[0].bundle_identity = identity.into();
                if !listed_as_running {
                    running.clear();
                }
            }
            let refusal = rig.lookup().frontmost_refusal();
            assert_eq!(
                refusal.is_some(),
                refused,
                "{listed:?} {identity:?} {listed_as_running}"
            );
        }
    }

    // With no window listed, the running name and the identity still decide.
    let rig = rig_with(&Arc::new(TwoSources::new("Alfonso", Ok(None))), None);
    assert!(rig.lookup().frontmost_refusal().is_some());
    let rig = rig_with(&Arc::new(TwoSources::new("Helper", Ok(None))), None);
    rig.desk.state().running.as_mut().unwrap()[0].bundle_identity = DAILY.into();
    assert!(rig.lookup().frontmost_refusal().is_some());

    // The app a pointer action names is refused for a missing window too.
    let rig = rig_with(&Arc::new(TwoSources::new("Helper", Ok(None))), None);
    assert!(rig.lookup().named_refusal(HELPER, true).is_some());
    assert!(rig.lookup().named_refusal(HELPER, false).is_none());
}

#[test]
fn a_named_app_without_a_readable_process_is_checked_by_both_names() {
    for (running, listed, refused) in NAME_PAIRS {
        for target in [HELPER, running] {
            let names = Arc::new(TwoSources::new(running, listed));
            let lookup = rig_with(&names, None).lookup();
            let refusal = lookup.named_refusal(target, true);
            assert_eq!(
                refusal.is_some(),
                refused,
                "{target:?}: {running:?} {listed:?}"
            );
            if let Some(reply) = refusal {
                assert_refused(&reply, target);
            }
            // An unread name stops only pointer actions: the others are
            // refused by the action itself, with the reason it could not read.
            assert_eq!(
                lookup.named_refusal(target, false).is_some(),
                refused && listed.is_ok(),
                "{target:?}: {running:?} {listed:?}"
            );
        }
    }
}

/// A known process whose program file or bundle identity can't be read is
/// checked by its names, so a pointer action needs all of them.
#[test]
fn a_known_process_with_an_unread_name_list_stops_only_pointer_actions() {
    for (executable, identity, listed, refused) in [
        (None, HELPER, Err(ListedNameUnreadable), true),
        (Some("Helper"), "", Err(ListedNameUnreadable), true),
        (Some("Helper"), HELPER, Err(ListedNameUnreadable), false),
        (None, HELPER, Ok(Some("Helper")), false),
        // The process is known here, so a missing window says nothing.
        (None, HELPER, Ok(None), false),
    ] {
        let case = format!("{executable:?} {identity:?} {listed:?}");
        let mut names = TwoSources::new("Helper", listed);
        names.identified = true;
        let lookup = rig_with(&Arc::new(names), executable).lookup();
        let mut grant = TwoSources::grant();
        grant.bundle_identity = identity.into();
        assert!(
            lookup.process_refusal(&grant, Vec::new(), false).is_none(),
            "{case}"
        );
        let mut refusals = vec![lookup.pointer_refusal(&grant, "the app under the pointer")];
        if !identity.is_empty() {
            refusals.push(lookup.frontmost_refusal());
            refusals.push(lookup.named_refusal(HELPER, true));
            assert!(lookup.named_refusal(HELPER, false).is_none(), "{case}");
        }
        for refusal in refusals {
            assert_eq!(refusal.is_some(), refused, "{case}");
            if let Some(reply) = refusal {
                assert_refused(&reply, &case);
                // It may be any app, so the remedy must not claim that this one
                // confirms the person's actions.
                assert!(
                    reply["remedy"].as_str().unwrap().contains("Retry"),
                    "{reply}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_takeover_click_is_refused_while_an_app_listed_as_alfonso_is_in_front() {
    use cerebellum_computer::app_state::image::ImageMapping;
    use cerebellum_computer::app_state::session::RegisteredImage;

    for listed in [Ok(Some("Alfonso")), Err(ListedNameUnreadable)] {
        let names = Arc::new(TwoSources::new("Helper", listed));
        let rig = rig_with(&names, None);
        let shown = support::grant();
        let image = rig
            .management
            .apps
            .app_state_sessions()
            .register_window_image(
                &support::identity().conversation_key,
                RegisteredImage {
                    bundle_identity: shown.bundle_identity,
                    pid: shown.pid,
                    process_generation: shown.process_generation_evidence,
                    width_px: 100,
                    height_px: 100,
                    mapping: ImageMapping::for_window(
                        (0.0, 0.0),
                        (100.0, 100.0),
                        (100, 100),
                        (100, 100),
                    )
                    .unwrap(),
                },
                1,
            );
        let reply = rig
            .serve_as(
                &head(OTHER_AGENT),
                "computer.takeover_click",
                json!({"image_id": image, "x": 10, "y": 10}),
            )
            .await;
        assert_refused(&reply, "takeover_click");
        // The named target is refused in the same way.
        let reply = rig
            .serve_as(
                &head(OTHER_AGENT),
                "computer.takeover_scroll",
                json!({"target": HELPER, "axis": "vertical", "amount_lines": 1}),
            )
            .await;
        assert_refused(&reply, "takeover_scroll");
    }
}

#[tokio::test]
async fn list_apps_leaves_out_an_unidentified_app_listed_as_alfonso() {
    for (listed, shown) in [
        (Ok(Some("Alfonso")), false),
        (Ok(Some("Alf\u{200b}onso")), false),
        (Ok(Some("Helper")), true),
        (Ok(None), true),
        (Err(ListedNameUnreadable), true),
    ] {
        let names = Arc::new(TwoSources::new("Helper", listed));
        let rig = rig_with(&names, None);
        let reply = rig
            .serve_as(&head(OTHER_AGENT), "computer.list_apps", json!({}))
            .await;
        assert_eq!(
            rig.listed(&reply).contains(&HELPER.to_string()),
            shown,
            "{listed:?}: {reply}"
        );
    }
}

/// The window list takes tens of milliseconds, so it is read for names only
/// when they decide.
#[tokio::test]
async fn an_app_with_a_readable_identity_gets_no_window_listing_for_its_name() {
    let mut names = TwoSources::new("Helper", Ok(Some("Alfonso")));
    names.identified = true;
    let names = Arc::new(names);
    let rig = rig_with(&names, Some("Helper"));
    let lookup = rig.lookup();
    assert!(lookup.frontmost_refusal().is_none());
    assert!(lookup.named_refusal(HELPER, true).is_none());
    let reply = rig
        .serve_as(&head(OTHER_AGENT), "computer.list_apps", json!({}))
        .await;
    assert_eq!(rig.listed(&reply), [HELPER]);
    assert_eq!(
        rig.management.apps.application_name(&TwoSources::grant()),
        "Helper"
    );
    assert_eq!(names.listings(), 0);
}

/// Every name an application can choose gives a card and replies one readable
/// line. An invisible running name counts as missing.
#[test]
fn an_application_name_is_shown_as_one_visible_line() {
    for (running, listed, shown) in [
        ("Notes", None, "Notes"),
        ("\u{200b}", Some("Listed"), "Listed"),
        ("\u{200b}", Some("\u{202e}"), HELPER),
        ("\u{200b}", None, HELPER),
        ("Notes\u{202e}", None, "Notes"),
        ("Notes\nDone.", None, "Notes Done."),
        ("\u{202b}الملاحظات\u{202c}", None, "الملاحظات"),
        ("\u{200f}פתקים", None, "פתקים"),
    ] {
        let names = Arc::new(TwoSources::new(running, Ok(listed)));
        let management = ManagementPlane::new(names.clone());
        let name = management.apps.application_name(&TwoSources::grant());
        assert_eq!(name, shown, "{running:?} {listed:?}");
        let reply = element_actions::point_in_another_window_reply(&name, "nothing was pressed");
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(!remedy.contains(char::is_control), "{remedy:?}");
        assert!(remedy.contains(&format!("window of {shown} than")));
    }
    let long: &'static str = Box::leak("Notes ".repeat(100).into_boxed_str());
    let management = ManagementPlane::new(Arc::new(TwoSources::new(long, Ok(Some("Listed")))));
    let name = management.apps.application_name(&TwoSources::grant());
    assert!(name.len() <= cerebellum_ability::label::MAX_APP_NAME_BYTES);
    assert!(name.starts_with("Notes Notes"));
    assert!(name.ends_with('…'), "{name}");

    // Nothing the application is known by can be seen.
    let hidden = Arc::new(TwoSources::new("\u{200b}", Ok(None)));
    let management = ManagementPlane::new(hidden);
    let mut grant = TwoSources::grant();
    grant.bundle_identity = "\u{2060}".into();
    assert_eq!(
        management.apps.application_name(&grant),
        "an app without a readable name"
    );
}

#[tokio::test]
async fn an_approval_card_shows_the_cleaned_name() {
    for (running, shown) in [
        ("\u{200b}", HELPER),
        ("Notes\u{202e}", "Notes"),
        ("Notes\nDone.", "Notes Done."),
    ] {
        let mut names = TwoSources::new(running, Ok(None));
        names.identified = true;
        let rig = rig_with(&Arc::new(names), Some("Helper"));
        let carrier = ScriptedCarrier::answering(&["deny"]);
        rig.serve(
            "computer.read_state",
            json!({"target": HELPER}),
            asking(head(OTHER_AGENT), &carrier),
        )
        .await;
        let questions = carrier.questions();
        assert_eq!(questions.len(), 1, "{running:?}");
        let card = &questions[0]["params"];
        assert_eq!(
            card["prompt"],
            format!("Allow access to {shown}?"),
            "{card}"
        );
        // The identity the approval binds stays as it was.
        assert_eq!(card["scope"]["app"], HELPER);
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_open_app_card_shows_the_cleaned_name() {
    for (installed, shown) in [
        ("\u{200b}", support::TARGET_BUNDLE_ID),
        ("Notes\u{202e}\nDone.", "Notes Done."),
    ] {
        let rig = rig();
        {
            let mut desk = rig.desk.state();
            desk.running = Some(Vec::new());
            desk.installed.complete = true;
            desk.installed.apps = vec![cerebellum_computer::app_state::source::InstalledApp {
                name: installed.into(),
                bundle_identity: support::TARGET_BUNDLE_ID.into(),
                path: "/Applications/Fixture.app".into(),
                version: None,
                build_version: None,
            }];
        }
        let carrier = ScriptedCarrier::answering(&["deny"]);
        let reply = rig
            .serve(
                "computer.open_app",
                json!({"target": support::TARGET_BUNDLE_ID}),
                asking(head(OTHER_AGENT), &carrier),
            )
            .await;
        let questions = carrier.questions();
        assert_eq!(questions.len(), 1, "{installed:?}: {reply}");
        assert_eq!(
            questions[0]["params"]["prompt"],
            format!("Allow access to {shown}?")
        );
    }
}
