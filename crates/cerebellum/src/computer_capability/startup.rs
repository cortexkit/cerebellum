//! Startup permission readings, shared by advertisement and desktop admission.

#[cfg(target_os = "macos")]
use std::collections::BTreeSet;

use cerebellum_computer as computer;
#[cfg(target_os = "macos")]
use computer::platform::StartupProbeInput;
use computer::platform::{
    CapabilityAdvertisementContext as ComputerCapabilityAdvertisementContext,
    PermissionLivenessReport, PermissionProbeResult, StartupCapabilityProbe,
};

use crate::runtime::release::compiled_release_inputs;

/// What this system reports about the permissions the computer plane needs, and
/// which process it attributes them to.
///
/// Empty where there is nothing to ask. An empty reading resolves every service
/// to unknown rather than to denied, which is the honest answer: a host that
/// cannot be asked has not refused.
/// The probe thread panicked before reporting. Distinct from an empty reading
/// because the two mean different things to whoever reads the manifest: an
/// empty reading describes grants nobody could see, a panic describes a fault
/// in this module. Substituting an empty reading here would send an operator
/// to System Settings to fix a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PermissionProbePanicked;

#[cfg(target_os = "macos")]
fn computer_permission_readings(
) -> Result<(Vec<PermissionProbeResult>, Option<String>), PermissionProbePanicked> {
    // A reading taken on the event-loop main thread is discarded as unreliable,
    // so startup probes run on a spawned thread, joined before building the
    // manifest. Tests run off-main even with --test-threads=1, so no test catches
    // removing the spawned thread: its caller would already be off-main in tests.
    std::thread::spawn(|| {
        (
            computer::platform::native::probe_permissions(),
            computer::platform::native::responsible_process(),
        )
    })
    .join()
    .map_err(|_| PermissionProbePanicked)
}

#[cfg(not(target_os = "macos"))]
fn computer_permission_readings(
) -> Result<(Vec<PermissionProbeResult>, Option<String>), PermissionProbePanicked> {
    Ok((Vec::new(), None))
}

/// The computer-plane context for the HELLO message the module sends the daemon.
///
/// Public so that a test can check the manifest this module really sends,
/// rather than one assembled to look like it.
///
/// Startup permission readings serve diagnostics and call-time admission, not
/// advertisement. On Linux the startup report is empty; call admission reads
/// the desktop session instead. Neither check requests a grant.
pub fn default_computer_context() -> ComputerCapabilityAdvertisementContext {
    default_computer_startup().0.clone()
}

pub(super) fn default_computer_startup(
) -> &'static (ComputerCapabilityAdvertisementContext, Option<String>) {
    static STARTUP: std::sync::OnceLock<(ComputerCapabilityAdvertisementContext, Option<String>)> =
        std::sync::OnceLock::new();
    STARTUP.get_or_init(probe_computer_context)
}

fn probe_computer_context() -> (ComputerCapabilityAdvertisementContext, Option<String>) {
    let inputs = compiled_release_inputs();
    let readings = computer_permission_readings();
    let probe_panicked = readings.is_err();
    // A panicked probe contributes no readings; the report below is then
    // replaced wholesale so every service names the crash rather than an
    // absent grant.
    let (permission_results, responsible_process) = readings.unwrap_or((Vec::new(), None));
    #[cfg(target_os = "macos")]
    let mut startup = StartupCapabilityProbe::run(&StartupProbeInput {
        os_major: computer::platform::MACOS_MAJOR_VERSION,
        private_envelope_revision: None,
        resolved_private_symbols: BTreeSet::new(),
        permission_results,
        responsible_process: responsible_process.clone(),
    });
    #[cfg(not(target_os = "macos"))]
    let mut startup = StartupCapabilityProbe {
        permissions: PermissionLivenessReport::from_results(permission_results),
        ..Default::default()
    };
    #[cfg(target_os = "windows")]
    {
        startup.windows_elevation = computer::platform::WindowsElevation::read_current_process();
        startup.permissions = computer::platform::windows::picture::startup_permissions(
            &inputs,
            startup.windows_elevation,
        );
    }
    if probe_panicked {
        startup.permissions = PermissionLivenessReport::probe_failed();
    }
    (
        ComputerCapabilityAdvertisementContext {
            inputs,
            permissions: startup.permissions.clone(),
            startup,
        },
        responsible_process,
    )
}
