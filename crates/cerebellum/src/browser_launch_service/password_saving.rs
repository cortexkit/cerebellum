//! Chrome's offer to save passwords, off in every profile of a Fonso.
//!
//! A password that `fill_login` types, or that a person types while signing in,
//! would otherwise end up in the profile: Chrome asks "Save password?" and shows
//! the password on a click. Once saved, Chrome fills it in later without the
//! person's approval, also with both settings off (measured with Chrome 158). So
//! logins that an earlier version let Chrome save are removed as well.

use std::path::Path;

use serde_json::{Map, Value};

/// Chrome keeps a profile's settings here, below the profile directory.
pub(crate) const DEFAULT_PROFILE: &str = "Default";
pub(crate) const PREFERENCES: &str = "Preferences";
/// Where Chrome itself puts a Preferences file it can't read, before it starts
/// with new settings. Reading it here first must not turn that into a refusal:
/// a file cut off by a power failure would keep the browser closed for good.
pub(crate) const SET_ASIDE: &str = "Preferences.bad";
/// Chrome's Preferences files run to hundreds of kilobytes; refuse anything
/// far beyond that rather than read an unbounded file.
pub(crate) const PREFERENCES_LIMIT: u64 = 16 * 1024 * 1024;

/// The existing Preferences file is not a JSON object Chrome could have written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnreadablePreferences;

