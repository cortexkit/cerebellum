//! Where a bridge peer must run from.
//!
//! A signed file is not yet a signed process: any program of the same user can
//! copy a signed program into another folder and put its own libraries beside it.
//! So a peer must run from the place where setup put it. This does not stop a
//! library that somebody puts into the install folder itself.

use crate::peer_trailer_v2::PeerRole;
use std::io;
use std::path::{Path, PathBuf};

/// Test builds never run programs under the names of the shipped ones.
const NAME_PREFIX: &str = if cfg!(feature = "bridge-test-identities") {
    "ckdev-"
} else {
    "ck-"
};

/// Where a peer must run from: beside the program that checks it, under its fixed
/// name. Setup installs both programs into `bin` in the CortexKit data folder, and
/// they run from there. Everything else here only
/// supplies or checks the folder, so a different answer needs a change only here.
fn required_path(install_folder: &Path, role: PeerRole) -> PathBuf {
    let name = match role {
        PeerRole::Cerebellum => "cerebellum",
        PeerRole::Host => "cerebellum-native-host",
        PeerRole::TestParent => "cerebellum-test-parent",
    };
    install_folder.join(format!(
        "{NAME_PREFIX}{name}{}",
        std::env::consts::EXE_SUFFIX
    ))
}

/// The folder of this program, with links resolved. After an update has replaced
/// this program's file, only the file name can be out of date.
pub(crate) fn own_folder() -> io::Result<PathBuf> {
    std::env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?
        .canonicalize()
}

/// The resolved path that a peer in this role must run from. Refuses when another
/// user could replace the programs in `install_folder`.
pub(crate) fn installed_program(install_folder: &Path, role: PeerRole) -> io::Result<PathBuf> {
    let folder = install_folder.canonicalize()?;
    require_folder_closed_to_others(&folder)?;
    Ok(required_path(&folder, role))
}

pub(crate) fn wrong_place() -> io::Error {
    refused("peer does not run from the install folder")
}

