//! Join a test installation to the same notification queue as the service.

use crate::for_tests::abilities::catalog::calls;
mod grant_effects;
#[cfg(all(ability_package_host_reviewed, not(feature = "test-support")))]
mod lifecycle;
#[cfg(ability_package_host_reviewed)]
mod packed_install;
mod saved_permissions;

#[cfg(ability_package_host_reviewed)]
pub(crate) use packed_install::install_and_grant;

pub(crate) use crate::for_tests::abilities::catalog::{
    installed_consumer as consumer, installed_planes as planes, Home, Loaded,
};
