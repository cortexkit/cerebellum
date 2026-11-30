//! Pre-launch requirements for a Windows agent browser.

#[derive(Debug, PartialEq, Eq)]
struct WindowsSessionUnavailable;

struct LaunchSessionFacts<'a, DirectoryId> {
    session_id: Option<u32>,
    active: bool,
    known_folder: Option<DirectoryId>,
    launch_folder: Option<DirectoryId>,
    folder_owner_sid: Option<&'a str>,
    process_user_sid: Option<&'a str>,
}

fn require_session<DirectoryId: Eq>(
    facts: LaunchSessionFacts<'_, DirectoryId>,
) -> Result<(), WindowsSessionUnavailable> {
    if matches!(facts.session_id, Some(id) if id != 0)
        && facts.active
        && facts.known_folder.is_some()
        && facts.known_folder == facts.launch_folder
        && facts.process_user_sid.is_some()
        && facts.process_user_sid == facts.folder_owner_sid
    {
        Ok(())
    } else {
        Err(WindowsSessionUnavailable)
    }
}

#[cfg(all(windows, feature = "windows-browser-release"))]
impl WindowsSessionUnavailable {
    fn refusal(self) -> serde_json::Value {
        serde_json::json!({
            "outcome": "launch_refused",
            "reason_code": "windows_session_unavailable",
            "remedy": "The browser can't start: CortexKit isn't running in a signed-in Windows session. Sign in to Windows on this computer, then start CortexKit from that session.",
        })
    }
}

#[cfg(all(windows, feature = "windows-browser-release"))]
pub(super) fn require_current_session(
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
) -> Result<(), serde_json::Value> {
    use cerebellum_windows::{
        current_local_app_data_path, current_process_session_connection,
        current_process_token_user_sid, profile_fs::HeldRoot, SESSION_STATE_ACTIVE,
    };
    use std::path::Path;

    let session = current_process_session_connection().ok();
    let known = current_local_app_data_path().ok().and_then(|path| {
        HeldRoot::open_for_security_read(path.components().as_path(), false, |_, _| Ok(())).ok()
    });
    // The spawn environment keeps the last value for each case-insensitive
    // name. Check that snapshot, not the environment of the launching thread.
    let launch_folder = environment
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("LOCALAPPDATA"))
        .and_then(|(_, path)| {
            HeldRoot::open(Path::new(path).components().as_path(), false, |_, _| Ok(()))
                .ok()?
                .read_identity()
                .ok()
        });
    let owner = known.as_ref().and_then(|root| root.owner_sid().ok());
    let user = current_process_token_user_sid().ok();
    require_session(LaunchSessionFacts {
        session_id: session.as_ref().map(|session| session.session_id),
        active: session.is_some_and(|session| session.state == SESSION_STATE_ACTIVE),
        known_folder: known.as_ref().and_then(|root| root.read_identity().ok()),
        launch_folder,
        folder_owner_sid: owner.as_deref(),
        process_user_sid: user.as_deref(),
    })
    .map_err(WindowsSessionUnavailable::refusal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_in() -> LaunchSessionFacts<'static, (u64, [u8; 16])> {
        LaunchSessionFacts {
            session_id: Some(1),
            active: true,
            known_folder: Some((7, [1; 16])),
            launch_folder: Some((7, [1; 16])),
            folder_owner_sid: Some("S-1-5-21-1"),
            process_user_sid: Some("S-1-5-21-1"),
        }
    }

    #[test]
    fn refuses_session_zero_even_if_reported_active() {
        let facts = LaunchSessionFacts {
            session_id: Some(0),
            ..signed_in()
        };
        assert_eq!(require_session(facts), Err(WindowsSessionUnavailable));
    }

    #[test]
    fn refuses_a_disconnected_session() {
        let facts = LaunchSessionFacts {
            active: false,
            ..signed_in()
        };
        assert_eq!(require_session(facts), Err(WindowsSessionUnavailable));
    }

    #[test]
    fn refuses_a_missing_known_folder() {
        let facts = LaunchSessionFacts {
            known_folder: None,
            ..signed_in()
        };
        assert_eq!(require_session(facts), Err(WindowsSessionUnavailable));
    }

    #[test]
    fn refuses_a_folder_owned_by_another_user() {
        let facts = LaunchSessionFacts {
            folder_owner_sid: Some("S-1-5-21-2"),
            ..signed_in()
        };
        assert_eq!(require_session(facts), Err(WindowsSessionUnavailable));
    }

    #[test]
    fn refuses_missing_local_app_data_in_launch_environment() {
        let facts = LaunchSessionFacts {
            launch_folder: None,
            ..signed_in()
        };
        assert_eq!(require_session(facts), Err(WindowsSessionUnavailable));
    }

    #[test]
    fn refuses_local_app_data_pointing_to_another_directory() {
        for id in [(7, [2; 16]), (8, [1; 16])] {
            let facts = LaunchSessionFacts {
                launch_folder: Some(id),
                ..signed_in()
            };
            assert_eq!(require_session(facts), Err(WindowsSessionUnavailable));
        }
    }

    #[test]
    fn accepts_the_signed_in_users_profile() {
        assert_eq!(require_session(signed_in()), Ok(()));
    }

    #[cfg(all(windows, feature = "windows-browser-release"))]
    #[test]
    #[ignore = "requires an interactive Windows runner with a loaded user profile"]
    fn windows_browser_real_hosted_runner_has_a_usable_launch_session() {
        let environment: Vec<_> = std::env::vars_os().collect();
        require_current_session(&environment).unwrap();
    }
}