fn refused(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// Tells this refusal apart from a peer that runs from the wrong place.
const OPEN_FOLDER: &str = "another user can change the install folder; `ck setup` repairs it";

#[cfg(target_os = "linux")]
fn require_folder_closed_to_others(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = folder.metadata()?;
    let user = cerebellum_linux::bridge::read_effective_uid();
    let trusted_owner = [0, user].contains(&metadata.uid());
    if !trusted_owner || metadata.mode() & 0o022 != 0 {
        return Err(refused(OPEN_FOLDER));
    }
    Ok(())
}

#[cfg(windows)]
fn require_folder_closed_to_others(folder: &Path) -> io::Result<()> {
    let user = cerebellum_windows::current_process_token_user_sid()?;
    let security = cerebellum_windows::profile_fs::directory_owner_and_dacl(folder)?;
    if others_can_write(&security, &user) {
        return Err(refused(OPEN_FOLDER));
    }
    Ok(())
}

/// Whether an account other than the user, the system or an administrator owns a
/// folder or may change what is in it. `security` is its owner and access list in
/// Windows' text form (SDDL). Anything unfamiliar counts as access.
#[cfg(any(windows, test))]
fn others_can_write(security: &str, user: &str) -> bool {
    let parts = security
        .strip_prefix("O:")
        .and_then(|rest| rest.split_once("D:"));
    let Some((owner, list)) = parts else {
        return true;
    };
    let mut entries = list.split('(');
    // Before the entries there are only flags about inheritance. Without any
    // list at all, Windows gives everybody full access and writes this word.
    let flags = entries.next().unwrap_or_default();
    if !trusted_account(owner, user) || flags.contains("NO_ACCESS_CONTROL") {
        return true;
    }
    entries.any(|entry| {
        let fields: Vec<_> = entry.trim_end_matches(')').split(';').collect();
        match fields[..] {
            ["D", ..] => false,
            ["A", _, rights, "", "", account] => {
                !trusted_account(account, user) && allows_writing(rights)
            }
            _ => true,
        }
    })
}

#[cfg(any(windows, test))]
fn trusted_account(account: &str, user: &str) -> bool {
    const TRUSTED_INSTALLER: &str =
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
    account == user
        || [
            "SY", // the system
            "BA", // the Administrators group
            "LA", // the computer's own administrator account
            // These two stand for the owner of the folder or of a new file in it.
            "CO",
            "OW",
            TRUSTED_INSTALLER,
        ]
        .contains(&account)
}

#[cfg(any(windows, test))]
fn allows_writing(rights: &str) -> bool {
    // Add a file or folder, delete a child, delete the folder, change its access
    // list or owner, and the generic rights to write and to do everything.
    const CHANGES: u32 = 0x2 | 0x4 | 0x40 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x5000_0000;
    let mask = if let Some(hex) = rights.strip_prefix("0x") {
        u32::from_str_radix(hex, 16).ok()
    } else {
        named_rights(rights)
    };
    mask.is_none_or(|mask| mask & CHANGES != 0)
}

#[cfg(any(windows, test))]
fn named_rights(rights: &str) -> Option<u32> {
    let (pairs, []) = rights.as_bytes().as_chunks::<2>() else {
        return None;
    };
    pairs.iter().try_fold(0, |mask, pair| {
        let right = match pair {
            b"FA" => 0x1f_01ff,
            b"FR" => 0x12_0089,
            b"FW" => 0x12_0116,
            b"FX" => 0x12_00a0,
            b"GA" => 0x1000_0000,
            b"GX" => 0x2000_0000,
            b"GW" => 0x4000_0000,
            b"GR" => 0x8000_0000,
            b"SD" => 0x1_0000,
            b"RC" => 0x2_0000,
            b"WD" => 0x4_0000,
            b"WO" => 0x8_0000,
            b"CC" => 0x1,
            b"DC" => 0x2,
            b"LC" => 0x4,
            b"SW" => 0x8,
            b"RP" => 0x10,
            b"WP" => 0x20,
            b"DT" => 0x40,
            b"LO" => 0x80,
            b"CR" => 0x100,
            _ => return None,
        };
        Some(mask | right)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "S-1-5-21-111-222-333-1001";
    const OTHER: &str = "S-1-5-21-111-222-333-1002";

    #[test]
    fn both_programs_belong_beside_each_other_under_fixed_names() {
        let folder = Path::new("install");
        let suffix = std::env::consts::EXE_SUFFIX;
        for (role, name) in [
            (PeerRole::Cerebellum, "cerebellum"),
            (PeerRole::Host, "cerebellum-native-host"),
        ] {
            assert_eq!(
                required_path(folder, role),
                folder.join(format!("{NAME_PREFIX}{name}{suffix}"))
            );
        }
    }

    #[test]
    fn only_the_user_the_system_and_administrators_may_change_a_windows_folder() {
        let usual =
            format!("O:{USER}D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;{USER})");
        assert!(!others_can_write(&usual, USER));
        for (entry, changes) in [
            ("(A;OICI;0x1200a9;;;BU)", false),
            ("(A;;FRFX;;;AC)", false),
            ("(D;;FA;;;WD)", false),
            ("(A;OICIIO;GA;;;CO)", false),
            ("(A;OICI;FA;;;OW)", false),
            ("(A;;FA;;;WD)", true),
            ("(A;OICI;0x1301bf;;;AU)", true),
            ("(A;;DC;;;BU)", true),
            ("(A;;WD;;;BU)", true),
            ("(A;;GW;;;BU)", true),
            ("(A;;ZZ;;;BU)", true),
            ("(A;;0xnope;;;BU)", true),
            ("(XA;;FR;;;BU;(@User.Title==\"x\"))", true),
            ("(A;;FA;;;S-1-5-21-111-222-333-1002)", true),
        ] {
            assert_eq!(
                others_can_write(&format!("{usual}{entry}"), USER),
                changes,
                "{entry}"
            );
        }
        let foreign = usual.replacen(USER, OTHER, 1);
        assert!(others_can_write(&foreign, USER), "another owner");
        // The rights of the owner matter once the owner is somebody else.
        let owner_rights = format!("O:{OTHER}D:P(A;;FA;;;OW)(A;;FA;;;{USER})");
        assert!(others_can_write(&owner_rights, USER));
        for unusable in ["", "D:(A;;FA;;;SY)", "O:SY", "O:SYD:NO_ACCESS_CONTROL"] {
            assert!(others_can_write(unusable, USER), "{unusable:?}");
        }
    }

    /// Windows writes these access lists itself, so this also checks how it spells
    /// the accounts in them.
    #[cfg(windows)]
    #[test]
    fn windows_folders_are_judged_by_their_real_access_lists() {
        use std::process::{Command, Stdio};

        let user = cerebellum_windows::current_process_token_user_sid().unwrap();
        let folder = std::env::temp_dir().join(format!("ck-place-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let icacls = cerebellum_windows::windows_system_directory()
            .unwrap()
            .join("icacls.exe");
        let own = format!("*{user}:(OI)(CI)F");
        // Each step adds to the list that the steps before it left.
        let steps: [(&str, &[&str], bool); 5] = [
            // What setup gives a new folder: protected, and only the user in it.
            ("only the user", &["/inheritance:r", "/grant:r", &own], true),
            ("creator owner", &["/grant", "*S-1-3-0:(OI)(CI)(IO)F"], true),
            ("owner rights", &["/grant", "*S-1-3-4:(OI)(CI)F"], true),
            ("everyone reads", &["/grant", "*S-1-1-0:(OI)(CI)RX"], true),
            ("everyone changes", &["/grant", "*S-1-1-0:(OI)(CI)M"], false),
        ];
        let mut results = Vec::new();
        for (step, change, _) in steps {
            let mut command = Command::new(&icacls);
            command
                .arg(&folder)
                .args(change)
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            let changed = cerebellum_windows::spawn::spawn_command(&mut command)
                .unwrap()
                .wait()
                .unwrap();
            let refusal = installed_program(&folder, PeerRole::Host)
                .err()
                .map(|error| error.to_string());
            let list = cerebellum_windows::profile_fs::directory_owner_and_dacl(&folder);
            results.push((step, changed.success(), refusal, list));
        }
        std::fs::remove_dir(&folder).unwrap();
        for ((step, changed, refusal, list), (_, _, accepted)) in results.iter().zip(steps) {
            assert!(changed, "icacls failed: {step}");
            let expected = (!accepted).then_some(OPEN_FOLDER);
            assert_eq!(refusal.as_deref(), expected, "{step}: {list:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_others_can_write_to_is_refused() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let folder = PathBuf::from(format!("/tmp/ck-place-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .unwrap();
        let check = |mode| {
            std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
            installed_program(&folder, PeerRole::Host)
                .err()
                .map(|error| error.to_string())
        };
        let results = [0o700, 0o755, 0o775, 0o757].map(check);
        std::fs::remove_dir(&folder).unwrap();
        let refused = Some(OPEN_FOLDER.to_owned());
        assert_eq!(results, [None, None, refused.clone(), refused]);
    }
}
