//! Native checks of Windows packaged apps on GitHub's hosted runners.
//!
//! These run as the person runs Browser and Computer Use: at medium
//! integrity, not elevated. The runner's user is an administrator, so the
//! hosted job starts the test binary with the limited token of the runner's
//! desktop logon. An elevated process never passes the console-logon check
//! that the package check's file-writability reading rests on, so each check
//! first proves its own token is medium and fails plainly when it is not.
//!
//! Settings lives under `%SystemRoot%` and is expected to verify. Calculator
//! lives in `WindowsApps`, which a standard user's programs may not be
//! allowed to read; there the expected outcome is either a verified package
//! or the `package_files_unreadable` refusal, and the trace names the read
//! Windows denied.

use super::*;
use cerebellum_computer::platform::windows::identity::packaged::PackageRefusal;
use cerebellum_computer::platform::windows::identity::{
    identity_inventory, live_identity, IdentityError, IDENTITY_BOUND,
};
use std::time::Instant;

mod trace;
use trace::StepTrace;

const PACKAGED_REMEDY: &str = "Browser and Computer Use can't open packaged Windows apps such as Calculator. Ask the person to open it, then try again.";

/// Fail unless this process runs at medium integrity without elevation, and
/// print the token readings either way.
fn require_medium_integrity() {
    let elevation = WindowsElevation::read_current_process();
    let facts = cerebellum_windows::current_process_token_facts();
    let elevation_type = cerebellum_windows::current_process_token_elevation_type();
    println!(
        "token: elevation={elevation:?} elevation_type={elevation_type:?} elevated={:?} integrity_rid={:?}",
        facts.map(|facts| facts.elevated),
        facts.map(|facts| format!("{:#x}", facts.integrity_rid)),
    );
    assert_eq!(
        elevation,
        WindowsElevation::Medium,
        "this runner did not give the test a medium-integrity, non-elevated token \
         (elevation_type={elevation_type:?}), so the packaged-app checks can't run here"
    );
}

struct Packaged {
    name: &'static str,
    family: &'static str,
    aumid: &'static str,
    /// A control that is safe to press, by its accessible name.
    press: &'static [&'static str],
}

const CALCULATOR: Packaged = Packaged {
    name: "Calculator",
    family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe",
    aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
    press: &["One"],
};

const SETTINGS: Packaged = Packaged {
    name: "Settings",
    family: "windows.immersivecontrolpanel_cw5n1h2txyewy",
    aumid: "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
    press: &["System", "Home"],
};

fn registered(app: &Packaged) -> bool {
    cerebellum_windows::registered_packages()
        .expect("read the packages registered to the runner's user")
        .into_iter()
        .flatten()
        .any(|package| package.family.eq_ignore_ascii_case(app.family))
}

struct LiveResolver;
impl crate::management::TargetResolver for LiveResolver {
    fn resolve(&self, target: &str) -> TargetResolution {
        self.resolve_with_policy(target)
            .unwrap_or(TargetResolution::Unreadable(
                cerebellum_computer::platform::UnreadableReason::RunningAppListUnavailable,
            ))
    }

    fn resolve_with_policy(&self, target: &str) -> Result<TargetResolution, Value> {
        windows_identity::resolve_target(target)
    }

    fn resolves_windows_names(&self) -> bool {
        true
    }

    fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        windows_identity::grant_for_pid(pid)
    }

    fn app_code(&self, grant: &ProcessGrant) -> Arc<dyn crate::computer_grants::AppCode> {
        Arc::new(windows_identity::RunningCode(grant.clone()))
    }
}

fn context() -> CapabilityAdvertisementContext {
    let mut context = exact_inputs();
    context.inputs.windows_element_addressed_review_revision = Some("addressed-fixture".into());
    context.inputs.windows_app_launch_review_revision = Some("launch-fixture".into());
    context.inputs.windows_actuation_review_revision = Some("wait-fixture".into());
    context
}

/// What the package check concluded about the opened app.
enum Checked {
    Verified(ProcessGrant),
    /// Windows denied a read of the package's files.
    FilesUnreadable,
}

