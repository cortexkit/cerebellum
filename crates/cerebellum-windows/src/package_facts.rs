//! Read the current user's registration of a Windows package.
//!
//! These calls only look packages up. They never install, register, launch or
//! activate anything.

use std::io;
use std::path::PathBuf;
use windows::core::HSTRING;
use windows::ApplicationModel::Package;
use windows::Management::Deployment::PackageManager;

/// The registration fields that describe where a package's files are and who
/// signed it, as Windows' deployment service records them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageRegistrationFacts {
    pub full_name: String,
    pub family: String,
    pub publisher: String,
    pub display_name: String,
    pub publisher_display_name: String,
    /// The raw `PackageSignatureKind`: 0 none, 1 developer, 2 enterprise,
    /// 3 Store, 4 system.
    pub signature_kind: i32,
    pub development_mode: bool,
    /// `Package.Status.VerifyIsOK()`.
    pub status_ok: bool,
    pub installed_path: PathBuf,
    /// `Package.MutablePath`, when the package declares one.
    pub mutable_path: Option<PathBuf>,
    /// The effective, machine and user external locations that are set.
    pub external_paths: Vec<PathBuf>,
}

fn os_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0)
}

fn text(value: windows::core::Result<HSTRING>) -> io::Result<String> {
    Ok(value.map_err(os_error)?.to_string_lossy())
}

fn optional_path(value: windows::core::Result<HSTRING>) -> io::Result<Option<PathBuf>> {
    let value = text(value)?;
    Ok((!value.is_empty()).then(|| PathBuf::from(value)))
}

/// Find the current user's registration of `full_name` and read its fields.
/// The lookup is by full name, never by family name.
pub fn current_user_package_registration(full_name: &str) -> io::Result<PackageRegistrationFacts> {
    if full_name.is_empty() || full_name.contains('\0') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let manager = PackageManager::new().map_err(os_error)?;
    // An empty user SID names the calling user; no elevation is needed.
    let package = manager
        .FindPackageByUserSecurityIdPackageFullName(&HSTRING::new(), &HSTRING::from(full_name))
        .map_err(os_error)?;
    registration_facts(&package)
}

fn registration_facts(package: &Package) -> io::Result<PackageRegistrationFacts> {
    let id = package.Id().map_err(os_error)?;
    let mut external_paths = Vec::new();
    for path in [
        package.EffectiveExternalPath(),
        package.MachineExternalPath(),
        package.UserExternalPath(),
    ] {
        external_paths.extend(optional_path(path)?);
    }
    Ok(PackageRegistrationFacts {
        full_name: text(id.FullName())?,
        family: text(id.FamilyName())?,
        publisher: text(id.Publisher())?,
        display_name: text(package.DisplayName())?,
        publisher_display_name: text(package.PublisherDisplayName())?,
        signature_kind: package.SignatureKind().map_err(os_error)?.0,
        development_mode: package.IsDevelopmentMode().map_err(os_error)?,
        status_ok: package
            .Status()
            .and_then(|status| status.VerifyIsOK())
            .map_err(os_error)?,
        installed_path: PathBuf::from(text(package.InstalledPath())?),
        mutable_path: optional_path(package.MutablePath())?,
        external_paths,
    })
}

/// The display names of the main packages registered to the current user,
/// skipping frameworks, resource packages and bundles. A package whose name
/// cannot be read is left out.
pub fn current_user_package_display_names() -> io::Result<Vec<String>> {
    let manager = PackageManager::new().map_err(os_error)?;
    let packages = manager
        .FindPackagesByUserSecurityId(&HSTRING::new())
        .map_err(os_error)?;
    let mut names = Vec::new();
    for package in &packages {
        let main = !package.IsFramework().unwrap_or(true)
            && !package.IsResourcePackage().unwrap_or(true)
            && !package.IsBundle().unwrap_or(true);
        if !main {
            continue;
        }
        if let Ok(name) = package.DisplayName() {
            let name = name.to_string_lossy();
            if !name.trim().is_empty() {
                names.push(name);
            }
        }
    }
    Ok(names)
}
