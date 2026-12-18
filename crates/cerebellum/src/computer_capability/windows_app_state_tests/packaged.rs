//! Native checks of Windows packaged apps on GitHub's hosted runners.
//!
//! The runners' session user is an administrator. Administrators can read
//! the `WindowsApps` package folders, which a standard user's programs
//! cannot, so a Store app verified here (Calculator) is admin-only evidence:
//! a medium-integrity session may refuse it with `package_files_unreadable`.
//! Settings lives under `%SystemRoot%` and needs no such access.

use super::*;
use cerebellum_computer::platform::windows::identity::{
    identity_inventory, live_identity, IDENTITY_BOUND,
};
use std::time::Instant;

const PACKAGED_REMEDY: &str = "Browser and Computer Use can't open packaged Windows apps such as Calculator. Ask the person to open it, then try again.";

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

/// Open the app the way the person would, then wait until its process
/// passes the package check. Returns the verified process's grant.
fn opened_by_the_person(app: &Packaged) -> ProcessGrant {
    let pid = cerebellum_windows::activate_application(app.aumid)
        .unwrap_or_else(|error| panic!("activate {}: {error}", app.name));
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        match live_identity(pid, Instant::now() + IDENTITY_BOUND) {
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
                return identity.grant(pid);
            }
            Err(error) if Instant::now() < until => {
                println!("{}: not verified yet: {error:?}", app.name);
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(error) => panic!("{} never passed the package check: {error:?}", app.name),
        }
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

async fn read_and_press(app: &Packaged) {
    let grant = opened_by_the_person(app);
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
#[ignore = "hosted Windows runner: run before Calculator or Settings is opened"]
async fn native_open_app_on_a_closed_packaged_app_gets_the_packaged_refusal() {
    let app = if registered(&CALCULATOR) {
        &CALCULATOR
    } else {
        println!("Calculator is not registered on this runner; using Settings");
        &SETTINGS
    };
    let planes = rig(&context(), Arc::new(LiveResolver), None);
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let (reply, questions) =
            wire_with_questions(&planes, "open_app", json!({"target":app.name})).await;
        assert_eq!(questions, 0, "{reply}");
        if reply["installed_list"] == "complete" {
            assert_eq!(reply["outcome"], "no_installed_app_named", "{reply}");
            assert_eq!(reply["remedy"], PACKAGED_REMEDY, "{reply}");
            return;
        }
        assert!(
            Instant::now() < until,
            "the installed list never completed: {reply}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test]
#[ignore = "hosted Windows runner: opens Settings, a System package under %SystemRoot%"]
async fn native_settings_is_verified_read_and_pressed() {
    read_and_press(&SETTINGS).await;
}

#[tokio::test]
#[ignore = "hosted Windows runner: admin-only evidence for a WindowsApps Store package"]
async fn native_admin_only_calculator_in_windows_apps_is_verified_read_and_pressed() {
    if !registered(&CALCULATOR) {
        println!("Calculator is not registered on this runner; nothing to check");
        return;
    }
    println!(
        "admin-only evidence: elevated={:?}",
        WindowsElevation::read_current_process()
    );
    read_and_press(&CALCULATOR).await;
}