/// Open the app the way the person would, then wait until the package check
/// settles on its process. With `unreadable_allowed`, the files-unreadable
/// refusal of this app's own package also ends the wait. Any other error is
/// retried until the time runs out; the trace of the first failed attempt
/// and of the last one is printed.
fn opened_by_the_person(app: &Packaged, unreadable_allowed: bool) -> Checked {
    let pid = cerebellum_windows::activate_application(app.aumid)
        .unwrap_or_else(|error| panic!("activate {}: {error}", app.name));
    let until = Instant::now() + Duration::from_secs(45);
    let mut first_failure = true;
    let mut last_error = String::new();
    loop {
        let trace = StepTrace::new();
        let result = trace.observe("package_check", || {
            live_identity(pid, Instant::now() + IDENTITY_BOUND)
        });
        let error = match result {
            Ok(identity) => {
                let package = identity
                    .package
                    .clone()
                    .unwrap_or_else(|| panic!("{} was read as a classic program", app.name));
                println!(
                    "{}: principal={} signature_kind={} publisher={:?}",
                    app.name, identity.principal, package.signature_kind, package.publisher
                );
                assert!(
                    identity
                        .principal
                        .to_string()
                        .starts_with(&format!("win-package:{}!", app.family)),
                    "{}",
                    identity.principal
                );
                assert!(
                    matches!(package.signature_kind, 3 | 4),
                    "only Store or System packages verify"
                );
                assert!(!package.publisher.is_empty());
                return Checked::Verified(identity.grant(pid));
            }
            Err(IdentityError::Package {
                refusal: PackageRefusal::FilesUnreadable,
                claimed: Some(claimed),
            }) if unreadable_allowed
                && claimed.to_string() == format!("win-package:{}", app.aumid) =>
            {
                trace.print(&format!("{} refused: package_files_unreadable", app.name));
                return Checked::FilesUnreadable;
            }
            Err(error) => format!("{error:?}"),
        };
        if first_failure {
            trace.print(&format!("{}: first failed attempt: {error}", app.name));
            first_failure = false;
        } else if Instant::now() >= until {
            trace.print(&format!("{}: last attempt: {error}", app.name));
            panic!("{} never passed the package check: {error}", app.name);
        }
        if error != last_error {
            println!("{}: not verified yet: {error}", app.name);
            last_error = error;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The verified process has an attributed window: for these UWP apps that
/// is the ApplicationFrameHost frame around their CoreWindow.
fn attributed_window_count(pid: u32) -> usize {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let inventory = identity_inventory(Instant::now() + IDENTITY_BOUND);
        if let Ok(inventory) = &inventory {
            if let Some(app) = inventory.apps.iter().find(|app| app.pid == pid) {
                return app.window_count;
            }
        }
        assert!(
            Instant::now() < until,
            "no window was attributed to {pid}: {inventory:?}"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn element_ids(reply: &Value, name: &str) -> Vec<String> {
    assert_eq!(reply["outcome"], "completed", "{reply}");
    reply["state_text"]
        .as_str()
        .unwrap()
        .lines()
        .filter(|line| {
            line.split(|ch: char| ch == '"' || ch.is_whitespace())
                .any(|word| word == name)
        })
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}

async fn read_and_press(app: &Packaged, grant: ProcessGrant) {
    assert!(attributed_window_count(grant.pid) > 0);
    let principal = grant.bundle_identity.clone();
    let planes = rig(&context(), Arc::new(LiveResolver), None);

    let read = wire(&planes, "read_state", json!({"target":principal})).await;
    assert_eq!(read["outcome"], "completed", "{read}");
    let waited = wire(
        &planes,
        "wait",
        json!({"app":principal, "predicate":"element_present Name=".to_owned() + app.press[0], "timeout_ms":4000}),
    )
    .await;
    println!("{}: wait outcome {}", app.name, waited["outcome"]);
    let ids = app
        .press
        .iter()
        .map(|name| element_ids(&read, name))
        .find(|ids| !ids.is_empty())
        .unwrap_or_else(|| panic!("{} shows none of {:?}", app.name, app.press));
    let press = wire(&planes, "press_element", json!({"element_id":ids[0]})).await;
    assert_eq!(press["outcome"], "completed", "{press}");
}

#[tokio::test]
#[ignore = "hosted Windows runner at medium integrity: run before Calculator or Settings is opened"]
async fn native_open_app_on_a_closed_packaged_app_gets_the_packaged_refusal() {
    require_medium_integrity();
    let app = if registered(&CALCULATOR) {
        &CALCULATOR
    } else {
        println!("Calculator is not registered on this runner; using Settings");
        &SETTINGS
    };
    let planes = rig(&context(), Arc::new(LiveResolver), None);
    // The installed list is complete only once every Start-menu program has
    // been verified in the background, which takes a while on a runner with
    // many programs installed. One trace covers every attempt, because the
    // background verification records into the attempt that scheduled it.
    let trace = StepTrace::new();
    let until = Instant::now() + Duration::from_secs(90);
    loop {
        let (reply, questions) = trace
            .scope(
                "open_app",
                wire_with_questions(&planes, "open_app", json!({"target":app.name})),
            )
            .await;
        assert_eq!(questions, 0, "{reply}");
        if reply["installed_list"] == "complete" {
            assert_eq!(reply["outcome"], "no_installed_app_named", "{reply}");
            assert_eq!(reply["remedy"], PACKAGED_REMEDY, "{reply}");
            return;
        }
        if Instant::now() >= until {
            trace.print("open_app: the installed list never completed");
            panic!("the installed list never completed: {reply}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test]
#[ignore = "hosted Windows runner at medium integrity: opens Settings, a System package under %SystemRoot%"]
async fn native_settings_is_verified_read_and_pressed() {
    require_medium_integrity();
    match opened_by_the_person(&SETTINGS, false) {
        Checked::Verified(grant) => read_and_press(&SETTINGS, grant).await,
        Checked::FilesUnreadable => unreachable!("the refusal was not allowed"),
    }
}

#[tokio::test]
#[ignore = "hosted Windows runner at medium integrity: opens Calculator, a Store package in WindowsApps"]
async fn native_calculator_in_windows_apps_is_verified_or_refused_as_unreadable() {
    require_medium_integrity();
    if !registered(&CALCULATOR) {
        println!("Calculator is not registered on this runner; nothing to check");
        return;
    }
    match opened_by_the_person(&CALCULATOR, true) {
        Checked::Verified(grant) => read_and_press(&CALCULATOR, grant).await,
        Checked::FilesUnreadable => {
            // The agent gets the same refusal, with its reason, and nothing
            // is read.
            let planes = rig(&context(), Arc::new(LiveResolver), None);
            let principal = format!("win-package:{}", CALCULATOR.aumid);
            let read = wire(&planes, "read_state", json!({"target":principal})).await;
            assert_eq!(read["outcome"], "consent_unavailable", "{read}");
            assert_eq!(
                read["detail"]["reason"],
                PackageRefusal::FilesUnreadable.reason(),
                "{read}"
            );
        }
    }
}
