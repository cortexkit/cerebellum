//! Checks and settings applied to a held agent profile directory right before
//! Chrome starts in it.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use cerebellum_windows::profile_fs::{
    read_bounded_no_follow, read_directory_entries, replace_file_no_follow, OpenError,
};

use crate::browser_launch_shared::password_saving::{
    self, DEFAULT_PROFILE, PREFERENCES, PREFERENCES_LIMIT, SET_ASIDE,
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProfileGuardError {
    /// A symbolic link or junction sits directly in the profile or in `Default`.
    ReparsePoint,
    /// The existing Preferences file is not a JSON object Chrome could have written.
    UnreadablePreferences,
    Io,
}

/// Refuse a profile with a symbolic link or junction directly inside it or
/// directly inside its `Default` folder. Chrome would follow such a link to
/// files outside the private profile directory, for example to another
/// profile's cookies. Neither directory itself may be a link either.
pub(super) fn check_profile_reparse_points(profile: &Path) -> Result<(), ProfileGuardError> {
    let reading = |directory: &Path| match read_directory_entries(directory) {
        Ok(entries) => Ok(Some(entries)),
        Err(OpenError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(OpenError::ReparsePoint) => Err(ProfileGuardError::ReparsePoint),
        Err(_) => Err(ProfileGuardError::Io),
    };
    let top = reading(profile)?.ok_or(ProfileGuardError::Io)?;
    let default = reading(&profile.join(DEFAULT_PROFILE))?.unwrap_or_default();
    if top
        .iter()
        .chain(&default)
        .any(|entry| entry.is_reparse_point())
    {
        return Err(ProfileGuardError::ReparsePoint);
    }
    Ok(())
}

/// Turn off Chrome's offer to save passwords in an agent profile: a password
/// that `fill_login` types, or that a person types while signing in, would
/// otherwise be stored in the profile, which any program running as the same
/// user can read. Only the two password-saving settings change; every other
/// setting in an existing Preferences file is kept. A file that Chrome couldn't
/// read either is put aside. Logins that Chrome has saved already are removed.
pub(super) fn disable_password_saving(profile: &Path) -> Result<(), ProfileGuardError> {
    let directory = profile.join(DEFAULT_PROFILE);
    match password_saving::remove_saved_logins(&directory) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(ProfileGuardError::Io),
        _ => {}
    }
    let existing = match read_bounded_no_follow(&directory.join(PREFERENCES), PREFERENCES_LIMIT) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(ProfileGuardError::Io),
    };
    let replace = |name: &str, bytes: &[u8]| {
        replace_file_no_follow(&directory, OsStr::new(name), bytes, true)
            .map_err(|_| ProfileGuardError::Io)
    };
    let merged = match merge_password_settings(existing.as_deref()) {
        Ok(merged) => merged,
        Err(_) => {
            replace(SET_ASIDE, existing.as_deref().unwrap_or_default())?;
            merge_password_settings(None)?
        }
    };
    let Some(merged) = merged else {
        return Ok(());
    };
    replace(PREFERENCES, &merged)
}

