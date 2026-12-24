//! Windows launch admission combines shortcut, image and window readings
//! to select a classic executable and verify the window it opens.
//! The job check accepts any job; the supervisor's job forbids breakaway.

mod daemon;
mod inventory;
mod reap;
mod windows;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use inventory::{installed_for_open_app_test, installed_launch_fixture};

#[cfg(all(feature = "desk-probe", not(debug_assertions)))]
compile_error!("desk-probe is forbidden in Windows release builds");
#[cfg(all(feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub mod desk_probe;

pub use inventory::InstalledWindowsEntry;
pub(super) use inventory::LaunchInventory;
pub use reap::pending_reap_count;
pub(super) use windows::{observe_running, open, Launch};

use super::identity::{signed_script_host, Principal, IDENTITY_BOUND, SYSTEM_SCRIPT_HOSTS};
use crate::app_state::source::{AppStateReadError, BundleSignature, InstalledApp};
use cerebellum_windows::{identity::ordinal_eq_ignore_case, system_windows_directory};
use std::path::{Component, Path, Prefix};
use std::time::Instant;

// Agents have their own shell tools; these hosts can run arbitrary content passed
// as arguments. Check the held image's final path, not the name of its shortcut,
// and who signed the program under which original name: a hard link or a copy can
// have any path. They are left out of the launch list, refused as a launch, and
// refused as the target of any read or action while already running.
pub fn script_host(image: &Path, principal: &Principal) -> bool {
    script_host_path(image) || signed_script_host(principal)
}

/// The part of [`script_host`] that is known before the program was read.
fn script_host_path(image: &Path) -> bool {
    let Some(name) = image.file_name() else {
        return false;
    };
    // PowerShell 7 can be installed anywhere, including as a portable copy.
    if name.eq_ignore_ascii_case("pwsh.exe") {
        return true;
    }
    if !SYSTEM_SCRIPT_HOSTS
        .iter()
        .any(|host| name.eq_ignore_ascii_case(host))
    {
        return false;
    }
    let Ok(windows) = system_windows_directory() else {
        // Without the system directory we cannot rule out a system script host.
        return true;
    };
    under_system_directory(image, &windows)
}

fn under_system_directory(image: &Path, windows: &Path) -> bool {
    let mut image = image.components();
    let mut windows = windows.components();
    let (Some(Component::Prefix(image_prefix)), Some(Component::Prefix(windows_prefix))) =
        (image.next(), windows.next())
    else {
        return false;
    };
    // The held file reports a verbatim DOS path, while the Windows directory
    // locator reports an ordinary DOS path. Compare their drives and components.
    let dos_drive = |prefix| match prefix {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => Some(drive.to_ascii_uppercase()),
        _ => None,
    };
    let drive = dos_drive(image_prefix.kind());
    drive.is_some()
        && drive == dos_drive(windows_prefix.kind())
        && windows.all(|expected| {
            image.next().is_some_and(|actual| {
                ordinal_eq_ignore_case(expected.as_os_str(), actual.as_os_str())
            })
        })
        && matches!(image.next(), Some(Component::Normal(dir))
            if dir.eq_ignore_ascii_case("System32") || dir.eq_ignore_ascii_case("SysWOW64"))
}

impl LaunchInventory {
    pub(super) fn signature(
        &self,
        app: &InstalledApp,
    ) -> Result<BundleSignature, AppStateReadError> {
        let fresh = self
            .fresh(app.clone(), Instant::now() + IDENTITY_BOUND)
            .ok_or(AppStateReadError::Unreadable)?;
        let signed = matches!(fresh.principal, Principal::Signed { .. });
        Ok(BundleSignature {
            signed,
            ad_hoc: false,
            team_id: None,
            designated_requirement: signed.then(|| fresh.principal.to_string()),
            apple_anchored: false,
            publisher: fresh.principal.signer_name(),
        })
    }
}

pub fn foreground_window() -> Option<u32> {
    cerebellum_windows::foreground_window_number()
}
