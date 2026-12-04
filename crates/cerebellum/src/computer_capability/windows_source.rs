//! Native Windows sources for the rows admitted by production assembly.

use super::{operator_apps, windows_identity, ComputerPlane};
use cerebellum_computer::platform::windows::app_state::WindowsAppStateSource;
use cerebellum_core::journal::{JournalStorage, Redactor, SeverityTaxonomy};
use std::sync::Arc;

impl<B, R: Redactor, T: SeverityTaxonomy, S: JournalStorage, D> ComputerPlane<B, R, T, S, D> {
    pub(crate) fn configure_windows_desktop(
        &mut self,
        permissions: cerebellum_computer::platform::PermissionLivenessReport,
        launch_admitted: bool,
    ) {
        let mut source = WindowsAppStateSource::new(windows_identity::blocked);
        if launch_admitted {
            if let Ok(inventory_source) = source.clone().with_launch_inventory(|name| {
                operator_apps::identity_blocked(name)
                    || operator_apps::title_names_operator_app(name)
            }) {
                source = inventory_source;
            }
        }
        self.app_state_source = Arc::new(source);
        self.permissions = permissions;
    }
}
