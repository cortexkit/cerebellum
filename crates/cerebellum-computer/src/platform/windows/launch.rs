//! Windows launch admission combines shortcut, image and window readings
//! to select a classic executable and verify the window it opens.
//! The job check accepts any job; the supervisor's job forbids breakaway.

mod inventory;
mod reap;
mod windows;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use inventory::installed_for_open_app_test;

#[cfg(all(feature = "desk-probe", not(debug_assertions)))]
compile_error!("desk-probe is forbidden in Windows release builds");
#[cfg(all(feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub mod desk_probe;

pub use inventory::InstalledWindowsEntry;
pub(super) use inventory::LaunchInventory;
pub use reap::pending_reap_count;
pub(super) use windows::{observe_running, open};

use super::identity::{Principal, IDENTITY_BOUND};
use crate::app_state::source::{AppStateReadError, BundleSignature, InstalledApp};
use std::time::Instant;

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
        })
    }
}

pub fn foreground_window() -> Option<u32> {
    cerebellum_windows::foreground_window_number()
}
