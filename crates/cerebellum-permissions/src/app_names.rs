//! Match app names from approval identities, never from window titles or display names.

use crate::computer_grants::{AppCode, AppIdentityUnreadable};
use cerebellum_computer::platform::windows_principal::Principal;

#[derive(Clone, Copy)]
pub(crate) enum System {
    MacOs,
    Windows,
    Linux,
}

impl System {
    pub(crate) const CURRENT: Self = if cfg!(target_os = "macos") {
        Self::MacOs
    } else if cfg!(windows) {
        Self::Windows
    } else {
        Self::Linux
    };
}

pub(crate) enum NameKind {
    Bundle,
    WindowsPackage,
    WindowsProgram,
    Dpkg,
    Rpm,
    Snap,
    LinuxProgram,
}

pub(crate) fn listed(names: &[&str], name: &str) -> bool {
    names.iter().any(|listed| name.eq_ignore_ascii_case(listed))
}

pub(crate) fn recognised(
    system: System,
    identity: &str,
    program: Option<&str>,
    matches: impl Fn(NameKind, &str) -> bool,
) -> bool {
    use NameKind::*;
    match system {
        System::MacOs => matches(Bundle, identity),
        System::Windows => match identity.parse::<Principal>() {
            Ok(Principal::Packaged { family, .. }) => {
                let name = family
                    .rsplit_once('_')
                    .map_or(family.as_str(), |(name, _publisher)| name);
                matches(WindowsPackage, name)
            }
            Ok(principal) => principal
                .executable()
                .into_iter()
                .chain(program)
                .any(|name| {
                    let name = match name.rsplit_once('.') {
                        Some((stem, extension)) if extension.eq_ignore_ascii_case("exe") => stem,
                        _ => name,
                    };
                    matches(WindowsProgram, name)
                }),
            Err(_) => false,
        },
        System::Linux => match identity.split_once(':') {
            Some(("dpkg", name)) => matches(Dpkg, name),
            Some(("rpm", name)) => matches(Rpm, name),
            Some(("snap", name)) => matches(Snap, name),
            Some(("sha256", _)) => program.is_some_and(|name| matches(LinuxProgram, name)),
            _ => false,
        },
    }
}

/// A program name is needed only when there may be no useful name in the identity.
pub(crate) fn recognised_program(
    identity: &str,
    code: &dyn AppCode,
    matches: impl Fn(NameKind, &str) -> bool,
) -> Result<bool, AppIdentityUnreadable> {
    let named_by_program = match System::CURRENT {
        System::MacOs => false,
        System::Windows => identity.starts_with("win-unsigned:"),
        System::Linux => identity.starts_with("sha256:"),
    };
    if !named_by_program {
        return Ok(false);
    }
    code.program_name()
        .map(|name| recognised(System::CURRENT, identity, name.as_deref(), matches))
}
