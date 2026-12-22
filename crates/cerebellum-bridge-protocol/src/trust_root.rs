//! The one key that this program trusts without looking it up. It signs the list
//! of all other keys.

use cortexkit_trust::TrustRoot;
use std::io;
use std::path::PathBuf;

#[cfg(feature = "bridge-test-identities")]
mod release_guard;

/// CortexKit's root key. It doesn't exist yet, so no key list can be checked,
/// and every peer is refused with `local_state_unusable`.
pub fn production_root() -> Option<TrustRoot> {
    None
}

/// The root whose key list decides about bridge peers in this build.
#[cfg(not(feature = "bridge-test-identities"))]
pub(crate) fn bridge_root() -> Option<TrustRoot> {
    production_root()
}

/// Test builds trust only the test root.
#[cfg(feature = "bridge-test-identities")]
pub(crate) fn bridge_root() -> Option<TrustRoot> {
    Some(crate::test_identities::root())
}

/// The CortexKit data folder. It holds the key list, which other CortexKit
/// programs keep up to date.
#[cfg(not(feature = "bridge-test-identities"))]
pub fn key_list_data_dir() -> io::Result<PathBuf> {
    cortexkit_paths::cortexkit_data_dir().map_err(io::Error::other)
}

/// Test builds never fall back to the person's CortexKit data folder.
#[cfg(feature = "bridge-test-identities")]
pub fn key_list_data_dir() -> io::Result<PathBuf> {
    crate::test_identities::data_dir()
}
