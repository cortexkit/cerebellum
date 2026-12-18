//! Bind the token used for namespace ACL reads to the active desktop's logon.

use super::{current_generation, read_fact, remaining, require_catalog_context, IdentityError};
use cerebellum_windows::identity::ordinal_eq_ignore_case;
use cerebellum_windows::image_status::{
    CERT_TRUST_IS_OFFLINE_REVOCATION, CERT_TRUST_REVOCATION_STATUS_UNKNOWN,
};
use cerebellum_windows::writability::{
    administrators_sid, console_account_facts, ConsoleAccountFacts, DesktopAclToken,
    DesktopTokenFacts, NamespaceAccessFacts, SE_GROUP_ENABLED, SE_GROUP_ENABLED_BY_DEFAULT,
    SE_GROUP_LOGON_ID, SE_GROUP_USE_FOR_DENY_ONLY,
};
use cerebellum_windows::{
    desk_note, desk_step, lock_image_file, retain_image_process, shell_window_facts,
    system_windows_directory, ImageMappingReading, ImageNamespace, ImageVolume, MicrosoftRootFacts,
    RetainedProcessHandle, ShellWindowFacts, TokenElevationType,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Instant;

#[derive(Clone)]
struct Sample {
    account: ConsoleAccountFacts,
    shell: ShellWindowFacts,
    generation: u64,
    evaluated: DesktopTokenFacts,
    witness: DesktopTokenFacts,
}

pub(super) struct ConsoleLogon {
    token: DesktopAclToken,
    process: RetainedProcessHandle,
    sample: Sample,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NamespaceWritability {
    Writable,
    NotWritable,
    Unknown,
}

impl ConsoleLogon {
    pub(super) fn read(deadline: Instant, catalog_proven: bool) -> Result<Self, IdentityError> {
        let account = read_fact(desk_step!("console.account_facts", console_account_facts()))?;
        let shell = input_shell()?;
        let process = desk_step!("console.shell.OpenProcess", retain_image_process(shell.pid))
            .map_err(|_| IdentityError::ReadingUnavailable)?;
        let generation = desk_step!(
            "console.shell.initial_generation",
            current_generation(&process)
        )?;
        let token = read_fact(desk_step!(
            "console.current_acl_token",
            DesktopAclToken::current()
        ))?;
        let evaluated = read_fact(desk_step!("console.evaluated_token_facts", token.facts()))?;
        let witness = read_fact(desk_step!(
            "console.shell_token_facts",
            process.primary_desktop_token_facts()
        ))?;
        let admins = read_fact(desk_step!(
            "console.administrators_sid",
            administrators_sid()
        ))?;
        desk_step!(
            "console.require_logon",
            require_logon(
                &account.user_sid,
                account.session,
                &evaluated,
                &witness,
                &admins,
            )
        )?;
        remaining(deadline)?;
        desk_step!(
            "console.explorer_signature",
            explorer_signature(&process, deadline, catalog_proven)
        )?;
        let logon = Self {
            token,
            process,
            sample: Sample {
                account,
                shell,
                generation,
                evaluated,
                witness,
            },
        };
        desk_step!("console.initial_recheck", logon.recheck())?;
        Ok(logon)
    }

    pub(super) fn executable_namespace_writable(
        &self,
        namespace: &ImageNamespace<'_>,
        allow_writable: bool,
    ) -> Result<bool, IdentityError> {
        signer_namespace_writable(
            &read_fact(desk_step!("console.executable_volume", namespace.volume()))?,
            self.namespace_reading(namespace.executable_namespace_access(&self.token)),
            allow_writable,
        )
    }

    pub(super) fn require_catalog_namespace(
        &self,
        namespace: &ImageNamespace<'_>,
    ) -> Result<(), IdentityError> {
        signer_namespace_writable(
            &read_fact(desk_step!("console.catalog_volume", namespace.volume()))?,
            self.namespace_reading(namespace.catalog_namespace_access(&self.token)),
            false,
        )
        .map(|_| ())
    }

    /// The executable namespace reading for a package image, with the
    /// package's install directory (at `install_index` among the image's
    /// ancestors) also checked for added files. `None` means the reading did
    /// not establish either answer.
    pub(super) fn package_namespace_writable(
        &self,
        namespace: &ImageNamespace<'_>,
        install_index: usize,
    ) -> Result<Option<bool>, IdentityError> {
        let volume = read_fact(desk_step!("console.package_volume", namespace.volume()))?;
        let reading = self.namespace_reading(
            namespace.executable_namespace_access_with_load_directory(&self.token, install_index),
        );
        match signer_namespace_writable(&volume, reading, true) {
            Ok(writable) => Ok(Some(writable)),
            Err(IdentityError::ReadingUnavailable)
                if reading == NamespaceWritability::Unknown =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn namespace_reading(&self, access: NamespaceAccessFacts) -> NamespaceWritability {
        desk_note!("console.namespace_access", "dacl_write={:?} acl_token_ownership_privilege={:?} evaluated_ownership_privilege={:?} witness_ownership_privilege={:?}", access.dacl_grants_write, access.evaluated_ownership_privilege, self.sample.evaluated.ownership_privilege, self.sample.witness.ownership_privilege);
        Self::namespace_ownership_floor(
            access,
            self.sample.evaluated.ownership_privilege,
            self.sample.witness.ownership_privilege,
        )
    }

    fn namespace_ownership_floor(
        access: NamespaceAccessFacts,
        evaluated: Option<bool>,
        witness: Option<bool>,
    ) -> NamespaceWritability {
        match access.dacl_grants_write {
            Some(true) => NamespaceWritability::Writable,
            // Even a disabled ownership privilege permits changing an owner or
            // DACL. The evaluated token and shell sample need independent reads.
            Some(false)
                if access.evaluated_ownership_privilege == Some(false)
                    && evaluated == Some(false)
                    && witness == Some(false) =>
            {
                NamespaceWritability::NotWritable
            }
            _ => NamespaceWritability::Unknown,
        }
    }

    pub(super) fn recheck(&self) -> Result<(), IdentityError> {
        let shell = input_shell()?;
        let account = read_fact(desk_step!(
            "console.recheck.account_facts",
            console_account_facts()
        ))?;
        let evaluated = read_fact(desk_step!(
            "console.recheck.evaluated_token_facts",
            self.token.facts()
        ))?;
        let witness = read_fact(desk_step!(
            "console.recheck.shell_token_facts",
            self.process.primary_desktop_token_facts()
        ))?;
        let generation = desk_step!(
            "console.recheck.shell_generation",
            current_generation(&self.process)
        )?;
        desk_step!(
            "console.require_stable_logon",
            require_stable_logon(
                &self.sample,
                &Sample {
                    account,
                    shell,
                    generation,
                    evaluated,
                    witness,
                },
            )
        )
    }
}

fn signer_namespace_writable(
    volume: &ImageVolume,
    writability: NamespaceWritability,
    allow_writable: bool,
) -> Result<bool, IdentityError> {
    if !volume.fixed_local || !matches!(volume.filesystem.as_str(), "NTFS" | "ReFS") {
        desk_note!(
            "console.namespace_volume",
            "not a fixed local NTFS or ReFS volume"
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    match writability {
        NamespaceWritability::NotWritable => Ok(false),
        NamespaceWritability::Writable if allow_writable => Ok(true),
        NamespaceWritability::Writable => Err(IdentityError::SessionWritable),
        NamespaceWritability::Unknown => Err(IdentityError::ReadingUnavailable),
    }
}

fn input_shell() -> Result<ShellWindowFacts, IdentityError> {
    let shell = read_fact(desk_step!(
        "console.shell_window_facts",
        shell_window_facts()
    ))?;
    desk_step!("console.require_input_shell", require_input_shell(shell))
}

fn require_input_shell(shell: Option<ShellWindowFacts>) -> Result<ShellWindowFacts, IdentityError> {
    let Some(shell) = shell else {
        desk_note!("console.require_input_shell", "no shell HWND");
        return Err(IdentityError::ReadingUnavailable);
    };
    if shell.station != "WinSta0"
        || shell.input_desktop != shell.thread_desktop
        || shell.input_desktop != shell.shell_desktop
    {
        desk_note!(
            "console.require_input_shell",
            "interactive_station={} input_matches_thread={} input_matches_shell={}",
            shell.station == "WinSta0",
            shell.input_desktop == shell.thread_desktop,
            shell.input_desktop == shell.shell_desktop
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok(shell)
}

fn explorer_signature(
    process: &RetainedProcessHandle,
    deadline: Instant,
    catalog_proven: bool,
) -> Result<(), IdentityError> {
    let system_path = read_fact(desk_step!(
        "console.GetSystemWindowsDirectoryW",
        system_windows_directory()
    ))?
    .join("explorer.exe");
    // Bypass the session's drive map. Match the normalized path as well as
    // the retained process's mapped file to reject a redirected system name.
    let image = read_fact(desk_step!(
        "console.explorer.lock_image_file",
        lock_image_file(Path::new(&global_path(&system_path)))
    ))?;
    let mut expected = OsString::from(r"\\?\");
    expected.push(system_path);
    let mapping = read_fact(desk_step!(
        "console.explorer.image_mapping",
        process.image_mapping(&image)
    ))?;
    let actual = read_fact(desk_step!(
        "console.explorer.GetFinalPathNameByHandleW",
        image.final_path()
    ))?;
    desk_step!(
        "console.require_explorer_image",
        require_explorer_image(
            matches!(mapping, ImageMappingReading::SameFile(_)),
            &actual,
            Path::new(&expected),
        )
    )?;

    // The ordinary app-identity path already needs this witness for its ACL
    // check. Read the mapped system image and Microsoft-root chain directly.
    let namespace = read_fact(desk_step!(
        "console.explorer.device_namespace",
        image.device_namespace()
    ))?;
    explorer_signer(&namespace, deadline, catalog_proven, |_| {})
}

fn global_path(system_path: &Path) -> OsString {
    let mut global = OsString::from(r"\\?\GLOBALROOT\GLOBAL??\");
    global.push(system_path);
    global
}

fn explorer_signer(
    namespace: &ImageNamespace<'_>,
    deadline: Instant,
    catalog_proven: bool,
    observe_embedded: impl FnOnce(&MicrosoftRootFacts),
) -> Result<(), IdentityError> {
    remaining(deadline)?;
    let embedded = read_fact(desk_step!(
        "console.explorer.embedded_microsoft_root",
        namespace.embedded_microsoft_root()
    ))?;
    observe_embedded(&embedded);
    if !matches!(embedded, MicrosoftRootFacts::EmbeddedAbsent) {
        return desk_step!(
            "console.explorer.require_microsoft_root",
            require_microsoft_root(embedded)
        );
    }
    let matches = read_fact(desk_step!(
        "console.explorer.catalog_matches",
        namespace.catalog_matches()
    ))?;
    require_bound_catalog_roots(&matches, catalog_proven, |member| {
        remaining(deadline)?;
        let catalog = read_fact(desk_step!(
            "console.explorer.catalog_namespace",
            member.catalog_namespace()
        ))?;
        read_fact(desk_step!(
            "console.explorer.catalog_microsoft_root",
            namespace.catalog_microsoft_root(member, &catalog)
        ))
    })
}

fn require_bound_catalog_roots<T>(
    matches: &[T],
    catalog_proven: bool,
    mut read_bound_root: impl FnMut(&T) -> Result<MicrosoftRootFacts, IdentityError>,
) -> Result<(), IdentityError> {
    require_catalog_context(!matches.is_empty(), catalog_proven)?;
    if matches.is_empty() {
        desk_note!(
            "console.explorer.catalog_matches",
            "no embedded signature and no catalog membership"
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    for member in matches {
        let root = read_bound_root(member)?;
        desk_step!(
            "console.explorer.require_microsoft_root",
            require_microsoft_root(root)
        )?;
    }
    Ok(())
}

fn require_explorer_image(
    mapped: bool,
    actual: &Path,
    expected: &Path,
) -> Result<(), IdentityError> {
    if !mapped {
        desk_note!("console.require_explorer_image", "mapped file not proven");
        return Err(IdentityError::ReadingUnavailable);
    }
    if !ordinal_eq_ignore_case(actual.as_os_str(), expected.as_os_str()) {
        desk_note!(
            "console.require_explorer_image",
            "final path is not the expected protected system path"
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok(())
}

fn require_microsoft_root(reading: MicrosoftRootFacts) -> Result<(), IdentityError> {
    desk_note!("console.explorer.microsoft_root_facts", "{reading:?}");
    // WinTrust already reported success. As in the bridge's cached-revocation
    // rule, missing cache data is the only permitted primary-chain error.
    const OFFLINE_BITS: u32 =
        CERT_TRUST_IS_OFFLINE_REVOCATION | CERT_TRUST_REVOCATION_STATUS_UNKNOWN;
    match reading {
        MicrosoftRootFacts::Chain {
            errors,
            microsoft_root,
        } if microsoft_root == 0 && errors & !OFFLINE_BITS == 0 => Ok(()),
        MicrosoftRootFacts::Status(code) => Err(IdentityError::AuthenticodeStatus(code)),
        _ => Err(IdentityError::ReadingUnavailable),
    }
}

fn require_stable_logon(before: &Sample, after: &Sample) -> Result<(), IdentityError> {
    if before.generation != after.generation {
        desk_note!("console.require_stable_logon", "shell generation changed");
        return Err(IdentityError::ProcessChanged);
    }
    if before.shell != after.shell || before.account != after.account {
        desk_note!(
            "console.require_stable_logon",
            "shell_changed={} account_changed={}",
            before.shell != after.shell,
            before.account != after.account
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    desk_step!(
        "console.recheck.evaluated_token_stable",
        require_stable_token(&before.evaluated, &after.evaluated)
    )?;
    desk_step!(
        "console.recheck.shell_token_stable",
        require_stable_token(&before.witness, &after.witness)
    )?;
    Ok(())
}

fn require_stable_token(
    before: &DesktopTokenFacts,
    after: &DesktopTokenFacts,
) -> Result<(), IdentityError> {
    if before != after {
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok(())
}

fn require_logon(
    console_sid: &[u8],
    session: u32,
    evaluated: &DesktopTokenFacts,
    witness: &DesktopTokenFacts,
    admins: &[u8],
) -> Result<(), IdentityError> {
    if evaluated.user_sid != console_sid || witness.user_sid != console_sid {
        desk_note!("console.require_logon", "console SID mismatch");
        return Err(IdentityError::ReadingUnavailable);
    }
    if evaluated.session != session || witness.session != session {
        desk_note!("console.require_logon", "session mismatch");
        return Err(IdentityError::ReadingUnavailable);
    }
    if evaluated.authentication_id != witness.authentication_id {
        desk_note!("console.require_logon", "authentication ID mismatch");
        return Err(IdentityError::ReadingUnavailable);
    }
    if witness.elevated {
        desk_note!("console.require_logon", "shell token elevated");
        return Err(IdentityError::ReadingUnavailable);
    }
    if evaluated.restricted || witness.restricted {
        desk_note!("console.require_logon", "restricted token");
        return Err(IdentityError::ReadingUnavailable);
    }
    if desk_step!(
        "console.evaluated_logon_group",
        logon_group(&evaluated.groups)
    )? != desk_step!("console.shell_logon_group", logon_group(&witness.groups))?
    {
        desk_note!("console.require_logon", "logon group mismatch");
        return Err(IdentityError::ReadingUnavailable);
    }
    let evaluated = desk_step!(
        "console.evaluated_effective_groups",
        effective_groups(evaluated, admins)
    )?;
    let witness = desk_step!(
        "console.shell_effective_groups",
        effective_groups(witness, admins)
    )?;
    if !groups_match(&evaluated, &witness, admins) {
        desk_note!("console.require_logon", "effective group mismatch");
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok(())
}

fn logon_group(groups: &[(Vec<u8>, u32)]) -> Result<(&[u8], u32), IdentityError> {
    let mut logons = groups
        .iter()
        .filter(|(_, attrs)| attrs & SE_GROUP_LOGON_ID == SE_GROUP_LOGON_ID);
    let (sid, attrs) = logons.next().ok_or(IdentityError::ReadingUnavailable)?;
    if logons.next().is_some() {
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok((sid, *attrs))
}

// Well-known S-1-5-114: Local account and member of Administrators group.
const LOCAL_ACCOUNT_ADMINISTRATOR_SID: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 114, 0, 0, 0];

fn effective_groups<'a>(
    token: &'a DesktopTokenFacts,
    admins: &[u8],
) -> Result<BTreeMap<&'a [u8], u32>, IdentityError> {
    let mut set = BTreeMap::new();
    for (sid, attrs) in &token.groups {
        let sid = sid.as_slice();
        if sid != admins
            && sid != LOCAL_ACCOUNT_ADMINISTRATOR_SID
            && attrs & SE_GROUP_USE_FOR_DENY_ONLY != 0
        {
            desk_note!("console.effective_groups", "unexpected deny-only group");
            return Err(IdentityError::ReadingUnavailable);
        }
        if set.insert(sid, *attrs).is_some() {
            desk_note!("console.effective_groups", "duplicate group SID");
            return Err(IdentityError::ReadingUnavailable);
        }
    }
    if let Some(&attrs) = set.get(LOCAL_ACCOUNT_ADMINISTRATOR_SID) {
        let deny_only = |flags| {
            flags
                & (SE_GROUP_USE_FOR_DENY_ONLY
                    | SE_GROUP_ENABLED
                    | SE_GROUP_ENABLED_BY_DEFAULT
                    | SE_GROUP_LOGON_ID)
                == SE_GROUP_USE_FOR_DENY_ONLY
        };
        // A limited UAC token can carry both local-admin groups as deny-only.
        // Other filtered SIDs (for example Backup Operators and Power Users)
        // stay refused unless observed as deny-only on a limited token from
        // a real Windows console logon and reviewed separately.
        let admin_attrs = set.get(admins).copied();
        if token.elevation_type != Some(TokenElevationType::Limited)
            || !deny_only(attrs)
            || !admin_attrs.is_some_and(deny_only)
        {
            desk_note!(
                "console.effective_groups",
                "local-admin pair not deny-only on a limited token: S-1-5-114={attrs:#010x} BA={admin_attrs:08x?} elevation_type={:?}",
                token.elevation_type
            );
            return Err(IdentityError::ReadingUnavailable);
        }
    }
    // The logon group was compared separately, including its attributes.
    set.retain(|_, attrs| *attrs & SE_GROUP_LOGON_ID != SE_GROUP_LOGON_ID);
    Ok(set)
}

fn groups_match(
    evaluated: &BTreeMap<&[u8], u32>,
    witness: &BTreeMap<&[u8], u32>,
    admins: &[u8],
) -> bool {
    let filtered = |original| {
        // Filtering sets deny-only and clears only the two enabled flags.
        (original | SE_GROUP_USE_FOR_DENY_ONLY) & !(SE_GROUP_ENABLED | SE_GROUP_ENABLED_BY_DEFAULT)
    };
    evaluated.len() == witness.len()
        && evaluated.iter().all(|(&sid, &left)| {
            witness.get(sid).is_some_and(|&right| {
                left == right
                    // The evaluated token must not lose grants available to the witness.
                    || (sid == admins
                        && left & SE_GROUP_ENABLED != 0
                        && left & SE_GROUP_USE_FOR_DENY_ONLY == 0
                        && filtered(left) == right)
            })
        })
}

#[cfg(test)]
mod tests;
