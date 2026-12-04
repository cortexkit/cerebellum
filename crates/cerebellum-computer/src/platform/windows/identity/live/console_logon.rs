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
    lock_image_file, retain_image_process, shell_window_facts, system_windows_directory,
    ImageMappingReading, ImageNamespace, ImageVolume, MicrosoftRootFacts, RetainedProcessHandle,
    ShellWindowFacts,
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
        let account = read_fact(console_account_facts())?;
        let shell = require_input_shell(read_fact(shell_window_facts())?)?;
        let process =
            retain_image_process(shell.pid).map_err(|_| IdentityError::ReadingUnavailable)?;
        let generation = current_generation(&process)?;
        let token = read_fact(DesktopAclToken::current())?;
        let evaluated = read_fact(token.facts())?;
        let witness = read_fact(process.primary_desktop_token_facts())?;
        require_logon(
            &account.user_sid,
            account.session,
            &evaluated,
            &witness,
            &read_fact(administrators_sid())?,
        )?;
        remaining(deadline)?;
        explorer_signature(&process, deadline, catalog_proven)?;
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
        logon.recheck()?;
        Ok(logon)
    }

    pub(super) fn executable_namespace_writable(
        &self,
        namespace: &ImageNamespace<'_>,
        allow_writable: bool,
    ) -> Result<bool, IdentityError> {
        signer_namespace_writable(
            &read_fact(namespace.volume())?,
            self.namespace_reading(namespace.executable_namespace_access(&self.token)),
            allow_writable,
        )
    }

    pub(super) fn require_catalog_namespace(
        &self,
        namespace: &ImageNamespace<'_>,
    ) -> Result<(), IdentityError> {
        signer_namespace_writable(
            &read_fact(namespace.volume())?,
            self.namespace_reading(namespace.catalog_namespace_access(&self.token)),
            false,
        )
        .map(|_| ())
    }

    fn namespace_reading(&self, access: NamespaceAccessFacts) -> NamespaceWritability {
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
        let shell = require_input_shell(read_fact(shell_window_facts())?)?;
        let account = read_fact(console_account_facts())?;
        let evaluated = read_fact(self.token.facts())?;
        let witness = read_fact(self.process.primary_desktop_token_facts())?;
        let generation = current_generation(&self.process)?;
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
    }
}

fn signer_namespace_writable(
    volume: &ImageVolume,
    writability: NamespaceWritability,
    allow_writable: bool,
) -> Result<bool, IdentityError> {
    if !volume.fixed_local || !matches!(volume.filesystem.as_str(), "NTFS" | "ReFS") {
        return Err(IdentityError::ReadingUnavailable);
    }
    match writability {
        NamespaceWritability::NotWritable => Ok(false),
        NamespaceWritability::Writable if allow_writable => Ok(true),
        NamespaceWritability::Writable => Err(IdentityError::SessionWritable),
        NamespaceWritability::Unknown => Err(IdentityError::ReadingUnavailable),
    }
}

fn require_input_shell(shell: Option<ShellWindowFacts>) -> Result<ShellWindowFacts, IdentityError> {
    let shell = shell.ok_or(IdentityError::ReadingUnavailable)?;
    if shell.station != "WinSta0"
        || shell.input_desktop != shell.thread_desktop
        || shell.input_desktop != shell.shell_desktop
    {
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok(shell)
}

fn explorer_signature(
    process: &RetainedProcessHandle,
    deadline: Instant,
    catalog_proven: bool,
) -> Result<(), IdentityError> {
    let system_path = read_fact(system_windows_directory())?.join("explorer.exe");
    // Bypass the session's drive map. Match the normalized path as well as
    // the retained process's mapped file to reject a redirected system name.
    let image = read_fact(lock_image_file(Path::new(&global_path(&system_path))))?;
    let mut expected = OsString::from(r"\\?\");
    expected.push(system_path);
    let mapping = read_fact(process.image_mapping(&image))?;
    let actual = read_fact(image.final_path())?;
    require_explorer_image(
        matches!(mapping, ImageMappingReading::SameFile(_)),
        &actual,
        Path::new(&expected),
    )?;

    // The ordinary app-identity path already needs this witness for its ACL
    // check. Read the mapped system image and Microsoft-root chain directly.
    let namespace = read_fact(image.device_namespace())?;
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
    let embedded = read_fact(namespace.embedded_microsoft_root())?;
    observe_embedded(&embedded);
    if !matches!(embedded, MicrosoftRootFacts::EmbeddedAbsent) {
        return require_microsoft_root(embedded);
    }
    let matches = read_fact(namespace.catalog_matches())?;
    require_catalog_context(!matches.is_empty(), catalog_proven)?;
    if matches.is_empty() {
        return Err(IdentityError::ReadingUnavailable);
    }
    for member in matches {
        remaining(deadline)?;
        let catalog = read_fact(member.catalog_namespace())?;
        require_microsoft_root(read_fact(
            namespace.catalog_microsoft_root(&member, &catalog),
        )?)?;
    }
    Ok(())
}

fn require_explorer_image(
    mapped: bool,
    actual: &Path,
    expected: &Path,
) -> Result<(), IdentityError> {
    if !mapped {
        return Err(IdentityError::ReadingUnavailable);
    }
    if !ordinal_eq_ignore_case(actual.as_os_str(), expected.as_os_str()) {
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok(())
}

fn require_microsoft_root(reading: MicrosoftRootFacts) -> Result<(), IdentityError> {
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
        return Err(IdentityError::ProcessChanged);
    }
    if before.shell != after.shell || before.account != after.account {
        return Err(IdentityError::ReadingUnavailable);
    }
    require_stable_token(&before.evaluated, &after.evaluated)?;
    require_stable_token(&before.witness, &after.witness)?;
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
        return Err(IdentityError::ReadingUnavailable);
    }
    if evaluated.session != session || witness.session != session {
        return Err(IdentityError::ReadingUnavailable);
    }
    if evaluated.authentication_id != witness.authentication_id {
        return Err(IdentityError::ReadingUnavailable);
    }
    if witness.elevated {
        return Err(IdentityError::ReadingUnavailable);
    }
    if evaluated.restricted || witness.restricted {
        return Err(IdentityError::ReadingUnavailable);
    }
    if logon_group(&evaluated.groups)? != logon_group(&witness.groups)? {
        return Err(IdentityError::ReadingUnavailable);
    }
    let evaluated = effective_groups(&evaluated.groups, admins)?;
    let witness = effective_groups(&witness.groups, admins)?;
    if !groups_match(&evaluated, &witness, admins) {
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

fn effective_groups<'a>(
    groups: &'a [(Vec<u8>, u32)],
    admins: &[u8],
) -> Result<BTreeMap<&'a [u8], u32>, IdentityError> {
    let mut set = BTreeMap::new();
    for (sid, &attrs) in groups.iter().map(|(sid, attrs)| (sid.as_slice(), attrs)) {
        if sid != admins && attrs & SE_GROUP_USE_FOR_DENY_ONLY != 0 {
            return Err(IdentityError::ReadingUnavailable);
        }
        if set.insert(sid, attrs).is_some() {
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
