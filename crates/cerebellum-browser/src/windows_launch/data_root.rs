//! Windows browser state starts at a held, checked local data root.

use crate::profile::{HeldManagedRoot, ProfileLifecycle, RegistryConfig, RegistryError};
use std::path::Path;

#[cfg(windows_agent_browser_reviewed)]
#[doc(hidden)]
pub fn launch_journal_dir(home: &Path) -> std::path::PathBuf {
    home.join("cortexkit").join("cerebellum").join("journal")
}

#[derive(Debug)]
pub enum DataRootError {
    MissingDataHome,
    Registry(RegistryError),
}

impl From<RegistryError> for DataRootError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

/// Use the Unix service's data-home lookup order and relative backup layout.
/// When Windows browser support is disabled, do not resolve or open either path.
pub fn open_production() -> Result<Option<ProfileLifecycle>, DataRootError> {
    if !crate::browser_config::browser_build_admits() {
        return Ok(None);
    }
    let home = cerebellum_core::platform_dirs::data_home().ok_or(DataRootError::MissingDataHome)?;
    open_browser_root(&home).map(Some)
}

/// A rebind checks an existing restore; it must never create a new browser root.
pub(crate) fn open_for_rebind() -> Result<Option<ProfileLifecycle>, DataRootError> {
    if !crate::browser_config::browser_build_admits() {
        return Ok(None);
    }
    let home = cerebellum_core::platform_dirs::data_home().ok_or(DataRootError::MissingDataHome)?;
    let root = home.join("cortexkit").join("cerebellum").join("browser");
    let held = HeldManagedRoot::open_windows(&root, false).map_err(RegistryError::from)?;
    open_profile_root(held).map(Some)
}

/// Use an explicit existing data home; a missing one never falls back to production.
pub fn open_at_data_home(home: &Path) -> Result<Option<ProfileLifecycle>, DataRootError> {
    if !crate::browser_config::browser_build_admits() {
        return Ok(None);
    }
    open_checked_data_home(home).map(Some)
}

/// A build with `windows_agent_browser_reviewed` recovers old sessions even
/// if launch admission is disabled.
#[cfg(windows_agent_browser_reviewed)]
pub(crate) fn open_for_startup_recovery(home: &Path) -> Result<ProfileLifecycle, DataRootError> {
    open_checked_data_home(home)
}

fn open_checked_data_home(home: &Path) -> Result<ProfileLifecycle, DataRootError> {
    let held = HeldManagedRoot::open_windows(home, false).map_err(RegistryError::from)?;
    open_browser_root(held.canonical_path())
}

fn open_browser_root(home: &Path) -> Result<ProfileLifecycle, DataRootError> {
    let root = home.join("cortexkit").join("cerebellum").join("browser");
    let root = HeldManagedRoot::open_windows(&root, true).map_err(RegistryError::from)?;
    open_profile_root(root)
}

pub(crate) fn open_profile_root(root: HeldManagedRoot) -> Result<ProfileLifecycle, DataRootError> {
    ProfileLifecycle::from_windows_root(
        root,
        RegistryConfig {
            uuid_protocol_compatible: true,
            grant_verifier_available: true,
            grant_accepted: true,
            sealing_available: true,
            ..RegistryConfig::default()
        },
    )
    .map_err(DataRootError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows_agent_browser_reviewed))]
    #[test]
    fn windows_unbound_profile_opener_never_touches_the_data_home() {
        let home = std::env::temp_dir().join(format!("ck-no-profile-open-{}", std::process::id()));
        assert!(!home.exists());
        assert!(open_at_data_home(&home).unwrap().is_none());
        assert!(!home.exists());
    }

    #[cfg(windows_agent_browser_reviewed)]
    #[test]
    fn windows_profile_opener_creates_only_below_the_checked_data_home() {
        use std::fs;
        use std::os::windows::fs::symlink_dir;

        let home = std::env::temp_dir().join(format!("ck-profile-home-{}", std::process::id()));
        assert!(open_at_data_home(&home).is_err());
        assert!(!home.exists());
        fs::create_dir(&home).unwrap();
        let outside = home.join("outside");
        let link = home.join("cortexkit");
        fs::create_dir(&outside).unwrap();
        symlink_dir(&outside, &link).unwrap();
        assert!(matches!(
            open_at_data_home(&home),
            Err(DataRootError::Registry(RegistryError::Root(
                crate::profile::RootError::SymlinkNotAllowed
            )))
        ));
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_dir(&link).unwrap();
        let lifecycle = open_at_data_home(&home).unwrap().unwrap();
        let expected = link.join("cerebellum").join("browser");
        assert_eq!(
            lifecycle.registry().root().canonical_path(),
            fs::canonicalize(expected).unwrap()
        );
        assert!(lifecycle.registry().artifact_enabled());
        drop(lifecycle);
        fs::remove_dir_all(&home).unwrap();
    }
}