/// Return the Preferences bytes with both password-saving settings off, or
/// `None` when they already are. Every other setting is kept. For a file that is
/// not a JSON object, the caller puts it aside and merges into `None` instead.
pub(crate) fn merge_settings(
    existing: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, UnreadablePreferences> {
    let mut preferences = match existing {
        None => Map::new(),
        Some(bytes) => match serde_json::from_slice(bytes) {
            Ok(Value::Object(preferences)) => preferences,
            _ => return Err(UnreadablePreferences),
        },
    };
    let mut changed = existing.is_none();
    let mut turn_off = |settings: &mut Map<String, Value>, key: &str| {
        if settings.get(key) != Some(&Value::Bool(false)) {
            settings.insert(key.to_owned(), Value::Bool(false));
            changed = true;
        }
    };
    turn_off(&mut preferences, "credentials_enable_service");
    let profile = preferences
        .entry("profile")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(profile) = profile else {
        return Err(UnreadablePreferences);
    };
    turn_off(profile, "password_manager_enabled");
    if !changed {
        return Ok(None);
    }
    serde_json::to_vec(&preferences)
        .map(Some)
        .map_err(|_| UnreadablePreferences)
}

/// Remove the logins that Chrome has saved in the profile folder `directory`.
/// Chrome has two stores, each with files of its own beside it, and starts with
/// an empty one if there is none.
pub(crate) fn remove_saved_logins(directory: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("Login Data")
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) use on_disk::turn_off;

#[cfg(unix)]
mod on_disk {
    use std::fs::{self, File};
    use std::io::{self, Read as _, Write as _};
    use std::path::Path;

    use cerebellum_core::private_fs;

    use super::{
        merge_settings, remove_saved_logins, DEFAULT_PROFILE, PREFERENCES, PREFERENCES_LIMIT,
        SET_ASIDE,
    };

    /// Turn password saving off in the profile at `profile`. Chrome reads these
    /// settings at its start and writes them on its own while it runs, so call
    /// this only while the profile is held and no Chrome runs in it.
    pub(crate) fn turn_off(profile: &Path) -> io::Result<()> {
        let directory = profile.join(DEFAULT_PROFILE);
        match fs::symlink_metadata(&directory) {
            Ok(found) if found.is_dir() => {}
            Ok(_) => return Err(io::ErrorKind::NotADirectory.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                private_fs::create_dir(&directory)?;
            }
            Err(error) => return Err(error),
        }
        remove_saved_logins(&directory)?;
        let path = directory.join(PREFERENCES);
        let existing = read(&path)?;
        let merged = match merge_settings(existing.as_deref()) {
            Ok(merged) => merged,
            Err(_) => {
                fs::rename(&path, directory.join(SET_ASIDE))?;
                merge_settings(None).map_err(|_| io::ErrorKind::InvalidData)?
            }
        };
        let Some(merged) = merged else {
            return Ok(());
        };
        // Beside the file and renamed over it: a stop in between leaves Chrome
        // the old settings, never half of them.
        let temporary = directory.join(".ck-preferences");
        match fs::remove_file(&temporary) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let written = (|| {
            let mut file = private_fs::create_new_file(&temporary)?;
            file.write_all(&merged)?;
            file.sync_all()?;
            fs::rename(&temporary, &path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
        match fs::symlink_metadata(path) {
            // A link or a pipe is nothing that Chrome put there.
            Ok(found) if !found.is_file() => return Err(io::ErrorKind::InvalidData.into()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(PREFERENCES_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > PREFERENCES_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(bytes))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt as _};
    use std::path::Path;

    use cortexkit_test_support::ScratchDir;
    use serde_json::{json, Value};

    use super::{turn_off, DEFAULT_PROFILE, PREFERENCES, SET_ASIDE};

    fn saved(profile: &Path) -> Value {
        let path = profile.join(DEFAULT_PROFILE).join(PREFERENCES);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn a_new_profile_starts_with_password_saving_off() {
        let profile = ScratchDir::new("password-saving");
        turn_off(profile.path()).unwrap();
        assert_eq!(
            saved(profile.path()),
            json!({"credentials_enable_service": false, "profile": {"password_manager_enabled": false}})
        );
        let directory = profile.path().join(DEFAULT_PROFILE);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&directory), 0o700);
        assert_eq!(mode(&directory.join(PREFERENCES)), 0o600);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    }

    #[test]
    fn an_existing_profile_keeps_its_other_settings() {
        let profile = ScratchDir::new("password-saving");
        let directory = profile.path().join(DEFAULT_PROFILE);
        fs::create_dir(&directory).unwrap();
        let path = directory.join(PREFERENCES);
        let before = json!({
            "credentials_enable_service": true,
            "browser": {"has_seen_welcome_page": true},
            "profile": {"name": "Agent"},
        });
        fs::write(&path, before.to_string()).unwrap();
        // What a stopped earlier start left behind doesn't stand in the way.
        fs::write(directory.join(".ck-preferences"), "{").unwrap();
        turn_off(profile.path()).unwrap();
        assert_eq!(
            saved(profile.path()),
            json!({
                "credentials_enable_service": false,
                "browser": {"has_seen_welcome_page": true},
                "profile": {"name": "Agent", "password_manager_enabled": false},
            })
        );
        // Chrome's file isn't rewritten at every start.
        let written = fs::metadata(&path).unwrap().modified().unwrap();
        turn_off(profile.path()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), written);
    }

    #[test]
    fn saved_logins_are_removed_and_sign_ins_stay() {
        let profile = ScratchDir::new("password-saving");
        let directory = profile.path().join(DEFAULT_PROFILE);
        fs::create_dir(&directory).unwrap();
        for name in [
            "Login Data",
            "Login Data-journal",
            "Login Data For Account",
            "Login Data For Account-journal",
            "Cookies",
            "Web Data",
        ] {
            fs::write(directory.join(name), "x").unwrap();
        }
        turn_off(profile.path()).unwrap();
        let mut left: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["Cookies", PREFERENCES, "Web Data"]);
    }

    #[test]
    fn settings_that_cannot_be_read_are_put_aside() {
        for unreadable in ["", "not json", "[]", r#"{"profile": "text"}"#] {
            let profile = ScratchDir::new("password-saving");
            let directory = profile.path().join(DEFAULT_PROFILE);
            fs::create_dir(&directory).unwrap();
            fs::write(directory.join(PREFERENCES), unreadable).unwrap();
            turn_off(profile.path()).unwrap();
            assert_eq!(saved(profile.path())["credentials_enable_service"], false);
            assert_eq!(
                fs::read_to_string(directory.join(SET_ASIDE)).unwrap(),
                unreadable
            );
        }
    }

    #[test]
    fn a_link_is_not_followed() {
        let elsewhere = ScratchDir::new("password-saving-elsewhere");
        let other = elsewhere.path().join(PREFERENCES);
        fs::write(&other, "{}").unwrap();

        let profile = ScratchDir::new("password-saving");
        symlink(elsewhere.path(), profile.path().join(DEFAULT_PROFILE)).unwrap();
        turn_off(profile.path()).unwrap_err();

        let profile = ScratchDir::new("password-saving");
        let directory = profile.path().join(DEFAULT_PROFILE);
        fs::create_dir(&directory).unwrap();
        symlink(&other, directory.join(PREFERENCES)).unwrap();
        turn_off(profile.path()).unwrap_err();

        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
    }
}
