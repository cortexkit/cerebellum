//! Pre-launch requirements for a Windows agent browser.

#[derive(Debug, PartialEq, Eq)]
enum WindowsSessionUnavailable {
    InactiveSession,
    LocalAppDataUnusable,
}

const BUILTIN_ADMINISTRATORS_SID: &str = "S-1-5-32-544";
const SYSTEM_SID: &str = "S-1-5-18";

struct LaunchSessionFacts<'a, DirectoryId> {
    session_id: Option<u32>,
    active: bool,
    known_folder: Option<DirectoryId>,
    launch_folder: Option<DirectoryId>,
    folder_owner_sid: Option<&'a str>,
    process_user_sid: Option<&'a str>,
}

/// LocalAppData can be owned by the token user, BUILTIN\Administrators (the
/// default owner for objects created by some administrator tokens), or SYSTEM
/// (for system-provisioned folders). A different user's SID does not qualify.
/// The known-folder API resolves LocalAppData for the current token, and
/// Chrome's captured LOCALAPPDATA must identify that same directory. A shared
/// owner SID therefore does not let the environment select another user's folder.
fn require_session<DirectoryId: Eq>(
    facts: LaunchSessionFacts<'_, DirectoryId>,
) -> Result<(), WindowsSessionUnavailable> {
    if !matches!(facts.session_id, Some(id) if id != 0) || !facts.active {
        return Err(WindowsSessionUnavailable::InactiveSession);
    }
    let acceptable_owner = match (facts.process_user_sid, facts.folder_owner_sid) {
        (Some(user), Some(owner)) => {
            owner == user || matches!(owner, BUILTIN_ADMINISTRATORS_SID | SYSTEM_SID)
        }
        _ => false,
    };
    if facts.known_folder.is_some() && facts.known_folder == facts.launch_folder && acceptable_owner
    {
        Ok(())
    } else {
        Err(WindowsSessionUnavailable::LocalAppDataUnusable)
    }
}

/// Agent-facing remedies for a refused launch session. Both causes share the
/// `windows_session_unavailable` reason; only the remedy names what to do.
const INACTIVE_SESSION_REMEDY: &str = "The browser can't start: CortexKit isn't running in a signed-in Windows session. Sign in to Windows on this computer, then start CortexKit from that session.";
const LOCAL_APP_DATA_UNUSABLE_REMEDY: &str = "The browser can't start: Windows didn't give CortexKit a usable local app data folder. Sign out of Windows and sign in again, then start CortexKit.";

