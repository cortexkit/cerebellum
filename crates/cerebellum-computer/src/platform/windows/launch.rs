//! Windows launch admission combines shortcut, image and window readings
//! to select a classic executable and verify the window it opens.

mod inventory;
mod windows;

pub(super) use inventory::LaunchInventory;
pub use inventory::{InstalledWindowsEntry, UncertainWindowsEntry};
pub use windows::unconfirmed_suspended_exits;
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
