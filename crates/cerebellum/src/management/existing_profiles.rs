//! Open the browser profiles that are already here, without creating any place
//! for them.

use std::sync::Arc;

use super::ManagementPlane;
use crate::profile::ProfileLifecycle;

impl ManagementPlane {
    /// `None` when this computer never saved a browser profile, or this build
    /// has no agent browser.
    pub(crate) fn existing_profiles(&self) -> Result<Option<Arc<ProfileLifecycle>>, &'static str> {
        if self.profile_lifecycle.is_some() {
            return self.profile_lifecycle_for_lookup().map(Some);
        }
        if self.isolated_storage {
            return Ok(None);
        }
        #[cfg(unix)]
        {
            let Some(home) = cerebellum_core::platform_dirs::data_home() else {
                return Ok(None);
            };
            let root = cerebellum_core::format_floor::module_directory(&home).join("browser");
            match std::fs::symlink_metadata(root) {
                Ok(_) => self.profile_lifecycle_for_lookup().map(Some),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err("profile_registry_unavailable"),
            }
        }
        #[cfg(windows)]
        {
            use crate::{
                profile::{RegistryError, RootError},
                windows_launch::data_root::{self, DataRootError},
            };
            match data_root::open_for_rebind() {
                Ok(lifecycle) => Ok(lifecycle.map(Arc::new)),
                Err(DataRootError::MissingDataHome) => Ok(None),
                Err(DataRootError::Registry(RegistryError::Root(RootError::Io(error))))
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    Ok(None)
                }
                Err(DataRootError::Registry(_)) => Err("profile_registry_unavailable"),
            }
        }
    }
}