fn merge_password_settings(existing: Option<&[u8]>) -> Result<Option<Vec<u8>>, ProfileGuardError> {
    password_saving::merge_settings(existing).map_err(|_| ProfileGuardError::UnreadablePreferences)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::fs;
    use std::os::windows::fs::{symlink_dir, symlink_file};
    use std::path::PathBuf;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let mut nonce = [0; 8];
            getrandom::getrandom(&mut nonce).unwrap();
            let path = std::env::temp_dir().join(format!(
                "ck-profile-guard-{:016x}",
                u64::from_le_bytes(nonce)
            ));
            fs::create_dir(&path).unwrap();
            // The no-follow walk compares long final names, so use one here.
            let path = fs::canonicalize(path).unwrap();
            fs::create_dir_all(path.join("profile").join(DEFAULT_PROFILE)).unwrap();
            fs::create_dir(path.join("elsewhere")).unwrap();
            fs::write(path.join("elsewhere").join("Cookies"), b"").unwrap();
            Self(path)
        }
        fn profile(&self) -> PathBuf {
            self.0.join("profile")
        }
        fn elsewhere(&self) -> PathBuf {
            self.0.join("elsewhere")
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn windows_profile_guard_accepts_ordinary_entries() {
        let scratch = Scratch::new();
        fs::write(scratch.profile().join("Local State"), b"{}").unwrap();
        fs::create_dir(scratch.profile().join(DEFAULT_PROFILE).join("Network")).unwrap();
        assert_eq!(check_profile_reparse_points(&scratch.profile()), Ok(()));
        fs::remove_dir_all(scratch.profile().join(DEFAULT_PROFILE)).unwrap();
        assert_eq!(
            check_profile_reparse_points(&scratch.profile()),
            Ok(()),
            "a fresh profile has no Default folder yet"
        );
    }

    #[test]
    fn windows_profile_guard_refuses_symbolic_links_at_both_levels() {
        for (level, kind) in [
            ("top", "dir"),
            ("top", "file"),
            ("default", "dir"),
            ("default", "file"),
        ] {
            let scratch = Scratch::new();
            let parent = match level {
                "top" => scratch.profile(),
                _ => scratch.profile().join(DEFAULT_PROFILE),
            };
            match kind {
                "dir" => symlink_dir(scratch.elsewhere(), parent.join("Network")).unwrap(),
                _ => symlink_file(scratch.elsewhere().join("Cookies"), parent.join("Cookies"))
                    .unwrap(),
            }
            assert_eq!(
                check_profile_reparse_points(&scratch.profile()),
                Err(ProfileGuardError::ReparsePoint),
                "{level} {kind} link"
            );
        }
    }

    #[test]
    fn windows_profile_guard_refuses_junctions_at_both_levels() {
        for level in ["top", "default"] {
            let scratch = Scratch::new();
            let parent = match level {
                "top" => scratch.profile(),
                _ => scratch.profile().join(DEFAULT_PROFILE),
            };
            cerebellum_windows::create_test_junction(&parent.join("Network"), &scratch.elsewhere())
                .unwrap();
            assert_eq!(
                check_profile_reparse_points(&scratch.profile()),
                Err(ProfileGuardError::ReparsePoint),
                "{level} junction"
            );
        }
        let scratch = Scratch::new();
        let default = scratch.profile().join(DEFAULT_PROFILE);
        fs::remove_dir(&default).unwrap();
        cerebellum_windows::create_test_junction(&default, &scratch.elsewhere()).unwrap();
        assert_eq!(
            check_profile_reparse_points(&scratch.profile()),
            Err(ProfileGuardError::ReparsePoint),
            "Default itself replaced by a junction"
        );
    }

    #[test]
    fn windows_password_settings_merge_keeps_other_settings() {
        let existing = json!({
            "credentials_enable_service": true,
            "profile": {"name": "Agent", "password_manager_enabled": true},
            "browser": {"has_seen_welcome_page": true},
        });
        let merged = merge_password_settings(Some(&serde_json::to_vec(&existing).unwrap()))
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&merged).unwrap(),
            json!({
                "credentials_enable_service": false,
                "profile": {"name": "Agent", "password_manager_enabled": false},
                "browser": {"has_seen_welcome_page": true},
            })
        );
        assert_eq!(merge_password_settings(Some(&merged)), Ok(None));
        assert_eq!(
            serde_json::from_slice::<Value>(&merge_password_settings(None).unwrap().unwrap())
                .unwrap(),
            json!({"credentials_enable_service": false, "profile": {"password_manager_enabled": false}})
        );
    }

    #[test]
    fn windows_password_settings_refuse_preferences_they_cannot_read() {
        for unreadable in [&b"not json"[..], b"[]", br#"{"profile": "text"}"#] {
            assert_eq!(
                merge_password_settings(Some(unreadable)),
                Err(ProfileGuardError::UnreadablePreferences),
                "{}",
                String::from_utf8_lossy(unreadable)
            );
        }
    }

    #[test]
    fn windows_password_settings_are_written_into_the_profile() {
        let scratch = Scratch::new();
        fs::remove_dir(scratch.profile().join(DEFAULT_PROFILE)).unwrap();
        disable_password_saving(&scratch.profile()).unwrap();
        let path = scratch.profile().join(DEFAULT_PROFILE).join(PREFERENCES);
        let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["credentials_enable_service"], false);
        assert_eq!(written["profile"]["password_manager_enabled"], false);
        let saved = path.with_file_name("Login Data");
        fs::write(&saved, b"x").unwrap();
        fs::write(&path, b"{\"profile\":").unwrap();
        disable_password_saving(&scratch.profile()).unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["credentials_enable_service"], false);
        assert_eq!(
            fs::read(path.with_file_name(SET_ASIDE)).unwrap(),
            b"{\"profile\":",
            "an unreadable file is put aside"
        );
        assert!(!saved.exists());
    }
}
