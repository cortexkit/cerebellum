//! Work on the browser profiles that are already here, without creating a place
//! for them and without the recovery that a launch does first.

use super::Profiles;
use crate::profile::{ProfileRegistry, RegistryConfig, RegistryError, RootError};

impl Profiles {
    /// `None` when this computer never saved a browser profile, or this build
    /// has no agent browser.
    #[doc(hidden)]
    pub fn with_existing_profiles<T>(
        &self,
        work: impl FnOnce(&ProfileRegistry) -> Result<T, RegistryError>,
    ) -> Result<Option<T>, RegistryError> {
        if let Some(lifecycle) = &self.profile_lifecycle {
            return work(lifecycle.registry()).map(Some);
        }
        if self.isolated_storage
            || (cfg!(windows) && !crate::browser_config::browser_build_admits())
        {
            return Ok(None);
        }
        let Some(home) = cerebellum_core::platform_dirs::data_home() else {
            return Ok(None);
        };
        let root = cerebellum_core::format_floor::module_directory(&home).join("browser");
        match ProfileRegistry::open_with_config(root, RegistryConfig::default()) {
            Ok(registry) => work(&registry).map(Some),
            Err(RegistryError::Root(RootError::Io(error)))
                if error.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}