#[cfg(all(windows, windows_agent_browser_reviewed))]
impl WindowsSessionUnavailable {
    fn refusal(self) -> serde_json::Value {
        let remedy = match self {
            Self::InactiveSession => INACTIVE_SESSION_REMEDY,
            Self::LocalAppDataUnusable => LOCAL_APP_DATA_UNUSABLE_REMEDY,
        };
        serde_json::json!({
            "outcome": "launch_refused",
            "reason_code": "windows_session_unavailable",
            "remedy": remedy,
        })
    }
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
pub(super) fn require_current_session(
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    #[cfg(any(test, browser_fixtures))] active_override: Option<bool>,
) -> Result<(), serde_json::Value> {
    let readings = windows::CurrentSessionReadings::read(environment);
    #[cfg(any(test, browser_fixtures))]
    let readings = readings.with_active_override(active_override);
    readings.require()
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
mod windows {
    use super::{require_session, LaunchSessionFacts, WindowsSessionUnavailable};
    use cerebellum_windows::{
        current_local_app_data_path, current_process_session_connection,
        current_process_token_user_sid,
        profile_fs::{HeldRoot, OpenError},
        FileIdentity, SessionConnection, SESSION_STATE_ACTIVE,
    };
    use std::ffi::OsString;
    use std::io;
    use std::path::Path;
    #[cfg(any(test, browser_fixtures))]
    use std::path::PathBuf;

    struct KnownFolderReading {
        owner_sid: io::Result<String>,
        identity: Result<FileIdentity, OpenError>,
    }

    pub(super) struct CurrentSessionReadings {
        session: io::Result<SessionConnection>,
        #[cfg(any(test, browser_fixtures))]
        known_folder_path: io::Result<PathBuf>,
        #[cfg(any(test, browser_fixtures))]
        captured_local_app_data: Option<OsString>,
        known_folder: Option<Result<KnownFolderReading, OpenError>>,
        captured_local_app_data_identity: Option<Result<FileIdentity, OpenError>>,
        token_user_sid: io::Result<String>,
    }

    impl CurrentSessionReadings {
        #[cfg(any(test, browser_fixtures))]
        pub(super) fn with_active_override(mut self, active: Option<bool>) -> Self {
            if let Some(active) = active {
                self.session = Ok(SessionConnection {
                    session_id: u32::from(active),
                    state: Ok(SESSION_STATE_ACTIVE),
                });
            }
            self
        }

        pub(super) fn read(environment: &[(OsString, OsString)]) -> Self {
            let session = current_process_session_connection();
            let known_folder_path = current_local_app_data_path();
            let known = known_folder_path.as_ref().ok().map(|path| {
                HeldRoot::open_for_security_read(path.components().as_path(), false, |_, _| Ok(()))
            });
            // The spawn environment keeps the last value for each case-insensitive
            // name. Read that snapshot instead of the ambient process environment.
            let captured_local_app_data = environment
                .iter()
                .rev()
                .find(|(name, _)| name.eq_ignore_ascii_case("LOCALAPPDATA"))
                .map(|(_, path)| path.as_os_str());
            let captured_local_app_data_identity = captured_local_app_data.map(|path| {
                HeldRoot::open(Path::new(path).components().as_path(), false, |_, _| Ok(()))?
                    .read_identity()
            });
            let known_folder = known.map(|reading| {
                reading.map(|root| KnownFolderReading {
                    owner_sid: root.owner_sid(),
                    identity: root.read_identity(),
                })
            });
            Self {
                session,
                #[cfg(any(test, browser_fixtures))]
                known_folder_path,
                #[cfg(any(test, browser_fixtures))]
                captured_local_app_data: captured_local_app_data.map(ToOwned::to_owned),
                known_folder,
                captured_local_app_data_identity,
                token_user_sid: current_process_token_user_sid(),
            }
        }

        pub(super) fn require(&self) -> Result<(), serde_json::Value> {
            let session = self.session.as_ref().ok();
            let known = self
                .known_folder
                .as_ref()
                .and_then(|folder| folder.as_ref().ok());
            let launch_folder = self
                .captured_local_app_data_identity
                .as_ref()
                .and_then(|identity| identity.as_ref().ok());
            require_session(LaunchSessionFacts {
                session_id: session.map(|session| session.session_id),
                active: session
                    .is_some_and(|session| matches!(session.state, Ok(SESSION_STATE_ACTIVE))),
                known_folder: known.and_then(|folder| folder.identity.as_ref().ok()),
                launch_folder,
                folder_owner_sid: known.and_then(|folder| folder.owner_sid.as_deref().ok()),
                process_user_sid: self.token_user_sid.as_deref().ok(),
            })
            .map_err(WindowsSessionUnavailable::refusal)
        }

        #[cfg(any(test, browser_fixtures))]
        pub(super) fn print_native_diagnostics(&self) {
            let token_owner_sid = cerebellum_windows::current_process_token_owner_sid();
            let administrators_enabled =
                cerebellum_windows::spawn::current_process_token_administrators_enabled();
            let known_folder = self.known_folder.as_ref().map(|reading| {
                reading.as_ref().map(|folder| {
                    (
                        folder.identity.as_ref().map(hex_identity),
                        &folder.owner_sid,
                    )
                })
            });
            let captured_identity = self
                .captured_local_app_data_identity
                .as_ref()
                .map(|identity| identity.as_ref().map(hex_identity));
            println!(
                "Windows launch session preflight readings:\n\
                 Session id and WTSConnectState: {:#?}\n\
                 Current user's known LocalAppData path: {:?}\n\
                 Known folder (identity, owner SID): {known_folder:?}\n\
                 Captured LOCALAPPDATA: {:?}\n\
                 Captured LOCALAPPDATA identity: {captured_identity:?}\n\
                 TokenUser SID: {:?}\n\
                 TokenOwner SID: {token_owner_sid:?}\n\
                 Token Administrators enabled: {administrators_enabled:?}",
                self.session,
                self.known_folder_path,
                self.captured_local_app_data,
                self.token_user_sid,
            );
        }
    }

    #[cfg(any(test, browser_fixtures))]
    fn hex_identity(identity: &FileIdentity) -> String {
        format!(
            "volume_serial_number={} file_id={:032x}",
            identity.volume_serial_number(),
            u128::from_be_bytes(identity.file_id()),
        )
    }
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
        assert_eq!(
            require_session(facts),
            Err(WindowsSessionUnavailable::InactiveSession)
        );
    }

    #[test]
    fn refuses_a_disconnected_session() {
        let facts = LaunchSessionFacts {
            active: false,
            ..signed_in()
        };
        assert_eq!(
            require_session(facts),
            Err(WindowsSessionUnavailable::InactiveSession)
        );
    }

    #[test]
    fn refuses_a_missing_known_folder() {
        let facts = LaunchSessionFacts {
            known_folder: None,
            ..signed_in()
        };
        assert_eq!(
            require_session(facts),
            Err(WindowsSessionUnavailable::LocalAppDataUnusable)
        );
    }

    #[test]
    fn refuses_a_folder_owned_by_another_user() {
        let facts = LaunchSessionFacts {
            folder_owner_sid: Some("S-1-5-21-2"),
            ..signed_in()
        };
        assert_eq!(
            require_session(facts),
            Err(WindowsSessionUnavailable::LocalAppDataUnusable)
        );
    }

    #[test]
    fn refuses_missing_local_app_data_in_launch_environment() {
        let facts = LaunchSessionFacts {
            launch_folder: None,
            ..signed_in()
        };
        assert_eq!(
            require_session(facts),
            Err(WindowsSessionUnavailable::LocalAppDataUnusable)
        );
    }

    #[test]
    fn refuses_local_app_data_pointing_to_another_directory() {
        for id in [(7, [2; 16]), (8, [1; 16])] {
            for owner in ["S-1-5-21-1", "S-1-5-32-544", "S-1-5-18"] {
                let facts = LaunchSessionFacts {
                    launch_folder: Some(id),
                    folder_owner_sid: Some(owner),
                    ..signed_in()
                };
                assert_eq!(
                    require_session(facts),
                    Err(WindowsSessionUnavailable::LocalAppDataUnusable)
                );
            }
        }
    }

    #[test]
    fn accepts_the_signed_in_users_profile() {
        assert_eq!(require_session(signed_in()), Ok(()));
    }

    #[test]
    fn accepts_local_app_data_owned_by_administrators() {
        let facts = LaunchSessionFacts {
            folder_owner_sid: Some("S-1-5-32-544"),
            ..signed_in()
        };
        assert_eq!(require_session(facts), Ok(()));
    }

    #[test]
    fn accepts_local_app_data_owned_by_system() {
        let facts = LaunchSessionFacts {
            folder_owner_sid: Some("S-1-5-18"),
            ..signed_in()
        };
        assert_eq!(require_session(facts), Ok(()));
    }

    #[test]
    fn session_refusal_remedies_carry_the_reviewed_texts() {
        assert_eq!(
            INACTIVE_SESSION_REMEDY,
            "The browser can't start: CortexKit isn't running in a signed-in Windows session. Sign in to Windows on this computer, then start CortexKit from that session."
        );
        assert_eq!(
            LOCAL_APP_DATA_UNUSABLE_REMEDY,
            "The browser can't start: Windows didn't give CortexKit a usable local app data folder. Sign out of Windows and sign in again, then start CortexKit."
        );
    }

    #[cfg(all(windows, windows_agent_browser_reviewed))]
    #[test]
    fn each_session_cause_refuses_with_its_own_remedy() {
        for (cause, remedy) in [
            (
                WindowsSessionUnavailable::InactiveSession,
                INACTIVE_SESSION_REMEDY,
            ),
            (
                WindowsSessionUnavailable::LocalAppDataUnusable,
                LOCAL_APP_DATA_UNUSABLE_REMEDY,
            ),
        ] {
            let refusal = cause.refusal();
            assert_eq!(refusal["outcome"], "launch_refused");
            assert_eq!(refusal["reason_code"], "windows_session_unavailable");
            assert_eq!(refusal["remedy"], remedy);
        }
    }

    #[cfg(all(windows, windows_agent_browser_reviewed))]
    #[test]
    #[ignore = "ci: requires an interactive Windows runner with a loaded user profile"]
    fn windows_browser_real_hosted_runner_has_a_usable_launch_session() {
        let environment: Vec<_> = std::env::vars_os().collect();
        let readings = windows::CurrentSessionReadings::read(&environment);
        readings.print_native_diagnostics();
        readings.require().unwrap();
    }
}
