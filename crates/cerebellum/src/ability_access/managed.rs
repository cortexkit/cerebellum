//! Ability and email permission state used by management operations.

use std::sync::{Arc, OnceLock};

use crate::ability_grants::card_text::FleetIdentity;

pub struct Abilities {
    pub(crate) abilities: crate::ability::AbilityPlane,
    pub(crate) ability_grants: Option<Arc<crate::ability_grants::AbilityGrants>>,
    pub(crate) email_rules: crate::email_rules::Store,
    pub(crate) email_computer: OnceLock<crate::email_rules::ComputerReader>,
    #[cfg(any(test, app_commands_test_support))]
    pub(crate) email_fixture: crate::email_rules::ComputerFixture,
    #[cfg(feature = "test-support")]
    pub(crate) ability_package_folder: Option<std::path::PathBuf>,
    pub(crate) ability_fleet_identity: OnceLock<Arc<FleetIdentity>>,
    #[cfg(any(test, app_commands_test_support))]
    pub(crate) ability_access_fixture: crate::management_dispatch::ability_access::Fixtures,
}

impl Abilities {
    /// Publish the daemon-backed identity source after the plane is shared.
    pub(crate) fn set_ability_fleet_identity(&self, identity: FleetIdentity) {
        let _ = self.ability_fleet_identity.set(Arc::new(identity));
    }

    pub(crate) fn ability_fleet_identity(&self) -> Option<&Arc<FleetIdentity>> {
        self.ability_fleet_identity.get()
    }
}
