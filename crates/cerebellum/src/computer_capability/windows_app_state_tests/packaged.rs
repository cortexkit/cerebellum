//! Native check of Windows packaged apps on GitHub's hosted runners.
//!
//! The hosted runners run as an administrator with UAC turned off. Every
//! process there, this test binary included, gets an elevated,
//! high-integrity token, and Windows keeps no limited token to start a
//! medium-integrity process from. Browser and Computer Use refuses to work
//! elevated, so on these runners the only packaged-app behaviour that can be
//! checked is that refusal: the desktop rows are withheld for this token,
//! and the package check never verifies Settings, because the console-logon
//! check its file-writability reading rests on refuses an elevated process.
//!
//! The medium-integrity checks (open_app on a closed packaged app, Settings
//! verified, read and pressed, Calculator verified or refused as unreadable)
//! run in the `--packaged-apps` phase of the Windows desk check
//! (`examples/windows_desk_check`), on a VM desktop with UAC turned on.

use super::*;
use cerebellum_computer::platform::windows::identity::{
    live_identity, IdentityError, IDENTITY_BOUND,
};
use std::time::Instant;

mod trace;
use trace::StepTrace;

const SETTINGS_AUMID: &str =
    "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";

/// Fail unless this process runs elevated, and print the token readings
/// either way. A medium-integrity process belongs in the desk phase.
fn require_elevated() {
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
        WindowsElevation::ElevatedOrAboveMedium,
        "this check is for an elevated runner; at medium integrity run the desk check's \
         --packaged-apps phase instead"
    );
}

#[tokio::test]
#[ignore = "hosted Windows runner, elevated: opens Settings, a System package under %SystemRoot%"]
async fn native_an_elevated_process_is_refused_and_never_verifies_settings() {
    require_elevated();
    let context = crate::windows_desktop::with_current_integrity(exact_inputs());
    assert_eq!(
        crate::windows_desktop::blocked(&context, "computer.read_state"),
        Some("cerebellum is running elevated")
    );

    let pid = cerebellum_windows::activate_application(SETTINGS_AUMID)
        .unwrap_or_else(|error| panic!("activate Settings: {error}"));
    // Settings can take a moment to start; until then the reading may stop
    // at an earlier step. It must never verify, and it must settle on the
    // refusal an elevated process gets.
    let until = Instant::now() + Duration::from_secs(45);
    let trace = StepTrace::new();
    loop {
        let result = trace.observe("package_check", || {
            live_identity(pid, Instant::now() + IDENTITY_BOUND)
        });
        match result {
            Ok(identity) => {
                trace.print("Settings verified in an elevated process");
                panic!(
                    "an elevated process verified Settings as {}",
                    identity.principal
                );
            }
            Err(IdentityError::ReadingUnavailable) => {
                trace.print("Settings refused: ReadingUnavailable");
                return;
            }
            Err(error) if Instant::now() >= until => {
                trace.print("Settings: last attempt");
                panic!("the package check never settled on ReadingUnavailable: {error:?}");
            }
            Err(error) => println!("Settings: not settled yet: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
